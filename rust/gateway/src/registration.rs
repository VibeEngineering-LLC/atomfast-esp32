//! M1NO v1. High-water marks of the current journal instance only.
//! A candidate is private until the same root publishes body and status.
//! Never infer numbering from the oldest surviving slot or from wall time.
use crate::{
    afm_store::{batch, Descriptor, Error, Store},
    media::Flash,
};
use atomfast_core::{
    afm::Page,
    decoder::Session,
    raw::{Metadata, Timestamp},
};

const BASE: usize = batch::END;
const TABLE: usize = BASE + 80;
const STREAMS: usize = 64;
pub(crate) const END: usize = TABLE + STREAMS * 12;
const _: () = assert!(END <= crate::afm_store::DESCRIPTOR);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Head {
    pub boot: u64,
    pub order: u64,
    pub session: u64,
}
/// Source and timing supplied by the verified catalog and ingress ledger.
/// The writer assigns every persistent number, including the BLE session.
pub struct Raw {
    pub dictionary_revision: u64,
    pub source_revision: u64,
    pub source_id: u64,
    pub config_revision: u64,
    pub timestamp: Timestamp,
    pub interval_us: u64,
    pub sample_flags: u64,
    pub valid: bool,
}
pub struct Boot {
    instance: [u8; 24],
    number: u64,
}
fn wide(d: &Descriptor, k: usize) -> u64 {
    u64::from_le_bytes(d[k..k + 8].try_into().unwrap())
}
fn put(d: &mut Descriptor, k: usize, n: u64) {
    d[k..k + 8].copy_from_slice(&n.to_le_bytes())
}
fn stream(d: &Descriptor, i: usize) -> u32 {
    let k = TABLE + i * 12;
    u32::from_le_bytes(d[k..k + 4].try_into().unwrap())
}
/// Only on a fresh descriptor, before Store::provision.
pub fn initialize(d: &mut Descriptor, instance: [u8; 24]) -> bool {
    if d[BASE..END].iter().any(|&x| x != 0) {
        return false;
    }
    d[BASE..BASE + 4].copy_from_slice(b"M1NO");
    d[BASE + 4] = 1;
    d[BASE + 8..BASE + 32].copy_from_slice(&instance);
    true
}
pub fn read(d: &Descriptor, instance: [u8; 24]) -> Option<Head> {
    if &d[BASE..BASE + 4] != b"M1NO"
        || d[BASE + 4] != 1
        || d[BASE + 6..BASE + 8] != [0; 2]
        || d[BASE + 8..BASE + 32] != instance
    {
        return None;
    }
    let count = usize::from(d[BASE + 5]);
    if count > STREAMS || d[TABLE + 12 * count..END].iter().any(|&x| x != 0) {
        return None;
    }
    let head = Head {
        boot: wide(d, BASE + 32),
        order: wide(d, BASE + 40),
        session: wide(d, BASE + 48),
    };
    if head.session > head.order || (head.boot == 0 && head.order != 0) {
        return None;
    }
    let conn = wide(d, BASE + 72);
    if (conn == 0 && d[BASE + 56..BASE + 72] != [0; 16]) || (conn != 0 && head.session == 0) {
        return None;
    }
    let mut total = 0u64;
    for i in 0..count {
        let id = stream(d, i);
        let seq = wide(d, TABLE + i * 12 + 4);
        if id == 0 || seq == 0 || (0..i).any(|j| stream(d, j) == id) {
            return None;
        }
        total = total.checked_add(seq)?;
    }
    (total == head.order).then_some(head)
}
/// F1 retains the original stream for the first detector. Additional IDs
/// use the immutable first M1SC row of that detector, never a truncated ID.
pub fn is_raw_stream(id: u32) -> bool {
    id == 1 || cfg!(feature = "f1-local") && (0x8000_0002..=0x8000_0040).contains(&id)
}
pub fn last(d: &Descriptor, instance: [u8; 24], id: u32) -> Option<u64> {
    read(d, instance)?;
    if id == 0 {
        return None;
    }
    Some(
        (0..usize::from(d[BASE + 5]))
            .find(|&i| stream(d, i) == id)
            .map_or(0, |i| wide(d, TABLE + 12 * i + 4)),
    )
}
impl Boot {
    pub fn number(&self) -> u64 {
        self.number
    }
    /// Called after tail reconciliation, before enabling acquisition.
    pub fn begin<F: Flash>(
        store: &mut Store<'_, F>,
        expected: u64,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<Self, Error<F::Error>> {
        if store.uncertain() {
            return Err(Error::Uncertain);
        }
        if store.staged() || store.generation() != expected {
            return Err(Error::Conflict);
        }
        let instance = store.instance();
        d.copy_from_slice(store.active_descriptor(p)?);
        let head = read(d, instance).ok_or(Error::Dependencies)?;
        if head.order == 0 && store.count() != 0 {
            return Err(Error::Dependencies);
        }
        let number = head.boot.checked_add(1).ok_or(Error::Exhausted)?;
        super::ingress_log::new_boot(d);
        put(d, BASE + 32, number);
        d[BASE + 56..TABLE].fill(0);
        store.publish_status(d, p)?;
        if store.active_descriptor(p)? != d {
            return Err(Error::Conflict);
        }
        Ok(Self { instance, number })
    }
    /// Advance only a scratch descriptor. Stream 1 belongs to Plus2.
    pub(crate) fn register_environment(
        &self,
        d: &mut Descriptor,
        stream: u32,
    ) -> Option<(u64, u64)> {
        let head = read(d, self.instance)?;
        if head.boot != self.number || is_raw_stream(stream) {
            return None;
        }
        advance(d, head, stream)
    }
    #[cfg(test)]
    pub(crate) fn raw(
        &self,
        d: &mut Descriptor,
        source: Session,
        fields: Raw,
        index: u32,
    ) -> Option<Metadata> {
        self.raw_for(d, source, fields, index, 1)
    }
    pub(crate) fn raw_for(
        &self,
        d: &mut Descriptor,
        source: Session,
        fields: Raw,
        index: u32,
        stream: u32,
    ) -> Option<Metadata> {
        if !is_raw_stream(stream) {
            return None;
        }
        let head = read(d, self.instance)?;
        if self.number != head.boot || source.connection == 0 || index == 0 {
            return None;
        }
        let previous = wide(d, BASE + 72);
        if source.connection < previous {
            return None;
        }
        let session = if source.connection == previous {
            if source.device != wide(d, BASE + 56) || source.selection != wide(d, BASE + 64) {
                return None;
            }
            head.session
        } else {
            head.session.checked_add(1)?
        };
        let (seq, registration_order) = advance(d, head, stream)?;
        put(d, BASE + 48, session);
        put(d, BASE + 56, source.device);
        put(d, BASE + 64, source.selection);
        put(d, BASE + 72, source.connection);
        Some(Metadata {
            instance: self.instance,
            stream,
            version: 1,
            seq,
            registration_order,
            boot: self.number,
            session,
            dictionary_index: index,
            source_id: fields.source_id,
            config_revision: fields.config_revision,
            timestamp: fields.timestamp,
            interval_us: fields.interval_us,
            sample_flags: fields.sample_flags,
            valid: fields.valid,
        })
    }
}
// New registrations only. A time correction never calls this operation.
pub(super) fn advance(d: &mut Descriptor, head: Head, id: u32) -> Option<(u64, u64)> {
    let count = usize::from(d[BASE + 5]);
    let i = (0..count).find(|&i| stream(d, i) == id).unwrap_or(count);
    if i == STREAMS || id == 0 {
        return None;
    }
    let k = TABLE + 12 * i;
    let seq = wide(d, k + 4).checked_add(1)?;
    let order = head.order.checked_add(1)?;
    if i == count {
        d[BASE + 5] += 1;
        d[k..k + 4].copy_from_slice(&id.to_le_bytes());
    }
    put(d, k + 4, seq);
    put(d, BASE + 40, order);
    Some((seq, order))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn raw() -> Raw {
        Raw {
            dictionary_revision: 1,
            source_revision: 7,
            source_id: 1,
            config_revision: 1,
            timestamp: Timestamp::Unknown,
            interval_us: 0,
            sample_flags: 0,
            valid: true,
        }
    }
    #[test]
    fn reconnect_and_reboot_keep_distinct_sequences() {
        let mut d = [0; crate::afm_store::DESCRIPTOR];
        let instance = [3; 24];
        assert!(initialize(&mut d, instance));
        let mut boot = Boot {
            instance,
            number: 1,
        };
        put(&mut d, BASE + 32, 1);
        let s = Session {
            connection: 1,
            selection: 1,
            device: 7,
        };
        let first = boot.raw(&mut d, s, raw(), 1).unwrap();
        assert_eq!(
            (first.seq, first.session, first.registration_order),
            (1, 1, 1)
        );
        let h = read(&d, instance).unwrap();
        assert_eq!(advance(&mut d, h, 2), Some((1, 2)));
        let next = boot.raw(&mut d, s, raw(), 1).unwrap();
        assert_eq!((next.seq, next.session, next.registration_order), (2, 1, 3));
        assert!(boot
            .raw(&mut d, Session { device: 8, ..s }, raw(), 1)
            .is_none());
        assert_eq!(
            boot.raw(&mut d, Session { connection: 3, ..s }, raw(), 1)
                .unwrap()
                .session,
            2
        );
        assert!(boot.raw(&mut d, s, raw(), 1).is_none());
        put(&mut d, BASE + 32, 2);
        d[BASE + 56..TABLE].fill(0);
        assert!(boot.raw(&mut d, s, raw(), 1).is_none());
        boot.number = 2;
        let after = boot.raw(&mut d, s, raw(), 1).unwrap();
        assert_eq!(
            (
                after.boot,
                after.session,
                after.seq,
                after.registration_order
            ),
            (2, 3, 4, 5)
        );
        put(&mut d, BASE + 40, u64::MAX);
        put(&mut d, TABLE + 4, u64::MAX - 1);
        let before = d;
        assert!(boot.raw(&mut d, s, raw(), 1).is_none());
        assert_eq!(before, d);
    }
}

/// F1 power cut after copy-back and erase, before the replacement root.
/// The single writer must discard this mount on any error. The ordinary
/// lineage check and public mount remain strict, including for stale roots.
#[cfg(feature = "f1")]
fn copied_tail<F: Flash>(
    store: &mut Store<'_, F>, d: &Descriptor, p: &mut Page, other: &mut Page,
) -> Result<(), Error<F::Error>> {
    use super::{Region, PAGE, ROOT_BASE, NONE};
    let root = store.root;
    if !store.erased_peer || root.unresolved || !root.spare || root.generation < 3
        || d[4] != 1 || d[super::status::SIZE..batch::END].iter().any(|&x| x != 0)
    {
        return Err(Error::Uncertain);
    }
    let volume = crate::volume::Volume::load(store.media, p)?;
    if volume.instance != root.instance || volume.binding.target != [0; 24]
        || volume.binding.database_generation != 0 || volume.binding.revision != 1
        || volume.accounting_area.is_none() || volume.effective(d).is_none()
    {
        return Err(Error::Dependencies);
    }
    for m in root.recent.into_iter().filter(|m| *m != NONE) {
        store.read_page(m.page, p)?;
        store.media.read(Region::Afm1, u32::from(m.page) * PAGE as u32, other)?;
        if p != other || store.fmt.validate(p)?.generation != root.generation {
            return Err(Error::Conflict);
        }
    }
    if store.active_descriptor(p)? != d {
        return Err(Error::Conflict);
    }
    store.media.read(Region::Protected, (ROOT_BASE + (root.bank ^ 1)) * PAGE as u32, other)?;
    if other.iter().any(|&x| x != 0xff) {
        return Err(Error::Uncertain);
    }
    Ok(())
}

#[cfg(feature = "f1")]
pub(crate) struct BootLineage {
    pub head: Head,
    copied: bool,
}

#[cfg(feature = "f1")]
pub(crate) fn boot_lineage<F: Flash>(
    store: &mut Store<'_, F>, d: &mut Descriptor, p: &mut Page, other: &mut Page,
) -> Result<BootLineage, Error<F::Error>> {
    if !store.uncertain() {
        return Ok(BootLineage { head: check_lineage(store, d, p)?, copied: false });
    }
    d.copy_from_slice(store.active_descriptor(p)?);
    let head = read(d, store.instance()).ok_or(Error::Dependencies)?;
    if head.boot == 0 || head.order == 0 {
        return Err(Error::Dependencies);
    }
    copied_tail(store, d, p, other)?;
    // Only inspect (read-only) and Directory::recover own this temporary
    // mount. Keep it staged throughout the full dependency and slot scan.
    store.uncertain = false;
    Ok(BootLineage { head, copied: true })
}

#[cfg(feature = "f1")]
impl BootLineage {
    pub(crate) fn restore<F: Flash>(
        self, store: &mut Store<'_, F>, d: &mut Descriptor, p: &mut Page, other: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        if !self.copied {
            return store.restore(p);
        }
        // Never erase the evidence in either copy of a data page. The only
        // destination is the already empty peer. Recheck before publication.
        copied_tail(store, d, p, other)?;
        let mut next = store.root.successor()?;
        next.spare = false;
        store.publish(next, p)?;
        store.erased_peer = false;
        if check_lineage(store, d, p)? != self.head {
            return Err(Error::Conflict);
        }
        Ok(())
    }
}

/// Both physical roots must agree on the numbering lineage. A predecessor
/// can point to a reused spare, so compare only its sealed root, never
/// dereference its old data mappings.
pub(crate) fn check_lineage<F: Flash>(
    store: &mut Store<'_, F>,
    d: &mut Descriptor,
    p: &mut Page,
) -> Result<Head, Error<F::Error>> {
    let instance = store.instance();
    d.copy_from_slice(store.active_descriptor(p)?);
    let current = read(d, instance).ok_or(Error::Dependencies)?;
    if store.uncertain() {
        return Err(Error::Uncertain);
    }
    let generation = store.generation();
    if generation == 1 {
        if current.boot != 0 || current.order != 0 || store.count() != 0 {
            return Err(Error::Dependencies);
        }
        return Ok(current);
    }
    let bank = store.root.bank ^ 1;
    store.media.read(
        super::Region::Protected,
        (super::ROOT_BASE + bank) * super::PAGE as u32,
        p,
    )?;
    let prev = super::Root::parse(p, store.fmt, instance, bank).ok_or(Error::InvalidRoot)?;
    if prev.generation != generation - 1 || prev.unresolved || prev.count > store.count() {
        return Err(Error::Uncertain);
    }
    let old = super::descriptor(p);
    let prior = read(old, instance).ok_or(Error::Dependencies)?;
    if prior.boot > current.boot
        || current.boot - prior.boot > 1
        || prior.order > current.order
        || prior.session > current.session
        || old[BASE + 5] > d[BASE + 5]
        || (prior.boot != current.boot
            && (prior.order != current.order || prior.session != current.session))
        || (prior.boot == current.boot && wide(old, BASE + 72) > wide(d, BASE + 72))
        || (prev.spare && (store.staged() || old != d))
    {
        return Err(Error::Dependencies);
    }
    for i in 0..usize::from(old[BASE + 5]) {
        if stream(old, i) != stream(d, i)
            || wide(old, TABLE + 12 * i + 4) > wide(d, TABLE + 12 * i + 4)
        {
            return Err(Error::Dependencies);
        }
    }
    Ok(current)
}

/// Only local registrations are bounded by this instance's high-water
/// marks. The catalog callback must also validate any imported instance.
pub(crate) fn covers(d: &Descriptor, head: Head, b: &atomfast_core::afm::Slot) -> bool {
    let u64_at = |i: usize| u64::from_le_bytes(b[i..i + 8].try_into().unwrap());
    if b[24] == 1 && atomfast_core::raw::decode(b).is_err() {
        return false;
    }
    if b[..24] != d[BASE + 8..BASE + 32] {
        return true;
    }
    let id = u32::from_le_bytes(b[32..36].try_into().unwrap());
    let Some(i) = (0..usize::from(d[BASE + 5])).find(|&i| stream(d, i) == id) else {
        return false;
    };
    (1..=wide(d, TABLE + 12 * i + 4)).contains(&u64_at(40))
        && (1..=head.order).contains(&u64_at(48))
        && (1..=head.boot).contains(&u64_at(56))
        && (b[24] != 1 || (1..=head.session).contains(&u64_at(112)))
}
