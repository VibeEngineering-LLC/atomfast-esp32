//! Full S1 AFQ1 export, af08-exchange §§156–162,225,257,263.
//! The owner must bind the stable area and dependency mask to the source
//! catalogue and authorize both streams. Local context numbers are used
//! only with an identical, independently checked receiver dictionary.
use super::debt;
use super::{put, wide, Descriptor, Error, Flash, Page, Store, Totals, BASE, ROWS};
use atomfast_core::loss::OUTCOME_UNKNOWN;
use atomfast_core::{
    exchange::Operation,
    fragment::{Fragment, Key, Object},
};
use sha2::{Digest, Sha256};

pub struct Export<'a> {
    bytes: &'a mut [u8; 2944],
    totals: Totals,
    instance: [u8; 24],
    selected: u64,
    generation: u64,
    root: [u8; 32],
    page: usize,
    frozen: Option<usize>,
    digest: Sha256,
    events: u64,
    boot: Option<u64>,
    min: u64,
    max: u64,
}
impl<'a> Export<'a> {
    pub fn start<F: Flash>(
        s: &mut Store<'_, F>,
        area: [u8; 24],
        dependencies: u64,
        bytes: &'a mut [u8; 2944],
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<Self, Error<F::Error>> {
        let state = s.loss_debt(d, p)?;
        let selected = if state.pending > 3 {
            Access {
                epoch: 1,
                eligible: 3,
                debt: state.pending & 3,
                dependencies,
                full_due: false,
                dictionary: 1,
            }
            .selection(true)
            .ok_or(Error::Dependencies)?
        } else {
            3
        };
        Self::begin(s, area, dependencies, selected, bytes, d, p)
    }
    fn begin<F: Flash>(
        s: &mut Store<'_, F>,
        area: [u8; 24],
        dependencies: u64,
        selected: u64,
        bytes: &'a mut [u8; 2944],
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<Self, Error<F::Error>> {
        let volume = crate::volume::Volume::load(s.media, p)?;
        if volume.instance != s.instance() || volume.accounting_area != Some(area) {
            return Err(Error::Conflict);
        }
        let t = s.loss_totals(d, p)?;
        let full = super::Debt::read(t, d, p).ok_or(Error::Dependencies)?.full;
        s.contexts(t, p)?;
        if t.count() == 0
            || area == [0; 24]
            || area == d[8..32]
            || dependencies != super::context::dependencies(t, p)
            || (selected & 2 != 0 && dependencies == u64::MAX)
        {
            return Err(Error::Dependencies);
        }
        let generation = wide(d, BASE + 8);
        bytes.fill(0);
        bytes[..8].copy_from_slice(b"AFQ1\x01\0\0\0");
        bytes[8..32].copy_from_slice(&area);
        bytes[136..160].copy_from_slice(&s.instance());
        let mut catalog = Sha256::new();
        for (index, stream) in [(1u64, 1u32), (2, super::super::events::STREAM)] {
            catalog.update(index.to_le_bytes());
            catalog.update(s.instance());
            catalog.update(stream.to_le_bytes());
        }
        bytes[160..192].copy_from_slice(&catalog.finalize());
        let missing =
            u64::from(t.without_detail != 0) | (u64::from(t.events_without_detail != 0) << 1);
        bytes[128] = 1
            | (u8::from(t.events_without_detail != 0) << 3)
            | (u8::from(t.without_detail != 0) << 4);
        bytes[132] = 2;
        // All events in this local ring are unconfirmed. Missing detail
        // has no proven boot bounds in M1LQ, so leave its validity bit clear.
        for (k, v) in [
            (32, generation),
            (40, full),
            (48, t.events),
            (56, t.lost),
            (64, t.events_without_detail),
            (72, t.without_detail),
            (80, t.first_order),
            (88, t.last_order),
            (192, t.count() as u64),
            (232, t.events),
            (240, missing),
            (384, t.lost),
            (408, t.events),
            (1928, t.events),
            (2440, dependencies),
        ] {
            put(bytes, k, v);
        }
        if t.environment != 0 {
            // Neither S1 delivery lane has environmental descriptions. AFQ1
            // §245 requires only the eligible closure, no global bounds.
            let raw = t.lost - t.environment;
            put(bytes, 56, raw);
            put(bytes, 384, raw);
            put(bytes, 192, t.count() as u64 - t.environment);
            bytes[80..160].fill(0);
            put(bytes, 80, selected);
            bytes[128] =
                128 | (u8::from(missing & 1 != 0) << 4) | (u8::from(missing & 2 != 0) << 3);
            bytes[132] = 2;
        }
        let mut x = Self {
            bytes,
            totals: t,
            instance: s.instance(),
            selected,
            generation,
            root: Sha256::digest(&d[BASE..super::END]).into(),
            page: 0,
            frozen: None,
            digest: Sha256::new(),
            events: 0,
            boot: None,
            min: u64::MAX,
            max: 0,
        };
        x.restrict();
        Ok(x)
    }
    fn restrict(&mut self) {
        let selected = self.selected;
        if selected != 3 {
            let b = &mut self.bytes;
            b[80..160].fill(0);
            put(*b, 80, selected);
            b[132] = 1;
            let mut hash = Sha256::new();
            hash.update(selected.to_le_bytes());
            hash.update(self.instance);
            let stream = if selected == 1 {
                1u32
            } else {
                super::super::events::STREAM
            };
            hash.update(stream.to_le_bytes());
            b[160..192].copy_from_slice(&hash.finalize());
            let missing = wide(*b, 240) & selected;
            let t = self.totals;
            let exact = if selected == 1 {
                for at in [48, 64, 232, 408, 1928, 2440] {
                    put(*b, at, 0);
                }
                t.lost - t.environment - t.without_detail
            } else {
                for at in [56, 72, 384] {
                    put(*b, at, 0);
                }
                t.events - t.events_without_detail
            };
            put(*b, 192, exact);
            put(*b, 240, missing);
            b[128] = 128
                | if missing == 1 {
                    16
                } else if missing == 2 {
                    8
                } else {
                    0
                };
        }
    }
    pub fn revision(&self) -> u64 {
        self.generation
    }
    fn complete(&self) -> bool {
        if let Some(n) = self.frozen {
            return self.page == n.div_ceil(ROWS);
        }
        self.page == self.totals.count().div_ceil(ROWS)
            && self.events == self.totals.events - self.totals.events_without_detail
    }
    fn current<F: Flash>(
        &self,
        s: &mut Store<'_, F>,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        let volume = crate::volume::Volume::load(s.media, p)?;
        if self.frozen.is_some() {
            let t = s.loss_totals(d, p)?;
            if volume.instance != self.instance
                || s.instance() != self.instance
                || volume.accounting_area.as_ref().map(|a| a.as_slice()) != Some(&self.bytes[8..32])
                || !debt::frozen(p)
                || super::Debt::read(t, d, p)
                    .ok_or(Error::Dependencies)?
                    .pinned
                    != self.generation
                || p[184..216] != Sha256::digest(&self.bytes[..])[..]
            {
                return Err(Error::Conflict);
            }
            s.contexts(t, p)?;
            return Ok(());
        }
        if volume.instance != s.instance()
            || volume.accounting_area.as_ref().map(|a| a.as_slice()) != Some(&self.bytes[8..32])
            || s.loss_totals(d, p)? != self.totals
            || d[8..32] == self.bytes[8..32]
            || wide(d, BASE + 8) != self.generation
            || s.instance() != self.instance
            || Sha256::digest(&d[BASE..super::END])[..] != self.root
        {
            return Err(Error::Conflict);
        }
        s.contexts(self.totals, p)?;
        if self.selected & 2 != 0
            && wide(self.bytes, 2440) != super::context::dependencies(self.totals, p)
        {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    /// Hash at most one immutable page. Unrelated root updates may continue.
    pub fn step<F: Flash>(
        &mut self,
        s: &mut Store<'_, F>,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<bool, Error<F::Error>> {
        self.current(s, d, p)?;
        if self.complete() {
            return Ok(true);
        }
        let (_, entries) = s.loss_block(self.page, d, p)?.ok_or(Error::Dependencies)?;
        if let Some(n) = self.frozen {
            for v in entries.take(n - self.page * ROWS) {
                if self.selected & (1 << (v.stream - 1)) != 0 {
                    self.digest.update(v.encode().ok_or(Error::Dependencies)?);
                }
            }
            if self.page + 1 == n.div_ceil(ROWS)
                && self.digest.clone().finalize()[..] != self.bytes[200..232]
            {
                return Err(Error::Conflict);
            }
            self.page += 1;
            return Ok(self.complete());
        }
        for v in entries {
            self.events += u64::from(v.event());
            if self.selected & (1 << (v.stream - 1)) == 0 {
                continue;
            }
            self.digest.update(v.encode().ok_or(Error::Dependencies)?);
            if self.bytes[128] & 128 == 0 && v.flags & OUTCOME_UNKNOWN != 0 {
                self.bytes[128] |= 64;
            }
            self.boot = Some(match self.boot {
                None => v.boot,
                Some(g) if g == v.boot => g,
                _ => 0,
            });
            self.min = self.min.min(v.start_us);
            self.max = self.max.max(v.end_us);
        }
        self.page += 1;
        if self.page == self.totals.count().div_ceil(ROWS) {
            if self.events != self.totals.events - self.totals.events_without_detail {
                return Err(Error::Dependencies);
            }
            self.bytes[200..232].copy_from_slice(&self.digest.clone().finalize());
            if let Some(boot) = self
                .boot
                .filter(|&v| v != 0 && self.bytes[128] & 128 == 0 && self.bytes[240] == 0)
            {
                self.bytes[128] |= 6;
                for (at, value) in [(96, boot), (104, self.min), (112, boot), (120, self.max)] {
                    put(self.bytes, at, value);
                }
            }
        }
        Ok(self.complete())
    }

    pub fn summary<F: Flash>(
        &self,
        s: &mut Store<'_, F>,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<&[u8; 2944], Error<F::Error>> {
        self.current(s, d, p)?;
        if !self.complete() {
            return Err(Error::Conflict);
        }
        Ok(self.bytes)
    }

    /// Logical IDs start at one. Return the matching protected context too.
    pub fn detail<F: Flash>(
        &self,
        s: &mut Store<'_, F>,
        id: u64,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<([u8; 64], [u8; 72]), Error<F::Error>> {
        self.summary(s, d, p)?;
        self.lookup(s, id, d, p)
    }
    fn lookup<F: Flash>(
        &self,
        s: &mut Store<'_, F>,
        id: u64,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<([u8; 64], [u8; 72]), Error<F::Error>> {
        if id == 0 || id > wide(self.bytes, 192) {
            return Err(Error::InvalidEdit);
        }
        let mut index = id as usize - 1;
        // The emergency page contains the event count of every logical
        // page. Skip excluded rows without rescanning the entire interval log.
        let v = if self.totals.environment != 0 {
            // The event-only count table cannot skip mixed pages.
            let mut offset = 0;
            let length = self.frozen.unwrap_or_else(|| self.totals.count());
            loop {
                if offset >= length {
                    return Err(Error::Dependencies);
                }
                let (_, rows) = s
                    .loss_block(offset / ROWS, d, p)?
                    .ok_or(Error::Dependencies)?;
                let mut chosen = rows
                    .take(length - offset)
                    .filter(|v| self.selected & (1u64 << (v.stream - 1)) != 0);
                let mut found = None;
                for v in &mut chosen {
                    if index == 0 {
                        found = Some(v);
                        break;
                    }
                    index -= 1;
                }
                if let Some(v) = found {
                    break v;
                }
                offset += ROWS;
            }
        } else if self.selected == 3 {
            s.loss(index, d, p)?
        } else {
            // current() leaves the validated dictionary in the shared page.
            // Reload the matching summary before using its per-page counts.
            let live = s.summary(d, p, s.generation())?;
            if self.frozen.is_none() && live != self.totals {
                return Err(Error::Conflict);
            }
            let mut page = 0;
            let n = live.count();
            while page < n.div_ceil(ROWS) {
                let events = usize::from(super::debt::counts(p)[page]);
                let matches = if self.selected == 2 {
                    events
                } else {
                    (n - page * ROWS)
                        .min(ROWS)
                        .checked_sub(events)
                        .ok_or(Error::Dependencies)?
                };
                if index < matches {
                    break;
                }
                index -= matches;
                page += 1;
            }
            let (_, rows) = s.loss_block(page, d, p)?.ok_or(Error::Dependencies)?;
            rows.filter(|v| v.event() == (self.selected == 2))
                .nth(index)
                .ok_or(Error::Dependencies)?
        };
        self.current(s, d, p)?;
        let at = 96 + usize::from(v.context()) * 72;
        Ok((
            v.encode().ok_or(Error::Dependencies)?,
            p[at..at + 72].try_into().unwrap(),
        ))
    }
}

/// Live authorization supplied by the owner. Epoch changes on revocation,
/// even if the same selection becomes available again.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Access {
    pub epoch: u64,
    pub eligible: u64,
    pub debt: u64,
    pub dependencies: u64,
    pub full_due: bool,
    pub dictionary: u64,
}
impl Access {
    fn selection(self, mixed: bool) -> Option<u64> {
        if self.epoch == 0 || self.dictionary == 0 {
            return None;
        }
        let mut deps = [0; 64];
        deps[1] = self.dependencies;
        if (self.debt | self.eligible) & !3 != 0 {
            return None;
        }
        // One or more registered rows outside S1 force partial mode.
        atomfast_core::loss::select(
            if mixed { 7 } else { 3 },
            self.debt,
            self.eligible,
            self.full_due,
            &deps,
        )
    }
}

/// A single authorized selection. No receipt or debt is changed by reading.
pub struct Delivery<'a> {
    export: Export<'a>,
    access: Access,
    binding: [u8; 56],
    cancelled: bool,
    next_detail: u32,
    stored_contexts: u16,
}
impl<'a> Delivery<'a> {
    #[cfg(any(test, target_os = "espidf", feature = "host-transport"))]
    #[cfg(not(feature = "f1-local"))]
    pub(crate) fn release(self) -> &'a mut [u8; 2944] {
        self.export.bytes
    }

    #[cfg(any(test, target_os = "espidf", feature = "host-transport"))]
    #[cfg(not(feature = "f1-local"))]
    pub(crate) fn pinned(&self, area: [u8; 24], revision: u64) -> bool {
        !self.cancelled
            && self.export.frozen.is_some()
            && self.export.generation == revision
            && self.export.bytes[8..32] == area
    }

    /// Borrow storage only after all fallible reads and root writes succeed.
    #[cfg(any(test, target_os = "espidf", feature = "host-transport"))]
    #[cfg(not(feature = "f1-local"))]
    pub(crate) fn automatic<F: Flash>(
        s: &mut Store<'_, F>,
        area: [u8; 24],
        epoch: u64,
        slot: &mut Option<&'a mut [u8; 2944]>,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<Option<(Self, Access)>, Error<F::Error>> {
        let state = s.loss_debt(d, p)?;
        if state.pending & 3 == 0 {
            return Ok(None);
        }
        let saved = if state.pinned != 0 && debt::frozen(p) {
            let m = debt::META + 16;
            Some(Access {
                epoch: wide(p, m),
                eligible: wide(p, m + 8),
                debt: wide(p, m + 16),
                dependencies: wide(p, m + 24),
                full_due: wide(p, m + 32) == 1,
                dictionary: wide(p, m + 40),
            })
        } else {
            None
        };
        let dependencies = s.event_loss_dependencies(d, p)?;
        if epoch == 0 || dependencies == u64::MAX {
            return Err(Error::Dependencies);
        }
        let current = Access {
            epoch,
            eligible: 3,
            debt: state.pending & 3,
            dependencies,
            full_due: false,
            dictionary: 1,
        };
        let resume = saved.filter(|a| {
            a.epoch == epoch
                && a.eligible == 3
                && a.dictionary == current.dictionary
                && a.dependencies == dependencies
        });
        let access = resume.unwrap_or(current);
        let buf = slot.as_deref_mut().ok_or(Error::Dependencies)?;
        let tx = if resume.is_some() {
            Delivery::resume(s, area, access, buf, d, p)?
        } else {
            Delivery::reserve(s, area, access, buf, d, p)?
        };
        let Delivery {
            export, binding, ..
        } = tx;
        let Export {
            totals,
            instance,
            selected,
            generation,
            root,
            page,
            frozen,
            digest,
            events,
            boot,
            min,
            max,
            ..
        } = export;
        let export = Export {
            bytes: slot.take().ok_or(Error::Dependencies)?,
            totals,
            instance,
            selected,
            generation,
            root,
            page,
            frozen,
            digest,
            events,
            boot,
            min,
            max,
        };
        Ok(Some((
            Self {
                export,
                access,
                binding,
                cancelled: false,
                next_detail: 1,
                stored_contexts: 0,
            },
            access,
        )))
    }
    /// Reopen the published version. Rehash its interval prefix before exposing any part.
    pub fn resume<F: Flash>(
        s: &mut Store<'_, F>,
        area: [u8; 24],
        access: Access,
        bytes: &'a mut [u8; 2944],
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<Self, Error<F::Error>> {
        let volume = crate::volume::Volume::load(s.media, p)?;
        let totals = s.loss_totals(d, p)?;
        let state = super::Debt::read(totals, d, p).ok_or(Error::Dependencies)?;
        if state.pinned == 0
            || !debt::frozen(p)
            || volume.instance != s.instance()
            || volume.accounting_area != Some(area)
            || p[debt::START + 8..debt::START + 32] != area
            || p[debt::META + 16..debt::META + 64] != debt::authority(access)
        {
            return Err(Error::Conflict);
        }
        let selected = access
            .selection(p[debt::START + 128] & 128 != 0)
            .ok_or(Error::Dependencies)?;
        let n = wide(p, debt::META + 8) as usize;
        bytes[..1920].copy_from_slice(&p[debt::START..]);
        s.contexts(totals, p)?;
        let u = super::context::PIN_COUNTS;
        let m = super::context::PIN_DEPS;
        bytes[1920..2432].copy_from_slice(&p[u..u + 512]);
        bytes[2432..].copy_from_slice(&p[m..m + 512]);
        let export = Export {
            bytes,
            totals,
            instance: s.instance(),
            selected,
            generation: state.pinned,
            root: [0; 32],
            page: 0,
            frozen: Some(n),
            digest: Sha256::new(),
            events: 0,
            boot: None,
            min: u64::MAX,
            max: 0,
        };
        Ok(Self {
            export,
            access,
            binding: d[8..64].try_into().unwrap(),
            cancelled: false,
            next_detail: 1,
            stored_contexts: 0,
        })
    }
    pub fn reserve<F: Flash>(
        s: &mut Store<'_, F>,
        area: [u8; 24],
        access: Access,
        bytes: &'a mut [u8; 2944],
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<Self, Error<F::Error>> {
        s.ensure_no_loss_hold(d, p)?;
        let mut state = s.loss_debt(d, p)?;
        if state.pending & access.eligible & !access.debt != 0 {
            return Err(Error::Dependencies);
        }
        let selected = access
            .selection(state.pending > 3)
            .ok_or(Error::Dependencies)?;
        let mut x = Export::begin(s, area, access.dependencies, selected, bytes, d, p)?;
        // A new root durably consumes a number before the first byte leaves.
        let binding = d[8..64].try_into().unwrap();
        state.pending |= access.debt;
        state.pinned = s.generation().checked_add(1).ok_or(Error::Exhausted)?;
        state.changed = 0;
        s.update_debt(d, p, x.totals, state)?;
        x.generation = state.pinned;
        x.root = Sha256::digest(&d[BASE..super::END]).into();
        put(x.bytes, 32, state.pinned);
        put(x.bytes, 40, state.full);
        Ok(Self {
            export: x,
            access,
            binding,
            cancelled: false,
            next_detail: 1,
            stored_contexts: 0,
        })
    }
    fn check<F: Flash>(
        &mut self,
        s: &mut Store<'_, F>,
        live: Option<Access>,
        p: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        if self.cancelled {
            return Err(Error::Conflict);
        }
        self.cancelled = true;
        if !s.settled()
            || s.generation() < wide(self.export.bytes, 32)
            || live != Some(self.access)
            || self.access.selection(self.export.bytes[128] & 128 != 0)
                != Some(self.export.selected)
            || s.active_descriptor(p)?[8..64] != self.binding
        {
            return Err(Error::Conflict);
        }
        self.cancelled = false;
        Ok(())
    }
    #[cfg(not(feature = "f1-local"))]
    pub(crate) fn authorize<F: Flash>(
        &mut self,
        s: &mut Store<'_, F>,
        live: Option<Access>,
        key: Key,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        self.check(s, live, p)?;
        if !matches!(key.kind, 15..=17)
            || key != self.key(key.kind, key.id)
            || self.export.frozen.is_none()
            || !self.export.complete()
        {
            return Err(Error::Conflict);
        }
        self.export.current(s, d, p)
    }
    fn queued_detail<'b, F: Flash>(
        &self,
        s: &mut Store<'_, F>,
        out: &'b mut [u8],
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<Object<'b>, Error<F::Error>> {
        let id = u64::from(self.next_detail);
        let (row, context) = self.export.detail(s, id, d, p)?;
        let slot = wide(&context, 64);
        if slot >= 16 {
            return Err(Error::Dependencies);
        }
        let (key, data): (_, &[u8]) = if self.stored_contexts & (1u16 << slot) == 0 {
            (self.key(17, slot + 1), &context)
        } else {
            (self.key(16, id), &row)
        };
        out[..data.len()].copy_from_slice(data);
        Object::new(key, &out[..data.len()]).ok_or(Error::Dependencies)
    }

    /// Volatile cursor. A restart verifies each distinct context again.
    /// The local reference always names the authorizing detail, even for kind 17.
    pub fn next_object<'b, F: Flash>(
        &mut self,
        s: &mut Store<'_, F>,
        live: Option<Access>,
        out: &'b mut [u8; 2944],
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<(u32, Object<'b>), Error<F::Error>> {
        out.fill(0);
        self.check(s, live, p)?;
        if self.export.frozen.is_none() {
            return Err(Error::Dependencies);
        }
        if u64::from(self.next_detail) <= wide(self.export.bytes, 192) {
            return Ok((self.next_detail, self.queued_detail(s, out, d, p)?));
        }
        out.copy_from_slice(self.export.summary(s, d, p)?);
        Ok((
            1,
            Object::new(self.key(15, 1), out).ok_or(Error::Dependencies)?,
        ))
    }

    /// Contiguous range only. Never cross a context that has not yet been stored.
    #[cfg(not(feature = "f1-local"))]
    pub(crate) fn detail_range<F: Flash>(
        &mut self,
        s: &mut Store<'_, F>,
        live: Option<Access>,
        index: u32,
        op: Operation,
        body: &mut [u8],
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<usize, Error<F::Error>> {
        self.authorize(s, live, self.key(16, u64::from(index)), d, p)?;
        if index < self.next_detail || index - self.next_detail > 44 {
            return Err(Error::Conflict);
        }
        use atomfast_core::fragment::WIDTH;
        let limit = body.len() / WIDTH;
        self.visit_details(s, index, op, limit, self.stored_contexts, d, p, |i, f| {
            body[i * WIDTH..(i + 1) * WIDTH].copy_from_slice(&f.encode());
            Ok(())
        })
    }

    /// Do not schedule a second lane across an unresolved context.
    #[cfg(not(feature = "f1-local"))]
    pub(crate) fn can_extend<F: Flash>(
        &self,
        s: &mut Store<'_, F>,
        offset: usize,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<bool, Error<F::Error>> {
        let next = u64::from(self.next_detail) + offset as u64;
        if next > wide(self.export.bytes, 192) {
            return Ok(false);
        }
        let (_, ctx) = self.export.lookup(s, next, d, p)?;
        let slot = wide(&ctx, 64);
        Ok(slot < 16 && self.stored_contexts & (1u16 << slot) != 0)
    }
    // No borrow of the writer escapes this call. Check the pinned snapshot
    // once per traversal, then validate each selected page and every fragment.
    pub(in crate::afm_store) fn visit_details<F: Flash>(
        &self,
        s: &mut Store<'_, F>,
        index: u32,
        op: Operation,
        limit: usize,
        contexts: u16,
        d: &mut Descriptor,
        p: &mut Page,
        mut visit: impl FnMut(usize, Fragment) -> Result<(), Error<F::Error>>,
    ) -> Result<usize, Error<F::Error>> {
        let frozen = self.export.frozen.ok_or(Error::Dependencies)?;
        let total = wide(self.export.bytes, 192);
        if index == 0 || u64::from(index) > total || limit == 0 || total > frozen as u64 {
            return Err(Error::Dependencies);
        }
        self.export.current(s, d, p)?;
        let live_totals = s.loss_totals(d, p)?;
        let live = live_totals.count();
        if live < frozen {
            return Err(Error::Conflict);
        }
        let events: [u8; super::PAGES] = debt::counts(p).try_into().unwrap();
        let mut skip = index as usize - 1;
        let mut n = 0;
        let want = limit.min(total as usize - skip);
        for (page, &event_count) in events.iter().enumerate().take(frozen.div_ceil(ROWS)) {
            // On a partially filled last page, appended rows may affect
            // counts. Never use them to extend the frozen prefix.
            let offset = page * ROWS;
            let length = (frozen - offset).min(ROWS);
            let selected = self.export.selected;
            if live_totals.environment == 0 && (live - offset <= length || length == ROWS) {
                let count = match selected {
                    1 => length
                        .checked_sub(event_count as usize)
                        .ok_or(Error::Dependencies)?,
                    2 => event_count as usize,
                    3 => length,
                    _ => return Err(Error::Dependencies),
                };
                if skip >= count {
                    skip -= count;
                    continue;
                }
            }
            let (_, rows) = s.loss_block(page, d, p)?.ok_or(Error::Dependencies)?;
            for v in rows.take(length) {
                if selected & (1u64 << (v.stream - 1)) == 0 {
                    continue;
                }
                if skip != 0 {
                    skip -= 1;
                    continue;
                }
                // loss_block validates the dictionary mask and slot numbers.
                if contexts & (1u16 << v.context()) == 0 {
                    return if n > 0 {
                        Ok(n)
                    } else {
                        Err(Error::Dependencies)
                    };
                }
                let key = self.key(16, u64::from(index) + n as u64);
                let data = v.encode().ok_or(Error::Dependencies)?;
                visit(
                    n,
                    Fragment::new(key, &data, 0, op).ok_or(Error::Dependencies)?,
                )?;
                n += 1;
                if n == want {
                    return Ok(n);
                }
            }
        }
        Err(Error::Dependencies)
    }
    /// Only the dispatcher's validated, closed receipt may move this cursor.
    #[cfg(not(feature = "f1-local"))]
    pub(crate) fn advance_range<F: Flash>(
        &mut self,
        s: &mut Store<'_, F>,
        live: Option<Access>,
        first: Key,
        count: u8,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        self.authorize(s, live, first, d, p)?;
        s.ensure_no_loss_hold(d, p)?;
        let next = self
            .next_detail
            .checked_add(u32::from(count))
            .ok_or(Error::Conflict)?;
        if first != self.key(16, u64::from(self.next_detail))
            || u64::from(next) > wide(self.export.bytes, 192) + 1
        {
            return Err(Error::Conflict);
        }
        self.next_detail = next;
        Ok(())
    }
    /// Advance only after closure of the flash claim and matching storage
    /// confirmation. Summary receipts must go through settle instead.
    pub fn advance<F: Flash>(
        &mut self,
        s: &mut Store<'_, F>,
        live: Option<Access>,
        receipt: &crate::manifest::Transfer<'_>,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        self.check(s, live, p)?;
        s.ensure_no_loss_hold(d, p)?;
        if self.export.frozen.is_none()
            || u64::from(self.next_detail) > wide(self.export.bytes, 192)
        {
            return Err(Error::Dependencies);
        }
        let mut buf = [0; 72];
        let object = self.queued_detail(s, &mut buf, d, p)?;
        let volume = crate::volume::Volume::load(s.media, p)?;
        let binding = volume.effective(d).ok_or(Error::Conflict)?;
        if volume.instance != self.export.instance
            || volume.accounting_area != Some(object.key().instance)
            || !receipt.allows(binding, object)
        {
            return Err(Error::Conflict);
        }
        if object.key().kind == 17 {
            self.stored_contexts |= 1u16 << (object.key().id - 1);
        } else {
            self.next_detail += 1;
        }
        Ok(())
    }
    /// The receiver may witness kind 15 only after validating and pinning
    /// the complete interval digest and catalogue in the independent journal.
    pub fn settle<F: Flash>(
        &mut self,
        s: &mut Store<'_, F>,
        live: Option<Access>,
        receipt: &crate::manifest::Transfer<'_>,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        self.check(s, live, p)?;
        s.ensure_no_loss_hold(d, p)?;
        self.export.current(s, d, p)?;
        if self.export.frozen.is_none()
            || !self.export.complete()
            || receipt.status() != crate::manifest::Status::Witnessed
        {
            return Err(Error::Dependencies);
        }
        let key = self.key(15, 1);
        let object = atomfast_core::fragment::Object::new(key, self.export.bytes)
            .ok_or(Error::Dependencies)?;
        let volume = crate::volume::Volume::load(s.media, p)?;
        let t = s.loss_totals(d, p)?;
        let binding = volume.effective(d).ok_or(Error::Conflict)?;
        let mut state = super::Debt::read(t, d, p).ok_or(Error::Dependencies)?;
        if volume.accounting_area != Some(key.instance)
            || volume.instance != self.export.instance
            || binding.target == [0; 24]
            || state.pinned != key.revision
            || !receipt.allows(binding, object)
        {
            return Err(Error::Conflict);
        }
        state.pending &= !(self.export.selected & !state.changed);
        if self.export.bytes[128] & 128 == 0 {
            state.full = key.revision;
        }
        state.pinned = 0;
        state.changed = 0;
        self.cancelled = true;
        s.update_debt(d, p, t, state)
    }
    fn key(&self, kind: u8, id: u64) -> Key {
        Key {
            instance: self.export.bytes[8..32].try_into().unwrap(),
            kind,
            id,
            revision: wide(self.export.bytes, 32),
            dictionary: self.access.dictionary,
            source: 1,
        }
    }
    pub fn step<F: Flash>(
        &mut self,
        s: &mut Store<'_, F>,
        live: Option<Access>,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<bool, Error<F::Error>> {
        self.check(s, live, p)?;
        let done = self.export.step(s, d, p)?;
        if done && self.export.frozen.is_none() {
            self.cancelled = true;
            let state = s.loss_debt(d, p)?;
            if state.pinned != self.export.generation {
                return Err(Error::Conflict);
            }
            s.publish_pin(
                d,
                p,
                self.export.totals,
                state,
                debt::Pin::Save(self.export.bytes, self.access),
            )?;
            self.export.frozen = Some(self.export.totals.count());
            self.cancelled = false;
        }
        Ok(done)
    }
    pub fn part<F: Flash>(
        &mut self,
        s: &mut Store<'_, F>,
        live: Option<Access>,
        part: u32,
        op: Operation,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<Fragment, Error<F::Error>> {
        self.check(s, live, p)?;
        Fragment::new(self.key(15, 1), self.export.summary(s, d, p)?, part, op)
            .ok_or(Error::InvalidEdit)
    }
    /// Resolve only through an authorized interval. Send once per distinct key before details.
    pub fn context_for_detail<F: Flash>(
        &mut self,
        s: &mut Store<'_, F>,
        live: Option<Access>,
        id: u64,
        op: Operation,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<Fragment, Error<F::Error>> {
        self.check(s, live, p)?;
        let (_, ctx) = self.export.detail(s, id, d, p)?;
        let slot = wide(&ctx, 64).checked_add(1).ok_or(Error::InvalidEdit)?;
        Fragment::new(self.key(17, slot), &ctx, 0, op).ok_or(Error::InvalidEdit)
    }
    pub fn detail<F: Flash>(
        &mut self,
        s: &mut Store<'_, F>,
        live: Option<Access>,
        id: u64,
        op: Operation,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<(Fragment, [u8; 72]), Error<F::Error>> {
        self.check(s, live, p)?;
        let (data, ctx) = self.export.detail(s, id, d, p)?;
        Ok((
            Fragment::new(self.key(16, id), &data, 0, op).ok_or(Error::InvalidEdit)?,
            ctx,
        ))
    }
}

// Reconstruct exactly one held object. This is an integrity check, never
// permission to resume delivery or to bypass the full prefix scan.
impl<F: Flash> Store<'_, F> {
    pub(in crate::afm_store) fn held_delivery<'b>(
        &mut self,
        buf: &'b mut [u8; 2944],
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<Delivery<'b>, Error<F::Error>> {
        let t = self.loss_totals(d, p)?;
        if t.count() == 0 || !debt::frozen(p) {
            return Err(Error::Dependencies);
        }
        let area = p[debt::START + 8..debt::START + 32].try_into().unwrap();
        let m = debt::META + 16;
        let access = Access {
            epoch: wide(p, m),
            eligible: wide(p, m + 8),
            debt: wide(p, m + 16),
            dependencies: wide(p, m + 24),
            full_due: wide(p, m + 32) == 1,
            dictionary: wide(p, m + 40),
        };
        Delivery::resume(self, area, access, buf, d, p)
    }
    pub(in crate::afm_store) fn held_loss<'b>(
        &mut self,
        kind: u8,
        index: u32,
        buf: &'b mut [u8; 2944],
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<atomfast_core::fragment::Object<'b>, Error<F::Error>> {
        if index == 0 {
            return Err(Error::Dependencies);
        }
        let tx = self.held_delivery(buf, d, p)?;
        let (key, len) = match kind {
            15 if index == 1 => (tx.key(15, 1), 2944),
            16 | 17 => {
                let (row, ctx) = tx.export.lookup(self, u64::from(index), d, p)?;
                if kind == 16 {
                    let k = tx.key(16, u64::from(index));
                    buf[..64].copy_from_slice(&row);
                    (k, 64)
                } else {
                    let k = tx.key(
                        17,
                        wide(&ctx, 64).checked_add(1).ok_or(Error::Dependencies)?,
                    );
                    buf[..72].copy_from_slice(&ctx);
                    (k, 72)
                }
            }
            _ => return Err(Error::InvalidEdit),
        };
        atomfast_core::fragment::Object::new(key, &buf[..len]).ok_or(Error::Dependencies)
    }
}
