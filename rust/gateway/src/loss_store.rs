//! Local raw, environmental and event streams without a second copy.
//! Each independent eviction is a separate cause until commonality is proven.
//! The active root owns both the selected emergency page and the interval map.
use super::{
    clock_store,
    status::{State, Status},
    Descriptor, Error, Flash, Page, Region, Slot, Store, PAGE,
};
use crate::placement::Reason;
use atomfast_core::{
    afm::page_crc,
    loss::{Interval, Role, CAPACITY, OUTCOME_UNKNOWN, RESTORE_UNCERTAIN, TIMED},
};
#[path = "loss_context.rs"]
mod context;
#[path = "loss_debt.rs"]
mod debt;
pub use debt::Debt;
#[path = "loss_export.rs"]
pub mod export;
const BASE: usize = clock_store::END;
pub(crate) const ROWS: usize = 63;
pub(crate) const PAGES: usize = CAPACITY / ROWS;
const MAP: usize = BASE + 48;
pub(crate) const END: usize = MAP + 6 * PAGES + 16;
const _: () = assert!(END <= super::DESCRIPTOR);
const FIRST: u32 = 260;
// Two of the four unallocated status reserve pages, outside status and
// batch mappings. Every occupied page is selected explicitly by the root.
fn physical(id: usize) -> u32 {
    if id < PAGES {
        FIRST + id as u32
    } else {
        256 + (id - PAGES) as u32
    }
}
fn wide(b: &[u8], k: usize) -> u64 {
    u64::from_le_bytes(b[k..k + 8].try_into().unwrap())
}
fn put(b: &mut [u8], k: usize, v: u64) {
    b[k..k + 8].copy_from_slice(&v.to_le_bytes())
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Totals {
    /// All measurements, including environmental readings.
    pub lost: u64,
    pub environment: u64,
    pub events: u64,
    pub events_without_detail: u64,
    pub last_id: u64,
    pub without_detail: u64,
    pub first_order: u64,
    pub last_order: u64,
}
// A position follows creation order even when its encoded identifier skips values.
fn ordinal(id: u64) -> Option<u64> {
    #[cfg(feature = "f1-local")]
    {
        context::f1::ordinal(id)
    }
    #[cfg(not(feature = "f1-local"))]
    {
        Some(id)
    }
}

impl Totals {
    pub(crate) fn count(self) -> usize {
        if cfg!(feature = "f1-local") {
            ordinal(self.last_id).unwrap_or(0).min(CAPACITY as u64) as usize
        } else {
            self.lost.saturating_add(self.events).min(CAPACITY as u64) as usize
        }
    }
    fn next(self, order: u64, event: bool, reason: u8, extend: bool) -> Option<Self> {
        if order == 0 {
            return None;
        }
        let mut t = self;
        t.first_order = if self.count() == 0 {
            order
        } else {
            self.first_order.min(order)
        };
        t.last_order = self.last_order.max(order);
        if event {
            t.events = t.events.checked_add(1)?
        } else {
            t.lost = t.lost.checked_add(1)?
        }
        #[cfg(feature = "f1-local")]
        {
            if !(1..=5).contains(&reason) || (reason == 5) != event {
                return None;
            }
            if !extend {
                if self.count() == CAPACITY {
                    if event || self.events_without_detail < self.events {
                        t.events_without_detail = t.events_without_detail.checked_add(1)?;
                    } else {
                        // ХР-06: never replace a measurement without detail.
                        return None;
                    }
                    if event {
                        return Some(t);
                    }
                }
                t.last_id = context::f1::issue(self.last_id, reason)?;
            }
            Some(t)
        }
        #[cfg(not(feature = "f1-local"))]
        {
            let _ = (reason, extend);
            if self.count() < CAPACITY || (!event && self.lost < CAPACITY as u64) {
                t.last_id = t.last_id.checked_add(1)?;
                if t.last_id > atomfast_core::loss::LAST_ID {
                    return None;
                }
            }
            t.without_detail = t.lost.saturating_sub(CAPACITY as u64);
            t.events_without_detail = t
                .events
                .saturating_sub((CAPACITY as u64).saturating_sub(t.lost));
            Some(t)
        }
    }
}
fn oldest(m: &[u8]) -> Option<usize> {
    u16::from_le_bytes([m[44], m[45]])
        .checked_sub(1)
        .map(usize::from)
}
fn id(d: &Descriptor, i: usize) -> usize {
    let k = MAP + 6 * i;
    u16::from_le_bytes([d[k], d[k + 1]]) as usize
}
fn allocation(d: &Descriptor, n: usize) -> Option<usize> {
    let mut occupied = [false; PAGES + 2];
    let used = n.div_ceil(ROWS);
    if d[MAP + 6 * used..END - 16].iter().any(|&v| v != 0) {
        return None;
    }
    for i in 0..used {
        let flag = occupied.get_mut(id(d, i))?;
        if *flag {
            return None;
        }
        *flag = true;
    }
    occupied.iter().position(|&v| !v)
}
fn sealed(p: &Page, tag: &[u8; 4], instance: [u8; 24], limit: u64, crc: &[u8]) -> bool {
    &p[..4] == tag
        && p[4] == 1
        && p[8..32] == instance
        && (1..=limit).contains(&wide(p, 32))
        && &p[60..64] == crc
        && p[60..64] == page_crc(p).to_le_bytes()
}
fn seal(p: &mut Page, tag: &[u8; 4], instance: [u8; 24], g: u64) -> [u8; 4] {
    p[..4].copy_from_slice(tag);
    p[4] = 1;
    p[8..32].copy_from_slice(&instance);
    put(p, 32, g);
    let crc = page_crc(p).to_le_bytes();
    p[60..64].copy_from_slice(&crc);
    crc
}
fn row(p: &Page, j: usize) -> Option<Interval> {
    let k = 64 + j * 64;
    Interval::decode(p[k..k + 64].try_into().ok()?)
}
struct Victim {
    source: u32,
    order: u64,
    boot: u64,
    seq: u64,
    version: u32,
    mono: u64,
}
impl<F: Flash> Store<'_, F> {
    fn summary(
        &mut self,
        d: &Descriptor,
        p: &mut Page,
        limit: u64,
    ) -> Result<Totals, Error<F::Error>> {
        let m = &d[BASE..MAP];
        if m == [0; 48] {
            if d[MAP..END].iter().any(|&v| v != 0) {
                return Err(Error::Dependencies);
            }
            return Ok(Totals::default());
        }
        if &m[..5] != b"M1LQ\x01" || m[5] > 1 || m[6..8] != [0; 2] || m[46..] != [0; 2] {
            return Err(Error::Dependencies);
        }
        self.media
            .read(Region::Protected, u32::from(m[5]) * PAGE as u32, p)?;
        let at = debt::offset(p);
        let t = Totals {
            lost: wide(p, at),
            environment: wide(p, 52),
            events: wide(p, at + 32),
            events_without_detail: wide(p, at + 40),
            last_id: wide(p, at + 48),
            without_detail: wide(p, at + 8),
            first_order: wide(p, at + 16),
            last_order: wide(p, at + 24),
        };
        if !sealed(p, b"M1LQ", self.instance(), limit, &m[16..20])
            || p[5..8] != m[5..8]
            || wide(p, 32) != wide(m, 8)
            || &p[44..48] != b"M1LC"
            || Debt::read(t, d, p).is_none()
            || !debt::valid_tail(p, at, t)
            || wide(d, END - 16) != t.events
            || wide(d, END - 8) != t.last_id
            || ordinal(t.last_id).is_none()
            || t.last_id < t.count() as u64
            || t.last_id > atomfast_core::loss::LAST_ID
            || t.events_without_detail > t.events
            || (!cfg!(feature = "f1-local")
                && t.events_without_detail
                    != t.events
                        .saturating_sub((CAPACITY as u64).saturating_sub(t.lost)))
            || {
                let rows = debt::counts(p).iter().map(|&x| u64::from(x)).sum::<u64>();
                let detailed = t.events - t.events_without_detail;
                if cfg!(feature = "f1-local") {
                    rows > detailed
                        || (rows == 0) != (detailed == 0)
                        || rows > t.count() as u64
                        || t.count() as u64 - rows > t.lost
                } else {
                    rows != detailed
                }
            }
            || oldest(m).map(|n| n / ROWS) != debt::counts(p).iter().position(|&x| x != 0)
            || oldest(m).is_some_and(|i| i >= t.count())
            || wide(m, 20) != t.lost
            || wide(m, 28) != t.first_order
            || wide(m, 36) != t.last_order
            || t.environment > t.lost
            || (!cfg!(feature = "f1-local") && t.environment > CAPACITY as u64)
            || t.count() == 0
            || t.first_order == 0
            || t.first_order > t.last_order
            || t.without_detail
                != if cfg!(feature = "f1-local") {
                    0
                } else {
                    t.lost.saturating_sub(CAPACITY as u64)
                }
            || allocation(d, t.count()).is_none()
        {
            return Err(Error::Dependencies);
        }
        Ok(t)
    }
    fn loss_page(
        &mut self,
        d: &Descriptor,
        i: usize,
        n: usize,
        p: &mut Page,
        limit: u64,
    ) -> Result<(), Error<F::Error>> {
        let start = i * ROWS;
        if start >= n || n > CAPACITY {
            return Err(Error::Dependencies);
        }
        let size = (n - start).min(ROWS);
        let k = MAP + i * 6;
        self.media
            .read(Region::Protected, physical(id(d, i)) * PAGE as u32, p)?;
        if !sealed(p, b"M1LI", self.instance(), limit, &d[k + 2..k + 6])
            || p[5] != size as u8
            || p[6..8] != (i as u16).to_le_bytes()
            || p[40..60] != [0; 20]
            || p[64 + size * 64..].iter().any(|&v| v != 0)
        {
            return Err(Error::Dependencies);
        }
        for j in 0..size {
            let v = row(p, j).ok_or(Error::Dependencies)?;
            let n = ordinal(v.id()).ok_or(Error::Dependencies)?;
            let last = wide(d, END - 8);
            if (n != (start + j + 1) as u64 && (v.event() || n <= CAPACITY as u64 || v.id() > last))
                || (cfg!(feature = "f1-local")
                    && ((v.id() % 8 == 5) != v.event()
                        || v.id() > last
                        || (ordinal(last) == Some(n) && last != v.id())))
                || v.event() != (v.stream == 2)
                || (!cfg!(feature = "f1-local")
                    && v.stream > 2
                    && (v.version != 1 || v.attempt != 0 || v.start_us == 0))
                || v.role != Role::Independent
                || (v.additional != 0 && !cfg!(feature = "f1-local"))
                || v.flags
                    != (TIMED
                        | RESTORE_UNCERTAIN
                        | u8::from(v.event())
                        | if cfg!(feature = "f1-local") && v.event() {
                            v.flags & atomfast_core::loss::CONFIRMED
                        } else {
                            0
                        }
                        | if v.attempt == 0 { 0 } else { OUTCOME_UNKNOWN })
                || (v.additional == 0 && v.start_us != v.end_us)
                || (v.attempt != 0 && (v.event() || v.attempt >= wide(p, 32)))
            {
                return Err(Error::Dependencies);
            }
        }
        Ok(())
    }
    pub(crate) fn check_losses(
        &mut self,
        d: &Descriptor,
        p: &mut Page,
    ) -> Result<Totals, Error<F::Error>> {
        self.validate_losses(d, p, |_| {})
    }
    fn validate_losses(
        &mut self,
        d: &Descriptor,
        p: &mut Page,
        mut visit: impl FnMut(Interval),
    ) -> Result<Totals, Error<F::Error>> {
        let t = self.summary(d, p, self.generation())?;
        if t.count() == 0 {
            return Ok(t);
        }
        let mut counts = [0u8; PAGES];
        counts.copy_from_slice(debt::counts(p));
        let mask = self.contexts(t, p)?;
        let mut remaining = [0u64; 62];
        let mut raw_mask = 0u64;
        let mut measured = 0u64;
        let mut service = 0u64;
        let mut unconfirmed = 0u64;
        let expected_unconfirmed = wide(p, context::UNCONFIRMED);
        for (i, n) in remaining.iter_mut().enumerate() {
            if let Some((source, count)) = context::entry(p, i as u32 + 3) {
                if crate::registration::last(d, self.instance(), source)
                    .is_none_or(|last| last < count)
                {
                    return Err(Error::Dependencies);
                }
                if crate::registration::is_raw_stream(source) {
                    raw_mask |= 1 << i;
                }
                *n = count;
            }
        }
        let mut first = None;
        let mut replacement = CAPACITY as u64;
        for i in 0..t.count().div_ceil(ROWS) {
            self.loss_page(d, i, t.count(), p, self.generation())?;
            let mut events = 0;
            for j in 0..usize::from(p[5]) {
                let v = row(p, j).ok_or(Error::Dependencies)?;
                if mask & (1 << v.context()) == 0 {
                    return Err(Error::Dependencies);
                }
                visit(v);
                let positions = 1 + u64::from(v.additional);
                if !v.event() {
                    measured = measured.checked_add(positions).ok_or(Error::Dependencies)?;
                }
                if v.stream > 2 {
                    if raw_mask & (1 << (v.stream - 3)) == 0
                        && (v.version != 1 || v.attempt != 0 || v.start_us == 0)
                    {
                        return Err(Error::Dependencies);
                    }
                    let n = &mut remaining[(v.stream - 3) as usize];
                    *n = n.checked_sub(positions).ok_or(Error::Dependencies)?;
                }
                if v.event() {
                    service = service.checked_add(positions).ok_or(Error::Dependencies)?;
                    if v.flags & atomfast_core::loss::CONFIRMED == 0 {
                        unconfirmed = unconfirmed
                            .checked_add(positions)
                            .ok_or(Error::Dependencies)?;
                    }
                    events += 1;
                    first.get_or_insert(i * ROWS + j);
                }
                let creation = ordinal(v.id()).ok_or(Error::Dependencies)?;
                if creation > CAPACITY as u64 {
                    replacement += 1;
                    if creation != replacement || first.is_some() {
                        return Err(Error::Dependencies);
                    }
                }
            }
            if events != counts[i] {
                return Err(Error::Dependencies);
            }
        }
        if remaining != [0; 62]
            || first != oldest(&d[BASE..MAP])
            || measured != t.lost - t.without_detail
            || service != t.events - t.events_without_detail
            || (cfg!(feature = "f1-local")
                && (expected_unconfirmed < unconfirmed
                    || expected_unconfirmed - unconfirmed > t.events_without_detail))
            || replacement
                != ordinal(t.last_id)
                    .ok_or(Error::Dependencies)?
                    .max(CAPACITY as u64)
        {
            return Err(Error::Dependencies);
        }
        Ok(t)
    }
    /// Read only the selected root and its sealed totals. A full interval
    /// audit remains a separate operation outside the HTTP polling loop.
    /// Authoritative S1 event links, including evictions without an interval.
    /// MAX means that events cannot be released from this local evidence.
    pub fn event_loss_dependencies(
        &mut self,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<u64, Error<F::Error>> {
        let t = self.loss_totals(d, p)?;
        self.contexts(t, p)?;
        Ok(context::dependencies(t, p))
    }
    pub(crate) fn loss_totals(
        &mut self,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<Totals, Error<F::Error>> {
        if !self.settled() {
            return Err(Error::Conflict);
        }
        d.copy_from_slice(self.active_descriptor(p)?);
        self.summary(d, p, self.generation())
    }
    /// Validate one sealed interval page and borrow it until serialization ends.
    pub(crate) fn loss_block<'p>(
        &mut self,
        i: usize,
        d: &mut Descriptor,
        p: &'p mut Page,
    ) -> Result<Option<(Totals, impl ExactSizeIterator<Item = Interval> + 'p)>, Error<F::Error>>
    {
        let t = self.loss_totals(d, p)?;
        let n = t.count();
        if i >= n.div_ceil(ROWS).max(1) {
            return Ok(None);
        }
        let len = (n - i * ROWS).min(ROWS);
        if len > 0 {
            let events = debt::counts(p)[i];
            let mask = self.contexts(t, p)?;
            self.loss_page(d, i, n, p, self.generation())?;
            if (0..len).any(|j| row(p, j).is_none_or(|v| mask & (1 << v.context()) == 0)) {
                return Err(Error::Dependencies);
            }
            if (0..len)
                .filter(|&j| row(p, j).is_some_and(|v| v.event()))
                .count()
                != usize::from(events)
            {
                return Err(Error::Dependencies);
            }
        }
        Ok(Some((
            t,
            (0..len).map(move |j| row(p, j).expect("validated immutable loss page")),
        )))
    }
    pub fn losses(&mut self, d: &mut Descriptor, p: &mut Page) -> Result<Totals, Error<F::Error>> {
        d.copy_from_slice(self.active_descriptor(p)?);
        self.check_losses(d, p)
    }
    pub fn loss(
        &mut self,
        index: usize,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<Interval, Error<F::Error>> {
        d.copy_from_slice(self.active_descriptor(p)?);
        let t = self.summary(d, p, self.generation())?;
        let n = t.count();
        let mask = self.contexts(t, p)?;
        if index >= n {
            return Err(Error::InvalidEdit);
        }
        self.loss_page(d, index / ROWS, n, p, self.generation())?;
        row(p, index % ROWS)
            .filter(|v| mask & (1 << v.context()) != 0)
            .ok_or(Error::Dependencies)
    }

    /// Resolve an AFQ1 index under the active root, including after reboot.
    pub fn environment_loss(
        &mut self,
        index: u32,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<(u32, u64), Error<F::Error>> {
        let t = self.loss_totals(d, p)?;
        self.contexts(t, p)?;
        context::entry(p, index).ok_or(Error::Dependencies)
    }

    fn victim(
        &mut self,
        b: &Slot,
        status: Status,
        p: &mut Page,
    ) -> Result<Victim, Error<F::Error>> {
        if b[24] == 3 {
            if (cfg!(feature = "f1-local")
                && crate::registration::is_raw_stream(u32::from_le_bytes(
                    b[28..32].try_into().unwrap(),
                )))
                || status.state != State::Ready
                || !status.correction
                || !status.internal
                || status.card
                || b[..24] != self.instance()
            {
                return Err(Error::Conflict);
            }
            let mut c =
                self.active_environment(u32::from_le_bytes(b[28..32].try_into().unwrap()), p)?;
            c.seq = wide(b, 40);
            c.registration_order = wide(b, 48);
            c.boot = wide(b, 56);
            c.read_us = wide(b, 64);
            let active = self.active_descriptor(p)?;
            let head =
                crate::registration::read(active, self.instance()).ok_or(Error::Dependencies)?;
            if !crate::registration::covers(active, head, b)
                || c.read_us == 0
                || crate::poll::record::decode(b, &c).is_err()
            {
                return Err(Error::Dependencies);
            }
            return Ok(Victim {
                source: c.source.stream,
                order: c.registration_order,
                boot: c.boot,
                seq: c.seq,
                version: 1,
                mono: c.read_us,
            });
        }
        let raw = atomfast_core::raw::decode(b).map_err(|_| Error::Dependencies)?;
        let m = raw.meta;
        if !crate::registration::is_raw_stream(m.stream) || m.instance != self.instance() {
            return Err(Error::Conflict);
        }
        Ok(Victim {
            source: m.stream,
            order: m.registration_order,
            boot: m.boot,
            seq: m.seq,
            version: m.version,
            mono: raw.mono_us,
        })
    }
    pub(super) fn check_loss_change(
        &mut self,
        d: &Descriptor,
        edits: &[super::Edit<'_>],
        p: &mut Page,
        attempt: u64,
    ) -> Result<(), Error<F::Error>> {
        let mut replace = edits
            .iter()
            .filter(|e| matches!(e.change, super::Change::Replace));
        let Some(edit) = replace.next() else {
            if self.active_descriptor(p)?[BASE..END] != d[BASE..END] {
                return Err(Error::Dependencies);
            }
            return Ok(());
        };
        if replace.next().is_some() || edit.index >= atomfast_core::afm::SLOTS {
            return Err(Error::InvalidEdit);
        }
        self.read_page(edit.page, p)?;
        let k = 64 + edit.index * 192;
        let b: Slot = p[k..k + 192].try_into().unwrap();
        if &b == edit.slot {
            return Err(Error::Conflict);
        }
        let slot = edit.page as usize * atomfast_core::afm::SLOTS + edit.index;
        let status = self.victim_status(slot, p)?;
        let r = self.victim(&b, status, p)?;
        match status.state {
            State::Witnessed => {
                if self.active_descriptor(p)?[BASE..END] != d[BASE..END] {
                    return Err(Error::Dependencies);
                }
                return Ok(());
            }
            // Closed batches no longer hold an attempt. Neither a stored reply
            // nor an unanswered request is an independent witness.
            State::Ready | State::Stored | State::Unknown if attempt == 0 => {}
            State::Sending if attempt != 0 => {}
            _ => return Err(Error::Conflict),
        }
        let g = self.generation().checked_add(1).ok_or(Error::Exhausted)?;
        let old = self.active_descriptor(p)?;
        let lost = wide(old, BASE + 20);
        let mut prior = Totals {
            lost,
            environment: 0,
            events: wide(old, END - 16),
            events_without_detail: wide(old, END - 16)
                .saturating_sub((CAPACITY as u64).saturating_sub(lost)),
            last_id: wide(old, END - 8),
            without_detail: lost.saturating_sub(CAPACITY as u64),
            first_order: wide(old, BASE + 28),
            last_order: wide(old, BASE + 36),
        };
        let n = prior.count();
        let pos = if n < CAPACITY {
            n
        } else {
            oldest(&old[BASE..MAP]).unwrap_or(CAPACITY)
        };
        let i = pos / ROWS;
        let offset = MAP + 6 * i;
        if d[BASE + 5] != (old[BASE + 5] ^ 1)
            || wide(d, BASE + 8) != g
            || old[MAP..offset] != d[MAP..offset]
            || (pos < CAPACITY
                && (old[offset + 6..END - 16] != d[offset + 6..END - 16]
                    || Some(id(d, i)) != allocation(old, n)))
        {
            return Err(Error::Dependencies);
        }
        let mut index = 1;
        let mut expected_count = 0;
        let mut moved_extra = 0;
        if n != 0 {
            let bank = old[BASE + 5];
            let crc: [u8; 4] = old[BASE + 16..BASE + 20].try_into().unwrap();
            if cfg!(feature = "f1-local") && pos < n {
                let address = physical(id(old, i));
                let checksum: [u8; 4] = old[offset + 2..offset + 6].try_into().unwrap();
                self.media
                    .read(Region::Protected, address * PAGE as u32, p)?;
                if !sealed(p, b"M1LI", self.instance(), self.generation(), &checksum)
                    || p[6..8] != (i as u16).to_le_bytes()
                {
                    return Err(Error::Dependencies);
                }
                moved_extra = row(p, pos % ROWS)
                    .filter(|v| v.event())
                    .ok_or(Error::Dependencies)?
                    .additional;
            }
            self.media
                .read(Region::Protected, u32::from(bank) * PAGE as u32, p)?;
            if !sealed(p, b"M1LQ", self.instance(), self.generation(), &crc) {
                return Err(Error::Dependencies);
            }
            prior.environment = wide(p, 52);
            if cfg!(feature = "f1-local") {
                prior.events_without_detail = wide(p, debt::offset(p) + 40);
                prior.without_detail = 0;
            }
        }
        let mut next = prior
            .next(r.order, false, (wide(d, END - 8) % 8) as u8, false)
            .ok_or(Error::Exhausted)?;
        next.events_without_detail = next
            .events_without_detail
            .checked_add(u64::from(moved_extra))
            .ok_or(Error::Exhausted)?;
        if r.source != 1 {
            if pos >= CAPACITY {
                return Err(Error::Exhausted);
            }
            next.environment = next.environment.checked_add(1).ok_or(Error::Exhausted)?;
            self.contexts(prior, p)?;
            index = context::record(p, r.source).ok_or(Error::Exhausted)?;
            expected_count = context::entry(p, index).ok_or(Error::Dependencies)?.1;
        }
        if self.summary(d, p, g)? != next
            || Debt::read(next, d, p).is_none_or(|state| state.pending & (1u64 << (index - 1)) == 0)
        {
            return Err(Error::Dependencies);
        }
        self.contexts(next, p)?;
        if index > 2 && context::entry(p, index) != Some((r.source, expected_count)) {
            return Err(Error::Dependencies);
        }
        let key = context::current(d).ok_or(Error::Dependencies)?;
        let ctx = context::find(p, &key).ok_or(Error::Dependencies)?;
        if pos < CAPACITY {
            self.loss_page(d, i, next.count(), p, g)?;
            let v = row(p, pos % ROWS).ok_or(Error::Dependencies)?;
            if wide(p, 32) != g
                || v.event()
                || v.stream != index
                || v.attempt != attempt
                || v.context() != ctx
                || v.id() != next.last_id
                || (v.boot, v.first, v.version, v.start_us) != (r.boot, r.seq, r.version, r.mono)
            {
                return Err(Error::Dependencies);
            }
        }
        Ok(())
    }
    pub(crate) fn stage_loss(
        &mut self,
        body: &Slot,
        prior: Status,
        d: &mut Descriptor,
        p: &mut Page,
        reason: Reason,
    ) -> Result<(), Error<F::Error>> {
        self.stage_interrupted(body, prior, d, p, 0, reason)
    }
    pub(crate) fn stage_interrupted(
        &mut self,
        body: &Slot,
        prior: Status,
        d: &mut Descriptor,
        p: &mut Page,
        attempt: u64,
        reason: Reason,
    ) -> Result<(), Error<F::Error>> {
        let v = self.victim(body, prior, p)?;
        if prior.card
            || !prior.internal
            || !matches!(
                (prior.state, attempt),
                (
                    State::Ready | State::Witnessed | State::Stored | State::Unknown,
                    0
                ) | (State::Sending, 1..)
            )
            || self.staged()
            || self.uncertain()
        {
            return Err(Error::Conflict);
        }
        if prior.state == State::Witnessed {
            // Rechecked against the active root at commit, including the binding.
            return Ok(());
        }
        let code = match reason {
            Reason::Free => return Err(Error::Conflict),
            Reason::Confirmed => 1,
            Reason::Disabled => 2,
            Reason::Reclaim => 3,
            Reason::Own => 4,
        };
        self.account_stream(
            v.source, code, None, false, attempt, None, v.order, v.boot, v.mono, v.seq, v.version,
            d, p,
        )
    }
    #[cfg(test)]
    fn account(
        &mut self,
        event: bool,
        order: u64,
        boot: u64,
        mono: u64,
        seq: u64,
        version: u32,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        self.account_attempt(
            0,
            event.then_some(u64::MAX),
            order,
            boot,
            mono,
            seq,
            version,
            d,
            p,
        )
    }
    #[cfg(any(test, not(feature = "f1-local")))]
    pub(super) fn account_attempt(
        &mut self,
        attempt: u64,
        event_dependencies: Option<u64>,
        order: u64,
        boot: u64,
        mono: u64,
        seq: u64,
        version: u32,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        self.account_stream(
            1,
            if event_dependencies.is_some() { 5 } else { 4 },
            None,
            false,
            attempt,
            event_dependencies,
            order,
            boot,
            mono,
            seq,
            version,
            d,
            p,
        )
    }
    #[cfg(feature = "f1-local")]
    pub(super) fn account_event_loss(
        &mut self,
        confirmed: bool,
        common: Option<(usize, u64)>,
        attempt: u64,
        event_dependencies: Option<u64>,
        order: u64,
        boot: u64,
        mono: u64,
        seq: u64,
        version: u32,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        if event_dependencies.is_none() || attempt != 0 {
            return Err(Error::Dependencies);
        }
        self.account_stream(
            1,
            5,
            common,
            confirmed,
            attempt,
            event_dependencies,
            order,
            boot,
            mono,
            seq,
            version,
            d,
            p,
        )
    }

    fn account_stream(
        &mut self,
        source: u32,
        reason: u8,
        common: Option<(usize, u64)>,
        confirmed: bool,
        attempt: u64,
        event_dependencies: Option<u64>,
        order: u64,
        boot: u64,
        mono: u64,
        seq: u64,
        version: u32,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        if self.staged()
            || self.uncertain()
            || self.active_descriptor(p)?[BASE..END] != d[BASE..END]
        {
            return Err(Error::Conflict);
        }
        let g = self.generation().checked_add(1).ok_or(Error::Exhausted)?;
        let prev = self.summary(d, p, self.generation())?;
        let mut state = Debt::read(prev, d, p).ok_or(Error::Dependencies)?;
        let event = event_dependencies.is_some();
        // Only a caller with independent evidence of one cause can supply a
        // position and its exact basis. An ordinary eviction is independent.
        if let Some((at, basis)) = common {
            if !cfg!(feature = "f1-local")
                || at >= prev.count()
                || basis % 8 != u64::from(reason)
                || debt::frozen(p)
            {
                return Err(Error::Dependencies);
            }
        }
        let mut t = prev
            .next(order, event, reason, common.is_some())
            .ok_or(Error::Exhausted)?;
        if source != 1 {
            if t.without_detail != prev.without_detail {
                return Err(Error::Exhausted);
            }
            t.environment = t.environment.checked_add(1).ok_or(Error::Exhausted)?;
        }
        // Validate the new row against the proposed high-water mark.
        // The active root keeps the previous mark until publication.
        put(d, END - 8, t.last_id);
        let n = prev.count();
        let mut counts = [0u8; PAGES];
        if n != 0 {
            counts.copy_from_slice(debt::counts(p));
        }
        let pin = if state.pinned != 0 && n != 0 && debt::frozen(p) {
            if t.events_without_detail > prev.events_without_detail && t.last_id != prev.last_id {
                state.pinned = 0;
                state.changed = 0;
                debt::Pin::Clear
            } else {
                debt::Pin::Keep
            }
        } else {
            debt::Pin::Clear
        };
        let (ctx, crc_context, stream) = self.prepare_context(
            d,
            prev,
            t,
            event_dependencies.unwrap_or(0),
            g,
            p,
            pin,
            (source != 1).then_some(source),
            confirmed,
        )?;
        let mut first = oldest(&d[BASE..MAP]);
        let pos = if let Some((at, _)) = common {
            Some(at)
        } else if n < CAPACITY {
            Some(n)
        } else if !event {
            first
        } else {
            None
        };
        if let Some(at) = pos {
            let i = at / ROWS;
            let j = at % ROWS;
            let spare = allocation(d, n).ok_or(Error::Dependencies)?;
            if j == 0 && at == n {
                p.fill(0)
            } else {
                self.loss_page(d, i, n, p, self.generation())?
            }
            if at < n && common.is_none() {
                let removed = row(p, j).filter(|v| v.event()).ok_or(Error::Dependencies)?;
                t.events_without_detail = t
                    .events_without_detail
                    .checked_add(u64::from(removed.additional))
                    .ok_or(Error::Exhausted)?;
                counts[i] = counts[i].checked_sub(1).ok_or(Error::Dependencies)?;
                first = (j + 1..ROWS)
                    .find(|&x| row(p, x).is_some_and(|v| v.event()))
                    .map(|x| i * ROWS + x);
            } else if event && common.is_none() {
                counts[i] += 1;
                first.get_or_insert(at);
            }
            let loss = Interval {
                stream: if event { 2 } else { stream },
                boot,
                start_us: mono,
                end_us: mono,
                first: seq,
                version,
                basis: t.last_id | (u64::from(ctx) << 56),
                attempt,
                flags: TIMED
                    | RESTORE_UNCERTAIN
                    | u8::from(event)
                    | if confirmed {
                        atomfast_core::loss::CONFIRMED
                    } else {
                        0
                    }
                    | if attempt == 0 { 0 } else { OUTCOME_UNKNOWN },
                role: Role::Independent,
                additional: 0,
            };
            let loss = if let Some((_, basis)) = common {
                let prior = row(p, j).ok_or(Error::Dependencies)?;
                if prior.basis != basis || prior.context() != ctx {
                    return Err(Error::Dependencies);
                }
                prior
                    .extend(&Interval { basis, ..loss })
                    .ok_or(Error::Dependencies)?
            } else {
                loss
            };
            let encoded = loss.encode().ok_or(Error::Dependencies)?;
            #[cfg(feature = "f1-local")]
            if at < n {
                self.history_before_loss(at, &row(p, j).ok_or(Error::Dependencies)?);
            }
            #[cfg(feature = "f1")]
            if !event {
                crate::f1_observer::records::loss(g, at, wide(d, BASE + 8), if at < n {row(p, j)} else {None}, loss);
            }
            let start = 64 + j * 64;
            p[start..start + 64].copy_from_slice(&encoded);
            p[5] = (t.count() - i * ROWS).min(ROWS) as u8;
            p[6..8].copy_from_slice(&(i as u16).to_le_bytes());
            let k = MAP + i * 6;
            d[k..k + 2].copy_from_slice(&(spare as u16).to_le_bytes());
            d[k + 2..k + 6].copy_from_slice(&seal(p, b"M1LI", self.instance(), g));
            self.stage(Region::Protected, physical(spare), p)?;
            self.loss_page(d, i, t.count(), p, g)?;
            if row(p, j) != Some(loss) {
                return Err(Error::Dependencies);
            }
        }
        if first.is_none() {
            if let Some(i) = counts.iter().position(|&cnt| cnt > 0) {
                self.loss_page(d, i, t.count(), p, g)?;
                first = Some(
                    i * ROWS
                        + (0..usize::from(p[5]))
                            .find(|&j| row(p, j).is_some_and(|v| v.event()))
                            .ok_or(Error::Dependencies)?,
                );
            }
        }
        d[BASE + 44..BASE + 46].copy_from_slice(&first.map_or(0, |x| (x + 1) as u16).to_le_bytes());
        put(d, END - 16, t.events);
        state.mark(prev, t, stream);
        self.stage_summary(d, p, t, g, state, &counts, crc_context, pin)
    }
    fn stage_summary(
        &mut self,
        d: &mut Descriptor,
        p: &mut Page,
        t: Totals,
        g: u64,
        state: Debt,
        counts: &[u8; PAGES],
        crc_context: [u8; 4],
        pin: debt::Pin<'_>,
    ) -> Result<(), Error<F::Error>> {
        self.pin_page(d, p, t, pin)?;
        state.write(d, p, t, g);
        p[312..312 + PAGES].copy_from_slice(counts);
        put(p, 288, t.events);
        put(p, 296, t.events_without_detail);
        put(p, 304, t.last_id);
        p[5] = d[BASE + 5] ^ 1;
        put(p, 256, t.lost);
        put(p, 264, t.without_detail);
        put(p, 272, t.first_order);
        put(p, 280, t.last_order);
        p[40..44].copy_from_slice(&crc_context);
        p[44..48].copy_from_slice(b"M1LC");
        let crc = seal(p, b"M1LQ", self.instance(), g);
        d[BASE..BASE + 8].copy_from_slice(&p[..8]);
        put(d, BASE + 8, g);
        put(d, BASE + 20, t.lost);
        put(d, BASE + 28, t.first_order);
        put(d, BASE + 36, t.last_order);
        d[BASE + 16..BASE + 20].copy_from_slice(&crc);
        self.stage(Region::Protected, u32::from(p[5]), p)?;
        if self.summary(d, p, g)? != t {
            return Err(Error::Dependencies);
        }
        self.contexts(t, p)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    mod flash {
        extern crate std;
        use crate as atomfast_gateway;
        include!("../tests/support/flash.rs");
    }
    use super::*;
    use crate::{
        afm_store::{
            catalog::{self, Source},
            registration,
            status::{self, Binding, Patch},
            Edit, DESCRIPTOR,
        },
        media::Media,
    };
    use atomfast_core::afm::Change as EditKind;
    use flash::{Chip, FMT, ID};
    const B: Binding = Binding {
        target: [0; 24],
        database_generation: 0,
        revision: 1,
        medium: [0; 16],
    };
    const READY: Status = Status {
        internal: true,
        card: false,
        state: State::Ready,
        correction: true,
    };
    fn test_id(n: u64, code: u64) -> u64 {
        if cfg!(feature = "f1-local") {
            8 * (n - 1) + code
        } else {
            n
        }
    }
    fn raw(seq: u64) -> Slot {
        let mut r = [0; 192];
        r[..24].copy_from_slice(&ID);
        for i in [24, 28, 32, 36, 56, 80, 93, 112, 120] {
            r[i] = 1
        }
        r[94] = 64;
        put(&mut r, 40, seq);
        put(&mut r, 48, seq);
        put(&mut r, 64, 10 * seq);
        r
    }
    #[cfg(feature = "f1-local")]
    include!("loss_context/f1_tests.rs");

    fn write(chip: &mut Chip, seq: u64) -> Result<(), Error<()>> {
        replace(chip, seq, Reason::Own)
    }

    fn replace(chip: &mut Chip, seq: u64, reason: Reason) -> Result<(), Error<()>> {
        let mut media = Media::new(chip).unwrap();
        let mut p = [0; PAGE];
        let mut d = [0; DESCRIPTOR];
        let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true)?;
        let expected = s.generation();
        let first = seq == 1;
        s.prepare_status(
            expected,
            B,
            &[Patch {
                slot: 0,
                expected: if first { Status::EMPTY } else { READY },
                next: READY,
            }],
            &mut d,
            &mut p,
        )?;
        if first {
            s.add_source(
                Source {
                    device: 1,
                    source_id: 1,
                    source_revision: 1,
                    config_revision: 1,
                    dictionary_revision: 1,
                },
                &mut d,
                &mut p,
            )?;
        } else {
            s.stage_loss(&raw(seq - 1), READY, &mut d, &mut p, reason)?;
        }
        let body = raw(seq);
        let e = Edit {
            slot: &body,
            page: 0,
            index: 0,
            change: if first {
                EditKind::Insert
            } else {
                EditKind::Replace
            },
        };
        s.commit(expected, &[e], &d, |_| true, &mut p)?;
        s.restore(&mut p)
    }
    fn seed() -> Chip {
        let mut c = Chip::default();
        let mut d = [0; DESCRIPTOR];
        let mut p = [0; PAGE];
        assert!(status::initialize(&mut d, B));
        assert!(registration::initialize(&mut d, ID));
        assert!(catalog::initialize(&mut d));
        Store::provision(&mut Media::new(&mut c).unwrap(), FMT, ID, &d, &mut p).unwrap();
        write(&mut c, 1).unwrap();
        c
    }

    #[test]
    fn frozen_publication_survives_each_interrupted_write() {
        use crate::volume::Volume;
        use atomfast_core::exchange::Operation;
        use export::{Access, Delivery};
        let mut base = Chip::default();
        let mut media = Media::new(&mut base).unwrap();
        let mut d = [0; DESCRIPTOR];
        let mut p = [0; PAGE];
        let area = [7; 24];
        let a = Access {
            epoch: 1,
            eligible: 3,
            debt: 3,
            dependencies: 0,
            full_due: true,
            dictionary: 1,
        };
        Volume {
            instance: ID,
            board: [2; 6],
            accounting_area: Some(area),
            binding: Binding {
                medium: [3; 16],
                ..B
            },
        }
        .prepare(&mut media, &mut d, &mut p)
        .unwrap();
        let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
        d.copy_from_slice(s.active_descriptor(&mut p).unwrap());
        s.account_attempt(0, Some(0), 1, 1, 1, 1, 1, &mut d, &mut p)
            .unwrap();
        s.publish_status(&d, &mut p).unwrap();
        let start = s.generation();
        let publish = |chip: &mut Chip, bytes: &mut [u8; 2944]| -> Result<bool, Error<()>> {
            let mut media = Media::new(chip).unwrap();
            let (mut d, mut p) = ([0; DESCRIPTOR], [0; PAGE]);
            let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true)?;
            let mut tx = Delivery::reserve(&mut s, area, a, bytes, &mut d, &mut p)?;
            tx.step(&mut s, Some(a), &mut d, &mut p)
        };
        let mut whole = base.clone();
        let mut expected = [0; 2944];
        assert!(publish(&mut whole, &mut expected).unwrap());
        let writes = whole.n - base.n;
        assert!(writes >= 8);
        let mut recovered = 0;
        for cut in 1..=writes {
            for limit in [88, 2177, PAGE] {
                let mut chip = base.clone();
                chip.cut = chip.n + cut;
                chip.limit = limit;
                assert!(publish(&mut chip, &mut [0; 2944]).is_err());
                let mut media = Media::new(&mut chip).unwrap();
                let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
                let mut bytes = [0; 2944];
                let g = s.generation();
                let mut result = Delivery::resume(&mut s, area, a, &mut bytes, &mut d, &mut p);
                if g < start + 2 {
                    assert!(result.is_err());
                    continue;
                }
                let tx = result.as_mut().unwrap();
                assert!(tx
                    .part(&mut s, Some(a), 0, Operation::Verify, &mut d, &mut p)
                    .is_err());
                assert!(tx.step(&mut s, Some(a), &mut d, &mut p).unwrap());
                assert_eq!(bytes, expected);
                recovered += 1;
            }
        }
        assert!(recovered > 0);
    }
    #[test]
    fn grouped_details_match_individual_frozen_rows_across_sparse_pages() {
        use crate::volume::Volume;
        use atomfast_core::exchange::Operation;
        use export::{Access, Delivery};
        for eligible in 1..=3 {
            let mut chip = Chip::default();
            let mut media = Media::new(&mut chip).unwrap();
            let binding = Binding {
                target: [1; 24],
                database_generation: 5,
                revision: 6,
                medium: [3; 16],
            };
            let area = [7; 24];
            let (mut d, mut p, mut bytes) = ([0; DESCRIPTOR], [0; PAGE], [0; 2944]);
            Volume {
                instance: ID,
                board: [2; 6],
                accounting_area: Some(area),
                binding,
            }
            .prepare(&mut media, &mut d, &mut p)
            .unwrap();
            let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
            d.copy_from_slice(s.active_descriptor(&mut p).unwrap());

            // Middle page is events only. Other pages interleave both streams.
            let event = |i: u64| (64..=126).contains(&i) || i % 3 == 0;
            for i in 1..=157 {
                s.account_attempt(0, event(i).then_some(0), i, 1, i, i, 1, &mut d, &mut p)
                    .unwrap();
                s.publish_status(&d, &mut p).unwrap();
            }
            let a = Access {
                epoch: 1,
                eligible,
                debt: 3,
                dependencies: 0,
                full_due: false,
                dictionary: 1,
            };
            let mut tx = Delivery::reserve(&mut s, area, a, &mut bytes, &mut d, &mut p).unwrap();
            while !tx.step(&mut s, Some(a), &mut d, &mut p).unwrap() {}
            // Add both kinds after freezing the partially filled last page.
            d.copy_from_slice(s.active_descriptor(&mut p).unwrap());
            for i in 158..=191 {
                s.account_attempt(0, event(i).then_some(0), i, 1, i, i, 1, &mut d, &mut p)
                    .unwrap();
                s.publish_status(&d, &mut p).unwrap();
            }
            let total = (1..=157)
                .filter(|&i| eligible == 3 || (eligible == 2) == event(i))
                .count();
            for start in [1, 37, 43, 63, total] {
                if start > total {
                    continue;
                }
                let mut parts = std::vec::Vec::new();
                let n = tx
                    .visit_details(
                        &mut s,
                        start as u32,
                        Operation::Verify,
                        44,
                        u16::MAX,
                        &mut d,
                        &mut p,
                        |i, f| {
                            assert_eq!(i, parts.len());
                            parts.push(f.encode());
                            Ok(())
                        },
                    )
                    .unwrap();
                assert_eq!(n, 44.min(total - start + 1));
                for (i, part) in parts.iter().enumerate() {
                    let expected = tx
                        .detail(
                            &mut s,
                            Some(a),
                            (start + i) as u64,
                            Operation::Verify,
                            &mut d,
                            &mut p,
                        )
                        .unwrap()
                        .0;
                    assert_eq!(*part, expected.encode());
                }
            }
            for (start, mask) in [(0, u16::MAX), (1, 0), (total as u32 + 1, u16::MAX)] {
                assert!(tx
                    .visit_details(
                        &mut s,
                        start,
                        Operation::Verify,
                        44,
                        mask,
                        &mut d,
                        &mut p,
                        |_, _| panic!("unexpected detail")
                    )
                    .is_err());
            }
            if eligible == 3 {
                use crate::afm_store::batch::Scratch;
                use atomfast_core::{
                    batch::request_header,
                    exchange::{Attempt, HEADER},
                    fragment::WIDTH,
                };
                let mut pair = [[0; PAGE]; 2];
                let mut patches = core::array::from_fn(|_| Patch {
                    slot: 0,
                    expected: Status::EMPTY,
                    next: Status::EMPTY,
                });
                // Every candidate is made from valid originals. Only the
                // relation to the first claim should prevent publication.
                for (worker, start, permit, op, valid) in [
                    (0, 1, 5, Operation::Verify, true),
                    (1, 44, 6, Operation::Verify, false),
                    (1, 46, 6, Operation::Verify, false),
                    (1, 45, 5, Operation::Verify, false),
                    (1, 45, 6, Operation::Insert, false),
                    (1, 45, 6, Operation::Verify, true),
                ] {
                    let g = s.generation() + 1;
                    let attempt = Attempt {
                        worker,
                        session: [4; 24],
                        grant: [permit; 24],
                        attempt: atomfast_core::loss::attempt_id(area, g).unwrap(),
                        target: binding.target,
                        database_generation: 5,
                        binding_revision: 6,
                        batch_generation: g,
                    };
                    let mut wire = request_header(&attempt, 44, HEADER + 44 * WIDTH)
                        .unwrap()
                        .to_vec();
                    for id in start..start + 44 {
                        let f = tx
                            .detail(&mut s, Some(a), u64::from(id), op, &mut d, &mut p)
                            .unwrap()
                            .0;
                        wire.extend_from_slice(&f.encode());
                    }
                    let outcome = s.claim_manifest(
                        binding,
                        &attempt,
                        start,
                        &wire,
                        || true,
                        Scratch {
                            pair: &mut pair,
                            descriptor: &mut d,
                            page: &mut p,
                            patches: &mut patches,
                        },
                    );
                    if valid {
                        outcome.unwrap();
                    } else {
                        assert!(matches!(outcome, Err(Error::Conflict)));
                    }
                    assert_eq!(s.generation(), if valid { g } else { g - 1 });
                }
            }
        }
    }

    #[test]
    fn receipts_clear_only_unchanged_snapshot_rows() {
        use crate::{manifest::Transfer, volume::Volume};
        use atomfast_core::{
            exchange::{Attempt, Operation},
            fragment::Object,
        };
        use export::{Access, Delivery};
        let mut chip = Chip::default();
        let mut media = Media::new(&mut chip).unwrap();
        let binding = Binding {
            target: [1; 24],
            database_generation: 5,
            revision: 6,
            medium: [3; 16],
        };
        let area = [7; 24];
        let (mut d, mut p, mut bytes) = ([0; DESCRIPTOR], [0; PAGE], [0; 2944]);
        Volume {
            instance: ID,
            board: [2; 6],
            accounting_area: Some(area),
            binding,
        }
        .prepare(&mut media, &mut d, &mut p)
        .unwrap();
        let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
        d.copy_from_slice(s.active_descriptor(&mut p).unwrap());
        for (i, links) in [(1, None), (2, Some(0))] {
            s.account_attempt(0, links, i, 1, i, i, 1, &mut d, &mut p)
                .unwrap();
            s.publish_status(&d, &mut p).unwrap();
        }
        let mut full = 0;
        for (pass, eligible) in [(0, 3), (1, 1), (2, 3)] {
            let pending = s.loss_debt(&mut d, &mut p).unwrap().pending;
            let a = Access {
                epoch: pass + 1,
                eligible,
                debt: pending,
                dependencies: 0,
                full_due: pass == 2,
                dictionary: 1,
            };
            let mut tx = Delivery::reserve(&mut s, area, a, &mut bytes, &mut d, &mut p).unwrap();
            while !tx.step(&mut s, Some(a), &mut d, &mut p).unwrap() {}
            let mut copy = [0; 2944];
            let mut key = None;
            for i in 0..15 {
                let part = tx
                    .part(&mut s, Some(a), i, Operation::Verify, &mut d, &mut p)
                    .unwrap();
                key = Some(part.key());
                let start = 200 * i as usize;
                copy[start..start + part.payload().len()].copy_from_slice(part.payload());
            }
            assert_eq!(wide(&copy, 40), full);
            let key = key.unwrap();
            if pass == 0 {
                use crate::afm_store::batch::Scratch;
                let mut pair = [[0; PAGE]; 2];
                let mut patches = core::array::from_fn(|_| Patch {
                    slot: 0,
                    expected: Status::EMPTY,
                    next: Status::EMPTY,
                });
                macro_rules! work {
                    () => {
                        Scratch {
                            pair: &mut pair,
                            page: &mut p,
                            descriptor: &mut d,
                            patches: &mut patches,
                        }
                    };
                }
                for kind in [17, 16, 15] {
                    let f = match kind {
                        17 => tx
                            .context_for_detail(
                                &mut s,
                                Some(a),
                                1,
                                Operation::Verify,
                                &mut d,
                                &mut p,
                            )
                            .unwrap(),
                        16 => {
                            tx.detail(&mut s, Some(a), 1, Operation::Verify, &mut d, &mut p)
                                .unwrap()
                                .0
                        }
                        _ => tx
                            .part(&mut s, Some(a), 0, Operation::Verify, &mut d, &mut p)
                            .unwrap(),
                    };
                    let obj =
                        Object::new(f.key(), if kind == 15 { &copy[..] } else { f.payload() })
                            .unwrap();
                    let mut transfer = Transfer::new(binding, obj);
                    let g = s.generation() + 1;
                    let attempt = Attempt {
                        target: binding.target,
                        session: [4; 24],
                        grant: [5; 24],
                        worker: 0,
                        attempt: atomfast_core::loss::attempt_id(area, g).unwrap(),
                        database_generation: 5,
                        binding_revision: 6,
                        batch_generation: g,
                    };
                    let mut wire = [0; 8192];
                    let n = transfer.plan(&attempt, &mut wire).unwrap();
                    let wrong = Attempt {
                        attempt: atomfast_core::loss::attempt_id(ID, g).unwrap(),
                        ..attempt
                    };
                    let mut foreign = wire;
                    foreign[72..96].copy_from_slice(&wrong.attempt);
                    assert!(s
                        .claim_manifest(binding, &wrong, 1, &foreign[..n], || true, work!())
                        .is_err());
                    wire[232] ^= 1;
                    assert!(s
                        .claim_manifest(binding, &attempt, 1, &wire[..n], || true, work!())
                        .is_err());
                    wire[232] ^= 1;
                    assert_eq!(s.generation() + 1, g);
                    s.claim_manifest(binding, &attempt, 1, &wire[..n], || true, work!())
                        .unwrap();
                    let mut other = [0; 2944];
                    assert!(
                        Delivery::reserve(&mut s, area, a, &mut other, &mut d, &mut p).is_err()
                    );
                    s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
                    assert!(s
                        .close_manifest(binding, &attempt, &wire[..n], None, || true, work!())
                        .is_err());
                    assert_eq!(s.recover_local_batches(binding, work!()).unwrap(), 1);
                    let g = s.generation() + 1;
                    let newer = Attempt {
                        batch_generation: g,
                        attempt: atomfast_core::loss::attempt_id(area, g).unwrap(),
                        ..attempt
                    };
                    let mut fresh = Transfer::new(binding, obj);
                    let size = fresh.plan(&newer, &mut wire).unwrap();
                    assert_eq!(size, n);
                    s.claim_manifest(binding, &newer, 1, &wire[..size], || true, work!())
                        .unwrap();
                    let mut reply = attempt.response_header(obj.count()).unwrap().to_vec();
                    for j in 0..obj.count() {
                        let mut r = [0; 64];
                        r[..58].copy_from_slice(
                            &obj.part(j as u32, Operation::Verify).unwrap().identity(),
                        );
                        r[58] = 2;
                        r[60..].copy_from_slice(&(j as u32).to_le_bytes());
                        reply.extend(r);
                    }
                    assert!(fresh
                        .accept(Some(&newer), &newer, &wire[..size], &reply)
                        .is_none());
                    reply[..128].copy_from_slice(&newer.response_header(obj.count()).unwrap());
                    assert_eq!(
                        fresh.accept(Some(&newer), &newer, &wire[..size], &reply),
                        Some(crate::manifest::Status::Witnessed)
                    );
                    assert!(s
                        .close_manifest(
                            binding,
                            &newer,
                            &wire[..size],
                            Some(&reply),
                            || true,
                            work!()
                        )
                        .unwrap());
                    assert_eq!(s.loss_debt(&mut d, &mut p).unwrap().pinned, key.revision);
                }
            }
            if pass == 0 {
                s.account_attempt(0, None, 3, 1, 3, 3, 1, &mut d, &mut p)
                    .unwrap();
                s.publish_status(&d, &mut p).unwrap();
            }
            drop(tx);
            s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
            bytes.fill(0);
            assert!(Delivery::resume(
                &mut s,
                area,
                Access {
                    epoch: a.epoch + 1,
                    ..a
                },
                &mut bytes,
                &mut d,
                &mut p
            )
            .is_err());
            let mut tx = Delivery::resume(&mut s, area, a, &mut bytes, &mut d, &mut p).unwrap();
            while !tx.step(&mut s, Some(a), &mut d, &mut p).unwrap() {}
            for i in 0..15 {
                let part = tx
                    .part(&mut s, Some(a), i, Operation::Verify, &mut d, &mut p)
                    .unwrap();
                let start = 200 * i as usize;
                assert_eq!(part.key(), key);
                assert_eq!(part.payload(), &copy[start..start + part.payload().len()]);
            }
            if pass == 0 {
                assert!(tx
                    .detail(&mut s, Some(a), 3, Operation::Verify, &mut d, &mut p)
                    .is_err());
            }
            let mut buf = [0; 2944];
            {
                let mut scratch = [0; 2944];
                let mut revoked =
                    Delivery::resume(&mut s, area, a, &mut scratch, &mut d, &mut p).unwrap();
                while !revoked.step(&mut s, Some(a), &mut d, &mut p).unwrap() {}
                revoked
                    .next_object(&mut s, Some(a), &mut buf, &mut d, &mut p)
                    .unwrap();
                assert_ne!(buf, [0; 2944]);
                assert!(revoked
                    .next_object(&mut s, None, &mut buf, &mut d, &mut p)
                    .is_err());
                assert_eq!(buf, [0; 2944]);
                assert!(revoked
                    .next_object(&mut s, Some(a), &mut buf, &mut d, &mut p)
                    .is_err());
            }
            let mut seen = 0u16;
            for id in 1..=wide(&copy, 192) {
                let ctx = tx
                    .context_for_detail(&mut s, Some(a), id, Operation::Verify, &mut d, &mut p)
                    .unwrap();
                let bit = 1u16 << (ctx.key().id - 1);
                let row = tx
                    .detail(&mut s, Some(a), id, Operation::Verify, &mut d, &mut p)
                    .unwrap()
                    .0;
                for expected in [Some(ctx).filter(|_| seen & bit == 0), Some(row)]
                    .into_iter()
                    .flatten()
                {
                    let (index, obj) = tx
                        .next_object(&mut s, Some(a), &mut buf, &mut d, &mut p)
                        .unwrap();
                    assert_eq!(index, u32::try_from(id).unwrap());
                    assert_eq!(obj.key(), expected.key());
                    assert_eq!(obj.digest(), expected.digest());
                    let mut t = Transfer::new(binding, obj);
                    let mut attempt = Attempt {
                        target: binding.target,
                        worker: 0,
                        session: [4; 24],
                        grant: [5; 24],
                        attempt: [6; 24],
                        database_generation: 5,
                        binding_revision: 6,
                        batch_generation: s.generation(),
                    };
                    let mut request = [0; 8192];
                    t.plan(&attempt, &mut request).unwrap();
                    assert!(t.lost(&attempt));
                    assert!(tx.advance(&mut s, Some(a), &t, &mut d, &mut p).is_err());
                    attempt.batch_generation += 1;
                    attempt.attempt = [7; 24];
                    let len = t.plan(&attempt, &mut request).unwrap();
                    let mut reply = attempt.response_header(1).unwrap().to_vec();
                    let mut r = [0; 64];
                    r[..58].copy_from_slice(&expected.identity());
                    r[58] = 1;
                    reply.extend(r);
                    t.accept(Some(&attempt), &attempt, &request[..len], &reply)
                        .unwrap();
                    tx.advance(&mut s, Some(a), &t, &mut d, &mut p).unwrap();
                    assert!(tx.advance(&mut s, Some(a), &t, &mut d, &mut p).is_err());
                }
                seen |= bit;
            }
            let (idx, last) = tx
                .next_object(&mut s, Some(a), &mut buf, &mut d, &mut p)
                .unwrap();
            assert_eq!((idx, last.key()), (1, key));
            assert_eq!(buf, copy);
            for (code, substituted) in [(1, false), (2, true), (2, false)] {
                let mut body = copy;
                if substituted {
                    body[160] ^= 1;
                }
                let mut t = Transfer::new(binding, Object::new(key, &body).unwrap());
                let attempt = Attempt {
                    target: binding.target,
                    worker: 0,
                    session: [4; 24],
                    grant: [5; 24],
                    attempt: [code; 24],
                    database_generation: 5,
                    binding_revision: 6,
                    batch_generation: s.generation(),
                };
                let mut request = [0; 8192];
                let len = t.plan(&attempt, &mut request).unwrap();
                let mut reply = attempt.response_header(15).unwrap().to_vec();
                for (i, b) in request[128..len].chunks_exact(304).enumerate() {
                    let mut row = [0; 64];
                    row[..58].copy_from_slice(
                        &atomfast_core::fragment::Fragment::decode(b)
                            .unwrap()
                            .identity(),
                    );
                    row[58] = code;
                    row[60..].copy_from_slice(&(i as u32).to_le_bytes());
                    reply.extend(row);
                }
                t.accept(Some(&attempt), &attempt, &request[..len], &reply)
                    .unwrap();
                let before = s.generation();
                let result = tx.settle(&mut s, Some(a), &t, &mut d, &mut p);
                if code == 1 || substituted {
                    assert!(result.is_err());
                    assert_eq!(s.generation(), before);
                    continue;
                }
                result.unwrap();
                assert!(tx.settle(&mut s, Some(a), &t, &mut d, &mut p).is_err());
            }
            s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
            let state = s.loss_debt(&mut d, &mut p).unwrap();
            if eligible == 3 {
                full = key.revision;
            }
            assert_eq!(
                (state.pending, state.changed, state.pinned, state.full),
                (u64::from(pass == 0), 0, 0, full)
            );
        }
        put(&mut d, 32, 6);
        s.publish_status(&d, &mut p).unwrap();
        let state = s.loss_debt(&mut d, &mut p).unwrap();
        assert_eq!(
            (state.pending, state.changed, state.pinned, state.full),
            (3, 0, 0, 0)
        );
    }
    #[test]
    #[cfg(feature = "f1-local")]
    fn f1_first_loss_is_own_after_remount() {
        let mut chip = seed();
        write(&mut chip, 2).unwrap();
        let mut media = Media::new(&mut chip).unwrap();
        let (mut d, mut p) = ([0; DESCRIPTOR], [0; PAGE]);
        let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
        assert_eq!(s.losses(&mut d, &mut p).unwrap().last_id, 4);
        assert_eq!(s.loss(0, &mut d, &mut p).unwrap().id(), 4);
    }

    #[test]
    fn context_survives_rebind_and_remount() {
        let mut chip = seed();
        write(&mut chip, 2).unwrap();
        {
            let mut media = Media::new(&mut chip).unwrap();
            let mut p = [0; PAGE];
            let mut d = [0; DESCRIPTOR];
            let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
            d.copy_from_slice(s.active_descriptor(&mut p).unwrap());
            // Synthetic assigned root. Preserve the first unassigned loss.
            d[8..32].fill(3);
            put(&mut d, 32, 11);
            put(&mut d, 40, 12);
            d[48..64].fill(7);
            s.publish_status(&d, &mut p).unwrap();
            for i in 3..=4 {
                s.account(false, i, 1, 10 * i, i, 1, &mut d, &mut p)
                    .unwrap();
                s.publish_status(&d, &mut p).unwrap();
            }
        }
        {
            let mut media = Media::new(&mut chip).unwrap();
            let mut p = [0; PAGE];
            let mut d = [0; DESCRIPTOR];
            let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
            assert_eq!(s.losses(&mut d, &mut p).unwrap().lost, 3);
            for (i, ctx) in [0, 1, 1].into_iter().enumerate() {
                let v = s.loss(i, &mut d, &mut p).unwrap();
                assert_eq!(v.id(), test_id(i as u64 + 1, 4));
                assert_eq!(v.context(), ctx);
            }
        }
        let page = chip
            .pages
            .values()
            .find(|p| &p[..4] == b"M1LC" && wide(*p, 72) == test_id(3, 4))
            .unwrap();
        assert_eq!(wide(page, 64), 3);
        assert_eq!(wide(page, 88), 2);
        assert_eq!(page[96..168], [0; 72]);
        assert_eq!(page[168..192], [3; 24]);
        assert_eq!(wide(page, 192), 12);
        assert_eq!(page[200..216], [7; 16]);
        assert_eq!(
            (wide(page, 216), wide(page, 224), wide(page, 232)),
            (11, 12, 1)
        );
        for p in chip.pages.values_mut().filter(|p| &p[..4] == b"M1LC") {
            p[168] ^= 1;
        }
        let mut media = Media::new(&mut chip).unwrap();
        let mut p = [0; PAGE];
        let mut d = [0; DESCRIPTOR];
        let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
        assert!(s.losses(&mut d, &mut p).is_err());
        assert!(s.loss_block(0, &mut d, &mut p).is_err());
    }

    #[test]
    fn full_context_table_keeps_current_recipient_and_refuses_new_one() {
        let mut chip = seed();
        let mut media = Media::new(&mut chip).unwrap();
        let mut p = [0; PAGE];
        let mut d = [0; DESCRIPTOR];
        let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
        d.copy_from_slice(s.active_descriptor(&mut p).unwrap());
        let binding = |i: u8| Binding {
            target: [i; 24],
            database_generation: 1,
            revision: i.into(),
            ..B
        };
        for i in 1..=16u8 {
            let b = binding(i);
            s.allow_loss_binding(b, &d, &mut p).unwrap();
            d[8..32].copy_from_slice(&b.target);
            put(&mut d, 32, 1);
            put(&mut d, 40, i.into());
            s.publish_status(&d, &mut p).unwrap();
            s.account(false, i.into(), 1, 1, i.into(), 1, &mut d, &mut p)
                .unwrap();
            s.publish_status(&d, &mut p).unwrap();
        }
        let g = s.generation();
        assert_eq!(
            s.begin_rebind(g, binding(16), binding(17), &mut d, &mut p),
            Err(Error::Exhausted)
        );
        assert_eq!(s.generation(), g);
        s.account(false, 17, 1, 1, 17, 1, &mut d, &mut p).unwrap();
        s.publish_status(&d, &mut p).unwrap();
        assert_eq!(s.losses(&mut d, &mut p).unwrap().lost, 17);
        for i in 0..17 {
            assert_eq!(
                s.loss(i, &mut d, &mut p).unwrap().context(),
                i.min(15) as u8
            );
        }
    }

    #[test]
    fn replacement_and_loss_share_one_root_even_when_power_fails() {
        let mut base = seed();
        replace(&mut base, 2, Reason::Reclaim).unwrap();
        // Status, dictionary, interval, emergency, data and root each
        // erase/program once, then restore the data page and the root.
        let mut whole = base.clone();
        write(&mut whole, 3).unwrap();
        assert_eq!(whole.n - base.n, 16);
        for (cut, limit) in (1..=16).flat_map(|cut| [88, PAGE].map(|n| (cut, n))) {
            let mut chip = base.clone();
            chip.cut = chip.n + cut;
            chip.limit = limit;
            assert!(write(&mut chip, 3).is_err());
            let mut media = Media::new(&mut chip).unwrap();
            let mut p = [0; PAGE];
            let mut d = [0; DESCRIPTOR];
            let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
            let t = s.losses(&mut d, &mut p).unwrap();
            let committed = cut > 12 || (cut == 12 && limit == PAGE);
            assert_eq!(t.lost, if committed { 2 } else { 1 }, "cut {cut}");
            assert_eq!(
                t.last_id,
                if committed {
                    test_id(2, 4)
                } else {
                    test_id(1, 3)
                }
            );
            assert_eq!(s.loss(0, &mut d, &mut p).unwrap().id(), test_id(1, 3));
            assert_eq!(t.without_detail, 0);
            assert_eq!(s.loss(0, &mut d, &mut p).unwrap().first, 1);
            if committed {
                assert_eq!(s.loss(1, &mut d, &mut p).unwrap().first, 2)
            }
            s.read_page(0, &mut p).unwrap();
            assert_eq!(p[64..256], raw(t.lost + 1));
            if !s.uncertain() {
                s.restore(&mut p).unwrap();
                if !committed {
                    write(&mut chip, 3).unwrap()
                }
                let mut media = Media::new(&mut chip).unwrap();
                let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
                assert_eq!(s.losses(&mut d, &mut p).unwrap().lost, 2);
            }
        }
    }

    #[test]
    fn closed_batch_eviction_records_unconfirmed_loss() {
        let bound = Binding {
            target: [3; 24],
            database_generation: 2,
            revision: 2,
            ..B
        };
        for state in [State::Stored, State::Unknown] {
            let binding = bound;
            let mut chip = seed();
            let mut media = Media::new(&mut chip).unwrap();
            let mut p = [0; PAGE];
            let mut d = [0; DESCRIPTOR];
            let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
            let prior = Status { state, ..READY };
            s.prepare_status(
                s.generation(),
                B,
                &[Patch {
                    slot: 0,
                    expected: READY,
                    next: prior,
                }],
                &mut d,
                &mut p,
            )
            .unwrap();
            d[8..32].copy_from_slice(&binding.target);
            d[32..40].copy_from_slice(&binding.database_generation.to_le_bytes());
            d[40..48].copy_from_slice(&binding.revision.to_le_bytes());
            s.publish_status(&d, &mut p).unwrap();
            let g = s.generation();
            s.prepare_status(
                g,
                binding,
                &[Patch {
                    slot: 0,
                    expected: prior,
                    next: READY,
                }],
                &mut d,
                &mut p,
            )
            .unwrap();
            s.stage_loss(&raw(1), prior, &mut d, &mut p, Reason::Own)
                .unwrap();
            let body = raw(2);
            let edit = Edit {
                slot: &body,
                page: 0,
                index: 0,
                change: EditKind::Replace,
            };
            s.commit(g, &[edit], &d, |_| true, &mut p).unwrap();
            s.restore(&mut p).unwrap();
            let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
            assert_eq!(s.losses(&mut d, &mut p).unwrap().lost, 1);
            let v = s.loss(0, &mut d, &mut p).unwrap();
            assert_eq!((v.first, v.version, v.attempt), (1, 1, 0));
            assert_eq!(
                v.flags & (OUTCOME_UNKNOWN | RESTORE_UNCERTAIN),
                RESTORE_UNCERTAIN
            );
            assert_eq!(s.status(binding, 0, false, &mut d, &mut p).unwrap(), READY);
        }
    }

    #[test]
    fn replacement_rechecks_published_receipt_and_loss_map() {
        let bound = Binding {
            target: [3; 24],
            database_generation: 2,
            revision: 2,
            ..B
        };
        // Synthetic M1ST roots. Even a caller that bypasses reservation
        // cannot assert a witness for an unbound, inherited or stored row.
        for (state, binding, inherited, fake_loss) in [
            (State::Witnessed, B, false, false),
            (State::Stored, B, false, true),
            (State::Unknown, B, false, true),
            (State::Witnessed, bound, true, false),
            (State::Stored, bound, false, false),
            (State::Unknown, bound, false, false),
            (State::Witnessed, bound, false, true),
        ] {
            let mut chip = seed();
            let mut media = Media::new(&mut chip).unwrap();
            let mut p = [0; PAGE];
            let mut d = [0; DESCRIPTOR];
            let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
            let prior = Status { state, ..READY };
            s.prepare_status(
                s.generation(),
                B,
                &[Patch {
                    slot: 0,
                    expected: READY,
                    next: prior,
                }],
                &mut d,
                &mut p,
            )
            .unwrap();
            d[8..32].copy_from_slice(&binding.target);
            d[32..40].copy_from_slice(&binding.database_generation.to_le_bytes());
            d[40..48].copy_from_slice(&binding.revision.to_le_bytes());
            if inherited {
                d[4] = 3;
                d[80] |= 0x80;
            }
            s.publish_status(&d, &mut p).unwrap();
            let g = s.generation();
            let expected = if inherited {
                Status {
                    state: State::Unknown,
                    ..prior
                }
            } else {
                prior
            };
            assert_eq!(
                s.status(binding, 0, false, &mut d, &mut p).unwrap(),
                expected
            );
            s.prepare_status(
                g,
                binding,
                &[Patch {
                    slot: 0,
                    expected,
                    next: READY,
                }],
                &mut d,
                &mut p,
            )
            .unwrap();
            if fake_loss {
                s.stage_loss(&raw(1), READY, &mut d, &mut p, Reason::Own)
                    .unwrap();
            }
            let body = raw(2);
            let edit = Edit {
                slot: &body,
                page: 0,
                index: 0,
                change: EditKind::Replace,
            };
            assert!(s.commit(g, &[edit], &d, |_| true, &mut p).is_err());
            assert_eq!(s.generation(), g);
            assert_eq!(s.losses(&mut d, &mut p).unwrap(), Totals::default());
            s.read_page(0, &mut p).unwrap();
            assert_eq!(p[64..256], raw(1));
        }
    }

    #[test]
    fn cannot_skip_loss_or_substitute_another_key() {
        for wrong in [false, true] {
            let mut c = seed();
            let mut media = Media::new(&mut c).unwrap();
            let mut p = [0; PAGE];
            let mut d = [0; DESCRIPTOR];
            let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
            let g = s.generation();
            s.prepare_status(
                g,
                B,
                &[Patch {
                    slot: 0,
                    expected: READY,
                    next: READY,
                }],
                &mut d,
                &mut p,
            )
            .unwrap();
            if wrong {
                s.stage_loss(&raw(9), READY, &mut d, &mut p, Reason::Own)
                    .unwrap()
            }
            let body = raw(2);
            let edit = Edit {
                slot: &body,
                page: 0,
                index: 0,
                change: EditKind::Replace,
            };
            assert!(s.commit(g, &[edit], &d, |_| true, &mut p).is_err());
            assert_eq!(s.generation(), g);
            assert_eq!(s.losses(&mut d, &mut p).unwrap(), Totals::default());
            s.read_page(0, &mut p).unwrap();
            assert_eq!(p[64..256], raw(1));
        }
    }

    // Synthetic independent causes. Publish each through the real map and
    // emergency pair, including rollover at 63 rows and a full address map.
    #[test]
    fn full_mixed_map_replaces_event_details_only_once() {
        let mut chip = seed();
        let mut media = Media::new(&mut chip).unwrap();
        let mut p = [0; PAGE];
        let mut d = [0; DESCRIPTOR];
        let mut store = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
        d.copy_from_slice(store.active_descriptor(&mut p).unwrap());
        for i in 1..=CAPACITY as u64 {
            store
                .account_attempt(
                    0,
                    (i > 2562).then_some(0),
                    i,
                    1,
                    i * 10,
                    i + 1,
                    1,
                    &mut d,
                    &mut p,
                )
                .unwrap();
            store.publish_status(&d, &mut p).unwrap();
        }
        let full = store.losses(&mut d, &mut p).unwrap();
        assert_eq!(
            (full.lost, full.events, full.events_without_detail),
            (2562, 13755, 0)
        );
        assert!(store.loss(2562, &mut d, &mut p).unwrap().event());
        assert_eq!(store.event_loss_dependencies(&mut d, &mut p).unwrap(), 0);
        let state = Debt {
            pending: 0,
            pinned: store.generation() + 1,
            ..Debt::default()
        };
        store.update_debt(&mut d, &mut p, full, state).unwrap();
        // A further event has no place. Do not consume another ID.
        store
            .account_attempt(0, Some(1), 20000, 1, 200000, 20000, 1, &mut d, &mut p)
            .unwrap();
        store.publish_status(&d, &mut p).unwrap();
        let t = store.losses(&mut d, &mut p).unwrap();
        assert_eq!(
            (t.events, t.events_without_detail, t.last_id),
            (13756, 1, test_id(16317, 5))
        );
        assert_eq!(store.loss_debt(&mut d, &mut p).unwrap().changed, 2);
        store
            .update_debt(
                &mut d,
                &mut p,
                t,
                Debt {
                    pending: 0,
                    pinned: store.generation() + 1,
                    ..Debt::default()
                },
            )
            .unwrap();
        write(&mut chip, 2).unwrap();
        let mut media = Media::new(&mut chip).unwrap();
        let mut store = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
        let t = store.losses(&mut d, &mut p).unwrap();
        assert_eq!(
            (t.lost, t.events, t.events_without_detail, t.last_id),
            (2563, 13756, 2, test_id(16318, 4))
        );
        assert_eq!(store.loss_totals(&mut d, &mut p).unwrap(), t);
        assert_eq!(store.event_loss_dependencies(&mut d, &mut p).unwrap(), 1);
        let debt = store.loss_debt(&mut d, &mut p).unwrap();
        assert_eq!((debt.changed, debt.pending), (3, 3));
        let replaced = store.loss(2562, &mut d, &mut p).unwrap();
        assert!(!replaced.event());
        assert_eq!((replaced.first, replaced.basis), (1, test_id(16318, 4)));
        assert!(store.loss(2563, &mut d, &mut p).unwrap().event());
        // Cross a physical page boundary while retaining creation order.
        for i in 0..22 {
            store
                .account(false, 21000 + i, 2, i, 22000 + i, 1, &mut d, &mut p)
                .unwrap();
            store.publish_status(&d, &mut p).unwrap();
        }
        let t = store.losses(&mut d, &mut p).unwrap();
        assert_eq!((t.lost, t.events_without_detail), (2585, 24));
        assert_eq!(oldest(&d[BASE..MAP]), Some(2585));
    }
    #[test]
    fn environment_indices_never_alias_raw_or_events() {
        let mut chip = Chip::default();
        let mut media = Media::new(&mut chip).unwrap();
        let mut p = [0; PAGE];
        let mut d = [0; DESCRIPTOR];
        let area = [7; 24];
        crate::volume::Volume {
            instance: ID,
            board: [2; 6],
            accounting_area: Some(area),
            binding: Binding {
                medium: [3; 16],
                ..B
            },
        }
        .prepare(&mut media, &mut d, &mut p)
        .unwrap();
        let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
        let g = s.generation();
        registration::Boot::begin(&mut s, g, &mut d, &mut p).unwrap();
        s.account(false, 1, 1, 1, 1, 1, &mut d, &mut p).unwrap();
        s.publish_status(&d, &mut p).unwrap();
        let original = s.loss(0, &mut d, &mut p).unwrap();
        for (i, source) in [64, 65, u32::MAX, 64].into_iter().enumerate() {
            let order = i as u64 + 2;
            let head = registration::read(&d, ID).unwrap();
            registration::advance(&mut d, head, source).unwrap();
            s.account_stream(
                source, 4, None, false, 0, None, order, 1, order, order, 1, &mut d, &mut p,
            )
            .unwrap();
            s.publish_status(&d, &mut p).unwrap();
            let v = s.loss(i + 1, &mut d, &mut p).unwrap();
            assert_eq!(v.stream, [3, 4, 5, 3][i]);
            assert_eq!(
                s.environment_loss(v.stream, &mut d, &mut p).unwrap(),
                (source, if i == 3 { 2 } else { 1 })
            );
        }
        assert_eq!(s.loss(0, &mut d, &mut p).unwrap(), original);
        assert_eq!(s.loss_debt(&mut d, &mut p).unwrap().pending, 29);
        assert_eq!(s.losses(&mut d, &mut p).unwrap().environment, 4);
        let mut buf = [0; 2944];
        let mut tx = export::Export::start(&mut s, area, 0, &mut buf, &mut d, &mut p).unwrap();
        assert!(tx.step(&mut s, &mut d, &mut p).unwrap());
        let out = tx.summary(&mut s, &mut d, &mut p).unwrap();
        assert_eq!(
            (out[128], wide(out, 80), wide(out, 56), wide(out, 192)),
            (128, 1, 1, 1)
        );
        assert_eq!(
            tx.detail(&mut s, 1, &mut d, &mut p).unwrap().0,
            original.encode().unwrap()
        );
        assert!(tx.detail(&mut s, 2, &mut d, &mut p).is_err());
    }
    #[test]
    fn rollover_and_damage() {
        let mut chip = seed();
        for seq in 2..=65 {
            write(&mut chip, seq).unwrap()
        }
        let mut media = Media::new(&mut chip).unwrap();
        let mut p = [0; PAGE];
        let mut d = [0; DESCRIPTOR];
        let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
        assert_eq!(
            s.losses(&mut d, &mut p).unwrap(),
            Totals {
                lost: 64,
                environment: 0,
                events: 0,
                events_without_detail: 0,
                last_id: test_id(64, 4),
                without_detail: 0,
                first_order: 1,
                last_order: 64
            }
        );
        assert_eq!(s.loss(63, &mut d, &mut p).unwrap().first, 64);
        {
            use crate::cold::readings::Evictions;
            let mut cut = Evictions::default();
            let mut slots = [[0u8; 192]; 64];
            slots[63] = raw(65);
            assert!(!cut.step(&mut s, 2, 65, &mut slots, &mut d, &mut p).unwrap());
            assert!(cut.step(&mut s, 2, 65, &mut slots, &mut d, &mut p).unwrap());
            let mut dst = [0; 16384];
            let mut w = crate::http::Writer {
                dst: &mut dst,
                used: 0,
            };
            cut.write(&mut w, &slots).unwrap();
            let v: serde_json::Value = serde_json::from_slice(&w.dst[..w.used]).unwrap();
            assert_eq!(v.as_array().unwrap().len(), 63);
            assert_eq!(v[0]["seq"], "2");
            assert_eq!(v[62]["seq"], "64");
            assert_eq!(v[62]["mono_us"], "640");
            assert_eq!(
                v[62]["id"],
                if cfg!(feature = "f1-local") {
                    "508"
                } else {
                    "64"
                }
            );
            assert!(v[62].get("source").is_none());
            assert_eq!(slots[63], raw(65));
            slots[0] = raw(2);
            assert!(Evictions::default()
                .step(&mut s, 2, 65, &mut slots, &mut d, &mut p)
                .is_err());
        }
        for (i, len, seq) in [(0, 63, 1), (1, 1, 64)] {
            let (t, rows) = s.loss_block(i, &mut d, &mut p).unwrap().unwrap();
            assert_eq!(t.lost, 64);
            assert_eq!(rows.len(), len);
            let mut dst = [0; 16384];
            let response = crate::http::render_loss_block(&mut dst, ID, 2, i, t, rows);
            assert_eq!(response.status, 200);
            let json: serde_json::Value = serde_json::from_slice(response.json).unwrap();
            assert_eq!(json["page"], i);
            assert_eq!(json["count"], 64);
            assert_eq!(
                json["last"],
                if cfg!(feature = "f1-local") {
                    "508"
                } else {
                    "64"
                }
            );
            assert_eq!(json["rows"].as_array().unwrap().len(), len);
            let first = &json["rows"][0];
            assert_eq!(first["stream"], 1);
            assert_eq!(first["seq"].as_str().unwrap().parse::<u64>().unwrap(), seq);
            assert_eq!(
                first["mono_us"].as_str().unwrap().parse::<u64>().unwrap(),
                seq * 10
            );
            let (t, rows) = s.loss_block(i, &mut d, &mut p).unwrap().unwrap();
            assert_eq!(
                crate::http::render_loss_block(&mut dst[..250], ID, 2, i, t, rows).status,
                503
            );
        }
        assert!(s.loss_block(2, &mut d, &mut p).unwrap().is_none());
        let mut broken = chip.clone();
        for page in broken
            .pages
            .values_mut()
            .filter(|page| &page[..4] == b"M1LQ")
        {
            page[64] ^= 1;
        }
        let mut damaged = Media::new(&mut broken).unwrap();
        let mut mounted = Store::mount(&mut damaged, FMT, ID, &mut p, |_| true).unwrap();
        assert!(mounted.loss_totals(&mut d, &mut p).is_err());
        let first = chip
            .pages
            .values_mut()
            .find(|p| &p[..4] == b"M1LI" && p[5] == 63)
            .unwrap();
        first[80] ^= 1;
        let mut media = Media::new(&mut chip).unwrap();
        let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
        assert!(s.loss_block(0, &mut d, &mut p).is_err());
        assert!(s.losses(&mut d, &mut p).is_err());
    }
}
