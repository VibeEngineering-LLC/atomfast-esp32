//! One pair of checkpoint pages, following the 20 plan and 10 interruption
//! pairs in each 32-page bank. The root selects the committed page.
use super::{registration, Descriptor, Error, Flash, Page, Region, Store, PAGE};
use crate::{wall::Wall, wall_page};
const LINK: core::ops::Range<usize> = 198..208;
fn physical(bank: u8) -> u32 {
    34 + 32 * u32::from(bank)
}
impl<F: Flash> Store<'_, F> {
    pub(crate) fn check_wall(
        &mut self,
        d: &Descriptor,
        p: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        let link = &d[LINK];
        if link == [0; 10] {
            p.fill(0);
            return Ok(());
        }
        if !wall_page::valid_link(link) {
            return Err(Error::Dependencies);
        }
        let head = registration::read(d, self.instance()).ok_or(Error::Dependencies)?;
        self.media
            .read(Region::Protected, physical(link[5]) * PAGE as u32, p)?;
        if !wall_page::validate(p, link, self.instance(), self.generation(), head.boot) {
            return Err(Error::Dependencies);
        }
        Ok(())
    }
    pub(crate) fn install_wall(
        &mut self,
        expected: u64,
        boot: u64,
        next: Wall,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        if self.generation() != expected || self.staged() || self.uncertain() {
            return Err(Error::Conflict);
        }
        let change = next.change(boot);
        if self.wall.change(boot) == change {
            self.wall = next;
            return Ok(());
        }
        d.copy_from_slice(self.active_descriptor(p)?);
        if registration::read(d, self.instance()).is_none_or(|h| h.boot != boot) {
            return Err(Error::Conflict);
        }
        self.check_wall(d, p)?;
        let link = &mut d[LINK];
        let generation = expected.checked_add(1).ok_or(Error::Exhausted)?;
        if !wall_page::append(p, link, self.instance(), generation, change)
            || !wall_page::validate(p, link, self.instance(), generation, boot)
        {
            return Err(Error::Dependencies);
        }
        self.stage(Region::Protected, physical(link[5]), p)?;
        self.publish_status(d, p)?;
        self.wall = next;
        Ok(())
    }
}
