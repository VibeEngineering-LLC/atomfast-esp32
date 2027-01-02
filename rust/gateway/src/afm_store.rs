//! Single-writer AFM1 replacement protocol (08 §52). Root header M1RT v1.
//! The last 4032 bytes are the ledger dependency descriptor, verified by the
//! caller against the catalog, statuses and loss log. Buffers belong to the
//! caller so no page-sized arrays are allocated on the radio task stack.
use crate::media::{self, Flash, Media, Region, PAGE};
use atomfast_core::afm::{self, Change, Format, Page, Slot};

pub const DESCRIPTOR: usize = PAGE - 64;
pub type Descriptor = [u8; DESCRIPTOR];
const LIMIT: u16 = 4665;
const UNUSED: u16 = u16::MAX;
const ROOT_BASE: u32 = 2; // two emergency pages precede the root pair in Protected

#[derive(Debug, PartialEq, Eq)]
pub enum Error<E> {
    Media(media::Error<E>),
    Page(afm::Error),
    InvalidRoot,
    Conflict,
    Uncertain,
    Exhausted,
    Reload,
    InvalidEdit,
    Dependencies,
}
impl<E> From<media::Error<E>> for Error<E> {
    fn from(e: media::Error<E>) -> Self {
        Self::Media(e)
    }
}
impl<E> From<afm::Error> for Error<E> {
    fn from(e: afm::Error) -> Self {
        Self::Page(e)
    }
}

pub struct Edit<'a> {
    pub page: u16,
    pub index: usize,
    pub change: Change,
    pub slot: &'a Slot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Mapping {
    page: u16,
    crc: u32,
}
const NONE: Mapping = Mapping {
    page: UNUSED,
    crc: 0,
};

#[derive(Clone, Copy, PartialEq, Eq)]
struct Root {
    generation: u64,
    instance: [u8; 24],
    count: u16,
    spare: bool,
    unresolved: bool,
    recent: [Mapping; 2],
    bank: u32,
}

#[cfg(feature = "f1-local")]
pub(crate) fn initial_header(instance: [u8; 24], fmt: Format, p: &mut Page) {
    Root::initial(instance).encode(fmt, p);
}

fn descriptor(p: &Page) -> &Descriptor {
    p[64..].try_into().expect("fixed root descriptor length")
}

impl Root {
    fn initial(instance: [u8; 24]) -> Self {
        Root {
            instance,
            count: 0,
            generation: 1,
            bank: 0,
            unresolved: false,
            spare: false,
            recent: [NONE; 2],
        }
    }

    fn encode(self, fmt: Format, p: &mut Page) {
        p[..64].fill(0);
        p[..4].copy_from_slice(b"M1RT");
        p[4] = 1;
        p[5] = self.spare as u8;
        p[6..8].copy_from_slice(&self.count.to_le_bytes());
        p[8..32].copy_from_slice(&self.instance);
        p[32..40].copy_from_slice(&self.generation.to_le_bytes());
        for (i, m) in self.recent.iter().enumerate() {
            let k = 40 + i * 6;
            p[k..k + 2].copy_from_slice(&m.page.to_le_bytes());
            p[k + 2..k + 6].copy_from_slice(&m.crc.to_le_bytes());
        }
        p[52..54].copy_from_slice(&fmt.version.to_le_bytes());
        p[54] = fmt.flags;
        p[56] = self.unresolved as u8;
        p[55] = 1; // AFM1-R1
        let crc = afm::page_crc(p);
        p[60..64].copy_from_slice(&crc.to_le_bytes());
    }

    fn parse(p: &Page, fmt: Format, instance: [u8; 24], bank: u32) -> Option<Self> {
        let short = |k: usize| u16::from_le_bytes([p[k], p[k + 1]]);
        let word = |k: usize| u32::from_le_bytes([p[k], p[k + 1], p[k + 2], p[k + 3]]);
        if !fmt.afm1_r1
            || &p[..4] != b"M1RT"
            || p[4] != 1
            || p[5] > 1
            || short(6) > LIMIT
            || p[8..32] != instance
            || short(52) != fmt.version
            || p[54] != fmt.flags
            || p[55] != 1
            || word(56) > 1
            || word(60) != afm::page_crc(p)
        {
            return None;
        }
        let generation = u64::from_le_bytes(p[32..40].try_into().ok()?);
        let count = short(6);
        let recent = [
            Mapping {
                page: short(40),
                crc: word(42),
            },
            Mapping {
                page: short(46),
                crc: word(48),
            },
        ];
        if generation == 0
            || (generation - 1) % 2 != bank as u64
            || recent.iter().any(|m| *m != NONE && m.page >= count)
            || (recent[1] != NONE && recent[0].page >= recent[1].page)
            || (recent[0] == NONE && (count != 0 || p[5] != 0))
        {
            return None;
        }
        Some(Self {
            generation,
            instance,
            count,
            unresolved: p[56] != 0,
            spare: p[5] != 0,
            recent,
            bank,
        })
    }

    fn location(self, logical: u16) -> (Region, u32) {
        if self.spare {
            if let Some(i) = self.recent.iter().position(|m| m.page == logical) {
                return (Region::Spare, i as u32);
            }
        }
        (Region::Afm1, logical as u32)
    }

    fn successor<E>(mut self) -> Result<Self, Error<E>> {
        self.generation = self.generation.checked_add(1).ok_or(Error::Exhausted)?;
        self.bank ^= 1;
        Ok(self)
    }
}

pub struct Store<'a, F> {
    media: &'a mut Media<F>,
    root: Root,
    fmt: Format,
    uncertain: bool,
    #[cfg(feature = "f1")]
    erased_peer: bool,
    reload: bool,
    pub(crate) wall: crate::wall::Wall,
    #[cfg(feature = "f1-local")]
    pub(crate) cut: Option<crate::cold::history_cut::Cut<'a>>,
    #[cfg(feature = "f1-local")]
    pub(crate) history_head: Option<crate::cold::history::VerifiedHead>,
    live_batches: [Option<u64>; 2],
}

fn read<F: Flash>(
    m: &mut Media<F>,
    r: Root,
    fmt: Format,
    id: u16,
    p: &mut Page,
) -> Result<(), Error<F::Error>> {
    if id >= r.count {
        return Err(Error::InvalidEdit);
    }
    let (region, pos) = r.location(id);
    m.read(region, pos * PAGE as u32, p)?;
    let header = fmt.validate(p)?;
    if header.number != u64::from(id) || header.generation > r.generation {
        return Err(Error::Conflict);
    }
    if let Some(mapping) = r.recent.iter().find(|v| v.page == id) {
        if mapping.crc != afm::page_crc(p) {
            return Err(Error::Conflict);
        }
    }
    Ok(())
}

impl<'a, F: Flash> Store<'a, F> {
    /// Fresh, independently provisioned volume only. Never called as a
    /// fallback for mount failure. Both root sectors must be erased.
    pub fn provision(
        media: &'a mut Media<F>,
        fmt: Format,
        instance: [u8; 24],
        initial: &Descriptor,
        buf: &mut Page,
    ) -> Result<Self, Error<F::Error>> {
        if !fmt.afm1_r1 {
            return Err(Error::InvalidRoot);
        }
        for bank in 0..2 {
            media.read(Region::Protected, (ROOT_BASE + bank) * PAGE as u32, buf)?;
            if buf.iter().any(|b| *b != 0xff) {
                return Err(Error::Conflict);
            }
        }
        let root = Root::initial(instance);
        buf[64..].copy_from_slice(initial);
        root.encode(fmt, buf);
        media.stage(Region::Protected, ROOT_BASE, buf)?;
        Ok(Self {
            media,
            fmt,
            root,
            uncertain: false,
            #[cfg(feature = "f1")]
            erased_peer: false,
            reload: false,
            wall: Default::default(),
            #[cfg(feature = "f1-local")]
            cut: None,
            #[cfg(feature = "f1-local")]
            history_head: None,
            live_batches: [None; 2],
        })
    }

    /// Each candidate needs its dependency proof. Never silently downgrade
    /// an I/O failure to an empty page. The caller must reconcile any
    /// uncertain tail before authorizing further writes.
    pub fn mount(
        media: &'a mut Media<F>,
        fmt: Format,
        instance: [u8; 24],
        buf: &mut Page,
        mut verified: impl FnMut(&Descriptor) -> bool,
    ) -> Result<Self, Error<F::Error>> {
        let mut banks = [None; 2];
        let mut damaged = false;
        for bank in 0..2 {
            media.read(Region::Protected, (ROOT_BASE + bank) * PAGE as u32, buf)?;
            if buf.iter().all(|b| *b == 0xff) {
                continue;
            }
            banks[bank as usize] = Root::parse(buf, fmt, instance, bank);
            damaged |= banks[bank as usize].is_none();
        }
        banks.sort_unstable_by_key(|v| core::cmp::Reverse(v.map(|r| r.generation)));
        #[cfg(feature = "f1")]
        let erased_peer = !damaged && banks[1].is_none();
        if let Some(top) = banks[0] {
            damaged |= banks[1].map_or(top.generation > 1, |prev| {
                top.generation - prev.generation != 1
            });
        }
        // Old roots may refer to spares legitimately reused after copy-back.
        // Only examine their dependencies if the newest candidate fails.
        'candidate: for root in banks.into_iter().flatten() {
            media.read(
                Region::Protected,
                (ROOT_BASE + root.bank) * PAGE as u32,
                buf,
            )?;
            if Root::parse(buf, fmt, instance, root.bank) != Some(root) {
                return Err(Error::Conflict);
            }
            if !verified(descriptor(buf)) {
                damaged = true;
                continue;
            }
            match status::validate(media, root.instance, root.generation, buf) {
                Ok(()) => {}
                Err(e @ Error::Media(_)) => return Err(e),
                Err(_) => {
                    damaged = true;
                    continue;
                }
            }
            for id in 0..root.count {
                match read(media, root, fmt, id, buf) {
                    Ok(()) => {}
                    Err(e @ Error::Media(_)) => return Err(e),
                    Err(_) => {
                        damaged = true;
                        continue 'candidate;
                    }
                }
            }
            return Ok(Self {
                media,
                fmt,
                root,
                uncertain: damaged || root.unresolved,
                #[cfg(feature = "f1")]
                erased_peer,
                reload: false,
                wall: Default::default(),
                #[cfg(feature = "f1-local")]
                cut: None,
                #[cfg(feature = "f1-local")]
                history_head: None,
                live_batches: [None; 2],
            });
        }
        Err(Error::InvalidRoot)
    }
    pub(crate) fn settings_media(&mut self) -> &mut Media<F> {
        self.media
    }
    pub(crate) fn settled(&self) -> bool {
        !self.reload && !self.uncertain && !self.staged()
    }
    pub fn uncertain(&self) -> bool {
        self.uncertain
    }
    pub(crate) fn single_change(&self, page: u16) -> bool {
        self.root.recent[0].page == page && self.root.recent[1] == NONE
    }
    pub fn instance(&self) -> [u8; 24] {
        self.root.instance
    }
    pub fn generation(&self) -> u64 {
        self.root.generation
    }
    pub fn staged(&self) -> bool {
        self.root.spare
    }
    pub fn count(&self) -> u16 {
        self.root.count
    }

    #[cfg(feature = "f1-local")]
    pub(crate) fn before_data_edit(&mut self, page: u16) {
        if self.history_head.as_ref().is_some_and(|head| page < head.sealed) {
            self.history_head = None;
        }
    }

    pub fn read_page(&mut self, id: u16, buf: &mut Page) -> Result<(), Error<F::Error>> {
        if self.reload {
            return Err(Error::Reload);
        }
        let result = read(self.media, self.root, self.fmt, id, buf);
        #[cfg(feature = "f1-local")]
        if result.is_err() { self.history_head = None; }
        result
    }

    pub fn active_descriptor<'b>(
        &mut self,
        buf: &'b mut Page,
    ) -> Result<&'b Descriptor, Error<F::Error>> {
        if self.reload {
            return Err(Error::Reload);
        }
        let r = self.root;
        self.media
            .read(Region::Protected, (ROOT_BASE + r.bank) * PAGE as u32, buf)?;
        let check = Root::parse(buf, self.fmt, r.instance, r.bank).ok_or(Error::InvalidRoot)?;
        if check.unresolved != r.unresolved
            || check.generation != r.generation
            || check.recent != r.recent
            || check.spare != r.spare
            || check.count != r.count
        {
            return Err(Error::Conflict);
        }
        Ok(descriptor(buf))
    }

    fn stage(&mut self, region: Region, id: u32, buf: &Page) -> Result<(), Error<F::Error>> {
        self.reload = true;
        self.media.stage(region, id, buf)?;
        self.reload = false;
        Ok(())
    }
    fn publish(&mut self, next: Root, buf: &mut Page) -> Result<(), Error<F::Error>> {
        next.encode(self.fmt, buf);
        self.stage(Region::Protected, ROOT_BASE + next.bank, buf)?;
        self.root = next;
        Ok(())
    }
    /// Publish one change per page. The caller verifies eligibility and
    /// dependent records. Success commits the logical change, even if
    /// restore later fails. Remount after ambiguous I/O before retrying.
    pub fn commit(
        &mut self,
        expected: u64,
        edits: &[Edit],
        deps: &Descriptor,
        verified: impl FnOnce(&Descriptor) -> bool,
        buf: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        self.commit_raw(expected, edits, deps, verified, buf, None, None)
    }
    pub(crate) fn commit_raw(
        &mut self,
        expected: u64,
        edits: &[Edit],
        deps: &Descriptor,
        verified: impl FnOnce(&Descriptor) -> bool,
        buf: &mut Page,
        link: Option<[u8; 6]>,
        interruption: Option<&batch::Interruption>,
    ) -> Result<(), Error<F::Error>> {
        if self.reload {
            return Err(Error::Reload);
        }
        if self.uncertain {
            return Err(Error::Uncertain);
        }
        if expected != self.root.generation || self.staged() {
            return Err(Error::Conflict);
        }
        if !(1..=2).contains(&edits.len()) || edits.windows(2).any(|w| w[0].page >= w[1].page) {
            return Err(Error::InvalidEdit);
        }
        if !verified(deps) {
            return Err(Error::Dependencies);
        }
        let mut next = self.root.successor()?;
        next.successor()?;
        self.check_edits(deps, edits, buf, link, interruption)?;
        self.check_sources(deps, edits, buf, interruption.map_or(0, |v| v.number()))?;
        // All AFM data publications pass here before staging either edit.
        // Never keep a stale proof, even if a subsequent write fails.
        #[cfg(feature = "f1-local")]
        for edit in edits { self.before_data_edit(edit.page); }
        next.recent = [NONE; 2];
        next.spare = true;
        for (i, e) in edits.iter().enumerate() {
            if e.page >= LIMIT || e.page > next.count {
                return Err(Error::InvalidEdit);
            }
            if e.page == next.count {
                self.fmt.initialize(buf, e.page.into(), 0)?;
                next.count += 1;
            } else {
                self.read_page(e.page, buf)?;
            }
            self.fmt
                .update(buf, e.index, e.change, e.slot, next.generation)?;
            next.recent[i] = Mapping {
                page: e.page,
                crc: afm::page_crc(buf),
            };
            self.stage(Region::Spare, i as u32, buf)?;
        }
        buf[64..].copy_from_slice(deps);
        self.publish(next, buf)?;
        if let Some(v) = interruption {
            v.retire(self);
        }
        Ok(())
    }
    /// Idempotent copy-back. An uncertain tail remains flagged on disk.
    pub fn restore(&mut self, buf: &mut Page) -> Result<(), Error<F::Error>> {
        if self.reload {
            return Err(Error::Reload);
        }
        if !self.staged() {
            return Ok(());
        }
        let mut next = self.root.successor()?;
        for m in next.recent.into_iter().filter(|m| *m != NONE) {
            self.read_page(m.page, buf)?;
            self.stage(Region::Afm1, m.page.into(), buf)?;
        }
        self.active_descriptor(buf)?;
        next.spare = false;
        next.unresolved = self.uncertain;
        self.publish(next, buf)
    }
}

#[path = "batch.rs"]
pub mod batch;
#[path = "status.rs"]
pub mod status;

#[forbid(unsafe_code)]
#[path = "registration.rs"]
pub mod registration;

#[forbid(unsafe_code)]
#[path = "catalog.rs"]
pub mod catalog;

#[forbid(unsafe_code)]
#[path = "clock_store.rs"]
pub mod clock_store;

#[forbid(unsafe_code)]
#[path = "loss_store.rs"]
pub mod loss_store;

#[forbid(unsafe_code)]
#[path = "events.rs"]
pub mod events;

#[forbid(unsafe_code)]
#[path = "ingress_log.rs"]
pub mod ingress_log;

#[forbid(unsafe_code)]
#[path = "measure_store.rs"]
pub mod measure_store;

#[forbid(unsafe_code)]
#[path = "wall_store.rs"]
pub mod wall_store;
