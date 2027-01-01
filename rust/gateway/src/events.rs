//! AFE1 ordinary events on the local unassigned route. A full ring of
//! unsent events is ordered by registration. A different status requires
//! target reconciliation before using this path.
use super::{loss_store, registration, Descriptor, Error, Flash, Page, Region, Slot, Store, PAGE};
use atomfast_core::{afm::page_crc, event_page};
#[cfg(feature = "f1")]
#[path = "events/ap.rs"]
mod ap;
#[path = "events/offline.rs"]
pub mod offline;
const BASE: usize = loss_store::END;
pub(crate) const END: usize = BASE + 24;
const _: () = assert!(END <= super::DESCRIPTOR);
pub(super) const STREAM: u32 = 8;
const LINK: u16 = 97;
pub const CAPACITY: usize = 2562;
const DATA: usize = 122;
const HALF: usize = 1281;
const TABLE: usize = 128;
fn get(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}
fn put(b: &mut [u8], at: usize, x: u64) {
    b[at..at + 8].copy_from_slice(&x.to_le_bytes())
}
fn seal(p: &mut Page) {
    let crc = page_crc(p);
    p[60..64].copy_from_slice(&crc.to_le_bytes())
}
fn used(seq: u64) -> usize {
    seq.min(CAPACITY as u64) as usize
}
fn pos(seq: u64) -> usize {
    ((seq - 1) % CAPACITY as u64) as usize
}
fn data(id: u8) -> (Region, u32) {
    if id < 122 {
        (Region::Events, id.into())
    } else {
        (Region::EventSpare, u32::from(id - 122))
    }
}
fn entry(i: usize) -> usize {
    TABLE + 5 * i
}
fn sector(map: &Page, i: usize) -> u8 {
    map[entry(i)]
}
fn bind(map: &mut Page, i: usize, physical: u8, p: &Page) {
    let k = entry(i);
    map[k] = physical;
    map[k + 1..k + 5].copy_from_slice(&p[60..64])
}
fn spare(map: &Page, seq: u64, status: bool) -> Option<u8> {
    let mut taken = [false; 124];
    let count = used(seq);
    let (first, n, max) = if status {
        (DATA, count.div_ceil(HALF), 4)
    } else {
        (0, count.div_ceil(21), 124)
    };
    for i in first..first + n {
        let id = usize::from(sector(map, i));
        if id >= max || taken[id] {
            return None;
        }
        taken[id] = true;
    }
    let end = if status { DATA + 2 } else { DATA };
    if map[TABLE + 5 * (first + n)..TABLE + 5 * end]
        .iter()
        .any(|&v| v != 0)
    {
        return None;
    }
    taken[..max].iter().position(|&v| !v).map(|x| x as u8)
}
fn body(p: &Page, i: usize) -> &Slot {
    let k = 64 + 192 * i;
    p[k..k + 192].try_into().unwrap()
}
fn valid_key(b: &Slot, seq: u64, boot: u64, order: u64) -> bool {
    b[..4] == STREAM.to_le_bytes()
        && b[4..8] == 1u32.to_le_bytes()
        && get(b, 8) == seq
        && get(b, 24) <= boot
        && get(b, 16) <= order
        && get(b, 16) >= seq
}
pub struct Event<'a> {
    pub next_seq: u64,
    pub dictionary_revision: u64,
    pub mono_us: u64,
    pub config_revision: u64,
    pub payload: &'a [u8; 128],
}
impl<F: Flash> Store<'_, F> {
    pub(crate) fn event_map(
        &mut self,
        d: &Descriptor,
        map: &mut Page,
    ) -> Result<u64, Error<F::Error>> {
        let seq = registration::last(d, self.instance(), STREAM).ok_or(Error::Dependencies)?;
        let m = &d[BASE..END];
        if seq == 0 {
            if m != [0; 24] {
                return Err(Error::Dependencies);
            }
            map.fill(0);
            return Ok(0);
        }
        if &m[..5] != b"M1EV\x01"
            || m[5] > 1
            || m[6..8] != [0; 2]
            || m[20..] != [0; 4]
            || !(1..=self.generation()).contains(&get(m, 8))
        {
            return Err(Error::Dependencies);
        }
        self.media.read(
            Region::Protected,
            (258 + u32::from(m[5])) * PAGE as u32,
            map,
        )?;
        if map[..8] != m[..8]
            || map[8..32] != self.instance()
            || get(map, 32) != get(m, 8)
            || get(map, 40) != seq
            || get(map, 48) == 0
            || map[56..60] != STREAM.to_le_bytes()
            || map[60..64] != m[16..20]
            || map[60..64] != page_crc(map).to_le_bytes()
            || map[64..120] != d[8..64]
            || map[120..122] != LINK.to_le_bytes()
            || map[122..128] != [0; 6]
            || map[TABLE + 5 * (DATA + 2)..].iter().any(|&x| x != 0)
            || spare(map, seq, true).is_none()
            || spare(map, seq, false).is_none()
        {
            return Err(Error::Dependencies);
        }
        Ok(seq)
    }
    // Only the local unassigned queue exists here. Keep every event and
    // status unchanged. Publish the new map bank with the recipient root.
    pub(super) fn bind_events(
        &mut self,
        binding: super::status::Binding,
        d: &mut Descriptor,
        map: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        let seq = self.event_map(d, map)?;
        binding.write(d);
        if seq == 0 {
            return Ok(());
        }
        let generation = self.generation().checked_add(1).ok_or(Error::Exhausted)?;
        d[BASE + 5] ^= 1;
        put(d, BASE + 8, generation);
        map[5] = d[BASE + 5];
        put(map, 32, generation);
        map[64..120].copy_from_slice(&d[8..64]);
        seal(map);
        d[BASE + 16..BASE + 20].copy_from_slice(&map[60..64]);
        self.stage(Region::Protected, 258 + u32::from(map[5]), map)
    }
    fn event_read_page(
        &mut self,
        map: &Page,
        i: usize,
        p: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        let seq = get(map, 40);
        let k = entry(i);
        let (region, physical) = if i < DATA {
            data(map[k])
        } else {
            (Region::EventStatus, map[k].into())
        };
        self.media.read(region, physical * PAGE as u32, p)?;
        if map[k + 1..k + 5] != p[60..64] {
            return Err(Error::Dependencies);
        }
        if i < DATA {
            if event_page::validate(p, i as u16, get(map, 32))
                != Some(used(seq).saturating_sub(i * 21).min(21))
            {
                return Err(Error::Dependencies);
            }
        } else {
            let block = i - DATA;
            let n = used(seq).saturating_sub(block * HALF).min(HALF);
            if &p[..5] != b"M1ES\x01"
                || p[5] != block as u8
                || p[6..8] != [0; 2]
                || p[8..32] != self.instance()
                || !(1..=get(map, 32)).contains(&get(p, 32))
                || p[40..60] != [0; 20]
                || p[60..64] != page_crc(p).to_le_bytes()
                || p[64..64 + 3 * n]
                    .chunks_exact(3)
                    .any(|r| r != [LINK as u8, 0, 0])
                || p[64 + 3 * n..].iter().any(|&v| v != 0)
            {
                return Err(Error::Dependencies);
            }
        }
        Ok(())
    }
    pub(crate) fn check_events(
        &mut self,
        d: &Descriptor,
        map: &mut Page,
        p: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        let seq = self.event_map(d, map)?;
        if seq == 0 {
            return Ok(());
        }
        let head = registration::read(d, self.instance()).ok_or(Error::Dependencies)?;
        for i in 0..used(seq).div_ceil(HALF) {
            self.event_read_page(map, DATA + i, p)?
        }
        for i in 0..used(seq).div_ceil(21) {
            self.event_read_page(map, i, p)?;
            for j in 0..(used(seq) - 21 * i).min(21) {
                let offset = (21 * i + j) as u64;
                let expected = seq - (seq - 1 - offset) % CAPACITY as u64;
                if !valid_key(body(p, j), expected, head.boot, head.order) {
                    return Err(Error::Dependencies);
                }
            }
        }
        Ok(())
    }
    /// Read one physical page, ending at an inclusive sequence number.
    /// Stop at the oldest retained record even when the ring wraps in this page.
    pub(crate) fn event_block<'p>(
        &mut self,
        end: u64,
        d: &mut Descriptor,
        map: &mut Page,
        p: &'p mut Page,
    ) -> Result<(u64, u64, impl Iterator<Item = &'p Slot>), Error<F::Error>> {
        if !self.settled() {
            return Err(Error::Conflict);
        }
        d.copy_from_slice(self.active_descriptor(p)?);
        let last = self.event_map(d, map)?;
        let end = if end == 0 { last } else { end };
        if end > last || last - end >= CAPACITY as u64 {
            return Err(Error::InvalidEdit);
        }
        let mut start = 0;
        let mut stop = 0;
        if end != 0 {
            let at = pos(end);
            self.event_read_page(map, DATA + at / HALF, p)?;
            self.event_read_page(map, at / 21, p)?;
            stop = at % 21 + 1;
            start = stop.saturating_sub(CAPACITY - (last - end) as usize);
            let head = registration::read(d, self.instance()).ok_or(Error::Dependencies)?;
            for j in start..stop {
                if !valid_key(
                    body(p, j),
                    end - (stop - 1 - j) as u64,
                    head.boot,
                    head.order,
                ) {
                    return Err(Error::Dependencies);
                }
            }
        }
        let first = if last == 0 {
            0
        } else {
            last.saturating_sub(CAPACITY as u64 - 1).max(1)
        };
        let page: &'p Page = p;
        Ok((first, last, (start..stop).map(move |j| body(page, j))))
    }
    pub fn event(
        &mut self,
        seq: u64,
        d: &mut Descriptor,
        map: &mut Page,
        p: &mut Page,
    ) -> Result<Slot, Error<F::Error>> {
        d.copy_from_slice(self.active_descriptor(p)?);
        let last = self.event_map(d, map)?;
        if seq == 0 || seq > last || last - seq >= CAPACITY as u64 {
            return Err(Error::InvalidEdit);
        }
        let at = pos(seq);
        self.event_read_page(map, DATA + at / HALF, p)?;
        self.event_read_page(map, at / 21, p)?;
        let b = body(p, at % 21);
        let head = registration::read(d, self.instance()).ok_or(Error::Dependencies)?;
        if !valid_key(b, seq, head.boot, head.order) {
            return Err(Error::Dependencies);
        }
        Ok(*b)
    }
    pub fn append_event(
        &mut self,
        expected: u64,
        e: Event<'_>,
        d: &mut Descriptor,
        map: &mut Page,
        p: &mut Page,
        verify: impl FnOnce(&Slot, u64) -> bool,
    ) -> Result<Slot, Error<F::Error>> {
        self.event_with_state(expected, e, d, map, p, verify, |_| {})
    }
    pub(super) fn event_with_state(
        &mut self,
        expected: u64,
        e: Event<'_>,
        d: &mut Descriptor,
        map: &mut Page,
        p: &mut Page,
        verify: impl FnOnce(&Slot, u64) -> bool,
        update: impl FnOnce(&mut Descriptor),
    ) -> Result<Slot, Error<F::Error>> {
        self.event_inner(expected, e, d, map, p, verify, update, None, None)
    }
    /// The serialized owner must establish one unchanged cause independently
    /// of the observer. An unrelated append never inherits this authorization.
    #[cfg(feature = "f1-local")]
    pub fn append_same_outage(
        &mut self,
        expected: u64,
        e: Event<'_>,
        basis: u64,
        d: &mut Descriptor,
        map: &mut Page,
        p: &mut Page,
        verify: impl FnOnce(&Slot, u64) -> bool,
    ) -> Result<Slot, Error<F::Error>> {
        self.event_inner(expected, e, d, map, p, verify, |_| {}, None, Some(basis))
    }
    fn event_inner(
        &mut self,
        expected: u64,
        e: Event<'_>,
        d: &mut Descriptor,
        map: &mut Page,
        p: &mut Page,
        verify: impl FnOnce(&Slot, u64) -> bool,
        update: impl FnOnce(&mut Descriptor),
        proof: Option<&offline::Evidence<'_>>,
        shared_basis: Option<u64>,
    ) -> Result<Slot, Error<F::Error>> {
        if self.generation() != expected || self.staged() || self.uncertain() {
            return Err(Error::Conflict);
        }
        d.copy_from_slice(self.active_descriptor(p)?);
        let prev = self.event_map(d, map)?;
        let head = registration::read(d, self.instance()).ok_or(Error::Dependencies)?;
        if head.boot == 0
            || e.dictionary_revision == 0
            || (prev != 0 && get(map, 48) != e.dictionary_revision)
        {
            return Err(Error::Dependencies);
        }
        let g = expected.checked_add(1).ok_or(Error::Exhausted)?;
        let mut pick = offline::Choice::oldest(
            pos(e.next_seq.max(1)),
            e.next_seq.saturating_sub(CAPACITY as u64),
        );
        if let Some(evidence) = proof {
            pick = self.choose_offline(prev, d, map, p, evidence)?;
        }
        #[cfg(feature = "f1")]
        let observing = crate::f1_ap::live::active();
        #[cfg(not(feature = "f1-local"))]
        let _ = shared_basis;
        #[cfg(feature = "f1-local")]
        let common = if let Some(basis) = shared_basis {
            if prev <= CAPACITY as u64 || proof.is_some() {
                return Err(Error::Conflict);
            }
            let victim = prev - CAPACITY as u64;
            match self.loss(0, d, p) {
                Ok(x)
                    if x.event()
                        && x.first == 1
                        && x.last() == Some(victim)
                        && x.boot == head.boot
                        && x.version == 1
                        && x.attempt == 0
                        && x.basis % 8 == 5
                        && x.basis == basis =>
                {
                    Some((0, x.basis))
                }
                _ => return Err(Error::Conflict),
            }
        } else {
            None
        };
        let (seq, order) = registration::advance(d, head, STREAM).ok_or(Error::Exhausted)?;
        if seq != e.next_seq {
            return Err(Error::Conflict);
        }
        let mut b = [0; 192];
        b[..4].copy_from_slice(&STREAM.to_le_bytes());
        b[4] = 1;
        put(&mut b, 8, seq);
        put(&mut b, 16, order);
        put(&mut b, 24, head.boot);
        put(&mut b, 32, e.mono_us);
        put(&mut b, 48, e.config_revision);
        b[61] = 1;
        b[62] = 128;
        b[64..].copy_from_slice(e.payload);
        if !verify(&b, e.dictionary_revision) {
            return Err(Error::Dependencies);
        }
        let at = pick.at;
        let i = at / 21;
        let j = at % 21;
        let block = at / HALF;
        let spare_data = spare(map, prev, false).ok_or(Error::Dependencies)?;
        if at < used(prev) {
            self.event_read_page(map, DATA + block, p)?;
            self.event_read_page(map, i, p)?;
            let old = *body(p, j);
            if !valid_key(&old, pick.seq, head.boot, head.order) {
                return Err(Error::Dependencies);
            }
            #[cfg(feature = "f1-local")]
            self.history_before_event(at, &old, get(map, 48));
            if pick.charge {
                let deps = dependencies(self.instance(), &old, get(map, 48));
                #[cfg(feature = "f1-local")]
                {
                    let stream = u32::from_le_bytes(old[120..124].try_into().unwrap());
                    let deps = if deps == 1 && stream != 1 {
                        self.f1_loss_index(stream, d, p)?
                            .map_or(u64::MAX, |id| 1u64 << (id - 1))
                    } else {
                        deps
                    };
                    self.account_event_loss(
                        pick.confirmed,
                        common,
                        0,
                        Some(deps),
                        get(&old, 16),
                        get(&old, 24),
                        get(&old, 32),
                        get(&old, 8),
                        1,
                        d,
                        p,
                    )?;
                }
                #[cfg(not(feature = "f1-local"))]
                self.account_attempt(
                    0,
                    Some(deps),
                    get(&old, 16),
                    get(&old, 24),
                    get(&old, 32),
                    get(&old, 8),
                    1,
                    d,
                    p,
                )?;
            }
        } else {
            let next = spare(map, prev, true).ok_or(Error::Dependencies)?;
            if at % HALF == 0 {
                p.fill(0);
                p[..5].copy_from_slice(b"M1ES\x01");
                p[5] = block as u8;
                p[8..32].copy_from_slice(&self.instance())
            } else {
                self.event_read_page(map, DATA + block, p)?
            }
            put(p, 32, g);
            let k = 64 + 3 * (at % HALF);
            p[k..k + 2].copy_from_slice(&LINK.to_le_bytes());
            seal(p);
            self.stage(Region::EventStatus, next.into(), p)?;
            bind(map, DATA + block, next, p)
        }
        if at == used(prev) && j == 0 {
            event_page::initialize(p, i as u16)
        } else {
            self.event_read_page(map, i, p)?
        }
        if !event_page::write(p, i as u16, g, j, &b) {
            return Err(Error::Dependencies);
        }
        let (region, physical) = data(spare_data);
        self.stage(region, physical, p)?;
        bind(map, i, spare_data, p);
        let m = &mut d[BASE..END];
        m[..5].copy_from_slice(b"M1EV\x01");
        m[5] ^= 1;
        put(m, 8, g);
        map[..8].copy_from_slice(&m[..8]);
        map[8..32].copy_from_slice(&self.instance());
        put(map, 32, g);
        put(map, 40, seq);
        put(map, 48, e.dictionary_revision);
        map[56..60].copy_from_slice(&STREAM.to_le_bytes());
        map[120..122].copy_from_slice(&LINK.to_le_bytes());
        let bank = u32::from(m[5]);
        map[64..120].copy_from_slice(&d[8..64]);
        seal(map);
        d[BASE + 16..BASE + 20].copy_from_slice(&map[60..64]);
        self.stage(Region::Protected, 258 + bank, map)?;
        update(d);
        self.publish_status(d, p)?;
        let confirmed = if proof.is_some() {
            d.copy_from_slice(self.active_descriptor(p)?);
            if self.event_map(d, map)? != seq {
                return Err(Error::Dependencies);
            }
            self.event_read_page(map, DATA + block, p)?;
            self.event_read_page(map, i, p)?;
            *body(p, j)
        } else {
            self.event(seq, d, map, p)?
        };
        if confirmed != b {
            return Err(Error::Dependencies);
        }
        #[cfg(feature = "f1")]
        {
            use crate::f1_observer::{live, records};
            let added = super::catalog::source_change(d, g).is_some();
            if observing {
                if added || !self.observe_event(&confirmed, &b, g, e.dictionary_revision, d, map, p)
                {
                    crate::f1_ap::live::lost(e.mono_us);
                }
            } else if seq > CAPACITY as u64 || get(map, 48) != e.dictionary_revision {
                live::lost(records::time(e.mono_us));
            } else {
                // event() verified the zero status and LINK in the active M1ES page.
                let source = if added {
                    let index = super::catalog::source_count(d);
                    let s = self.source(index, p)?;
                    let stream = super::catalog::stream_at(p, index).ok_or(Error::Dependencies)?;
                    if confirmed[120..124] != stream.to_le_bytes()
                        || s.config_revision != e.config_revision
                    {
                        return Err(Error::Dependencies);
                    }
                    Some((s, stream, index))
                } else {
                    None
                };
                records::event(g, e.dictionary_revision, LINK, &confirmed, source);
            }
        }
        Ok(b)
    }
}

// Resolve only local schema-1 encodings. For closures the earlier event
// precedes this victim in the FIFO, so its links are already accumulated.
fn dependencies(instance: [u8; 24], slot: &Slot, dictionary: u64) -> u64 {
    let b = &slot[64..];
    if dictionary != crate::manifest::EVENT_DICTIONARY
        || b[32..56] != instance
        || b[76] != 1
        || b[..4] != b[4..8]
        || b[1..4] != [0; 3]
        || get(b, 8) != 1
        || b[78..80] != [0; 2]
        || b[60..76] != [0; 16]
        || b[80..88] != [0; 8]
        || b[108..] != [0; 20]
    {
        return u64::MAX;
    }
    if b[0] == 1
        && b[77] == 0
        && b[56..60] == [0; 4]
        && b[16..32] == [0; 16]
        && b[88..108] == [0; 20]
    {
        return 0;
    }
    if !crate::registration::is_raw_stream(u32::from_le_bytes(b[56..60].try_into().unwrap()))
        || get(b, 88) != get(slot, 24)
    {
        return u64::MAX;
    }
    match (b[0], b[77]) {
        (5 | 9, 5 | 7) if b[96..108] == [0; 12] => 1,
        (11, 22 | 23)
            if (1..get(slot, 8)).contains(&get(b, 96)) && b[104..108] == 1u32.to_le_bytes() =>
        {
            1
        }
        _ => u64::MAX,
    }
}
