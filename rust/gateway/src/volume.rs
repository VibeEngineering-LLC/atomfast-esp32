//! First installation is a separate, explicit operation. An ordinary boot
//! never formats data, even when neither root can be mounted.
use crate::{
    afm_store::{
        status::{self, Binding},
        Descriptor, Error, Store,
    },
    blank, catalog,
    media::{Flash, Media, Region, PAGE},
    registration,
};
use atomfast_core::afm::{Format, Page};

pub const FORMAT: Format = Format {
    afm1_r1: true,
    version: 1,
    flags: 0,
};
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Volume {
    /// Immutable factory base address of the original module.
    pub board: [u8; 6],
    pub instance: [u8; 24],
    /// None only when recovering an installation made before M1ID v3.
    pub accounting_area: Option<[u8; 24]>,
    pub binding: Binding,
}
impl Volume {
    /// v1 must match installation, v2 supplies the first target for an
    /// unassigned installation, v3 records an explicit higher revision.
    pub(crate) fn effective(self, d: &Descriptor) -> Option<Binding> {
        let base = self.binding;
        if !status::valid(d) {
            return None;
        }
        if d[4] == 1 {
            return base.matches(d).then_some(base);
        }
        if (d[4] == 2 && (base.target != [0; 24] || base.database_generation != 0))
            || d[48..64] != base.medium
        {
            return None;
        }
        let current = Binding {
            target: d[8..32].try_into().ok()?,
            database_generation: u64::from_le_bytes(d[32..40].try_into().ok()?),
            revision: u64::from_le_bytes(d[40..48].try_into().ok()?),
            medium: base.medium,
        };
        (current.revision > base.revision || (d[4] == 2 && current.revision == base.revision))
            .then_some(current)
    }
    /// The installation owner supplies previously verified instance and
    /// destination identities. No synthetic identity or inferred DB session.
    pub fn prepare<F: Flash>(
        &self,
        media: &mut Media<F>,
        d: &mut Descriptor,
        page: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        if self.accounting_area.is_none() || !crate::identity_page::encode(*self, 0, page) {
            return Err(Error::Dependencies);
        }
        blank::ensure_blank(media, page)?;
        self.write_copy(media, 0, page)?;
        self.write_copy(media, 1, page)?;
        self.finish(media, d, page)
    }
}

// Third page of each 32-page catalog bank. Pages zero and one are the
// source table and clock evidence. Neither follows their live bank flips.
pub(crate) const COPIES: [u32; 2] = [70, 102];

fn read_copy<F: Flash>(
    media: &mut Media<F>,
    bank: usize,
    page: &mut Page,
) -> Result<Option<Volume>, Error<F::Error>> {
    media.read(Region::Protected, COPIES[bank] * PAGE as u32, page)?;
    if page.iter().all(|&x| x == 255) {
        return Ok(None);
    }
    crate::identity_page::decode(bank as u8, page)
        .map(Some)
        .ok_or(Error::Uncertain)
}
impl Volume {
    /// Ordinary boot is strictly read-only here. An absent, torn or
    /// contradictory installation must never become a different journal.
    pub fn load<F: Flash>(media: &mut Media<F>, page: &mut Page) -> Result<Self, Error<F::Error>> {
        let first = read_copy(media, 0, page)?.ok_or(Error::Uncertain)?;
        if read_copy(media, 1, page)? != Some(first) {
            return Err(Error::Uncertain);
        }
        Ok(first)
    }
    fn write_copy<F: Flash>(
        &self,
        media: &mut Media<F>,
        bank: usize,
        page: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        if !crate::identity_page::encode(*self, bank as u8, page) {
            return Err(Error::Dependencies);
        }
        media.stage(Region::Protected, COPIES[bank], page)?;
        if read_copy(media, bank, page)? != Some(*self) {
            return Err(Error::Uncertain);
        }
        Ok(())
    }
    /// Explicit recovery of interrupted first provisioning only. No writes
    /// if any other sector contains data, including even part of a root.
    pub fn resume_install<F: Flash>(
        media: &mut Media<F>,
        board: [u8; 6],
        d: &mut Descriptor,
        page: &mut Page,
    ) -> Result<Self, Error<F::Error>> {
        let first = read_copy(media, 0, page)?.ok_or(Error::Uncertain)?;
        let second = read_copy(media, 1, page)?;
        if first.board != board || second.is_some_and(|v| v != first) {
            return Err(Error::Uncertain);
        }
        blank::outside_identity(media, page)?;
        if second.is_none() {
            first.write_copy(media, 1, page)?
        }
        first.finish(media, d, page)?;
        Ok(first)
    }
    fn initial_descriptor<E>(&self, d: &mut Descriptor) -> Result<(), Error<E>> {
        d.fill(0);
        if !status::initialize(d, self.binding)
            || !registration::initialize(d, self.instance)
            || !catalog::initialize(d)
        {
            return Err(Error::Dependencies);
        }

        Ok(())
    }
    fn finish<F: Flash>(
        &self,
        media: &mut Media<F>,
        d: &mut Descriptor,
        page: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        if Self::load(media, page)? != *self {
            return Err(Error::Conflict);
        }
        self.initial_descriptor(d)?;
        Store::provision(media, FORMAT, self.instance, d, page)?;
        let mut store = Store::mount(media, FORMAT, self.instance, page, |root| root == d)?;
        if store.uncertain()
            || store.generation() != 1
            || store.count() != 0
            || store.active_descriptor(page)? != d
        {
            return Err(Error::Uncertain);
        }
        Ok(())
    }
}

#[cfg(feature = "f1-install")]
pub use crate::identity_page::{decode, encode};

#[cfg(feature = "f1-local")]
impl Volume {
    /// Only the exact initial root qualifies. The caller independently checks
    /// both identity pages and erased bytes throughout the rest of Media.
    pub fn verify_initial<F: Flash>(
        &self,
        media: &mut Media<F>,
        expected: &mut Page,
        actual: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        self.initial_descriptor((&mut expected[64..]).try_into().unwrap())?;
        crate::afm_store::initial_header(self.instance, FORMAT, expected);
        media.read(Region::Protected, 2 * PAGE as u32, actual)?;
        if actual != expected {
            return Err(Error::Conflict);
        }
        let store = Store::mount(media, FORMAT, self.instance, actual, |d| {
            d[..] == expected[64..]
        })?;
        if store.uncertain() || store.generation() != 1 || store.count() != 0 {
            return Err(Error::Uncertain);
        }
        Ok(())
    }
}
