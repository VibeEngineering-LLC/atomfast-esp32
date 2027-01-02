//! Р ТђР В -06. Volatile summaries of AFM1 data pages only. A selection is a
//! proposal, never permission to erase before loss accounting is durable.
use atomfast_core::{afm::SLOTS, retention::Stream};

#[derive(Clone, Copy)]
pub struct Entry {
    pub stream: Stream,
    pub order: u64,
    pub state: State,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Free,
    Confirmed,
    Disabled,
    Reclaim,
    Own,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Choice {
    pub page: u16,
    pub index: usize,
    pub reason: Reason,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Page,
    Incomplete,
    Targets,
    Disabled,
    Missing,
}

const NONE: u8 = u8::MAX;
const CONFIRMED: usize = 3;
// Status codes 1..=7 in M1ST order. Empty slots have no stream.
const fn bucket(state: State) -> usize {
    state as usize - 1
}
const STATES: usize = 7;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct PageSummary {
    order: [u64; 4],
    oldest: [u8; 4],
    count: [u8; 3],
    free: u8,
    raw: [u8; STATES],
    ready: bool,
}
impl PageSummary {
    fn summarize(rows: [Option<Entry>; SLOTS]) -> Self {
        let mut s = Self {
            oldest: [NONE; 4],
            free: NONE,
            ready: true,
            ..Self::default()
        };
        for (i, row) in rows.into_iter().enumerate() {
            let Some(entry) = row else {
                s.free = s.free.min(i as u8);
                continue;
            };
            let stream = entry.stream as usize;
            s.count[stream] += 1;
            if stream == Stream::Raw as usize && entry.state != State::Empty {
                s.raw[bucket(entry.state)] += 1;
            }
            let group = if entry.state == State::Witnessed {
                CONFIRMED
            } else {
                stream
            };
            if s.oldest[group] == NONE || entry.order < s.order[group] {
                s.oldest[group] = i as u8;
                s.order[group] = entry.order;
            }
        }
        s
    }
}
pub struct Index<'a> {
    pages: &'a mut [PageSummary],
    used: [u32; 3],
    raw: [u32; STATES],
    remaining: usize,
}
impl<'a> Index<'a> {
    pub fn new(pages: &'a mut [PageSummary]) -> Option<Self> {
        if pages.is_empty() || pages.len() > 4665 {
            return None;
        }
        pages.fill(PageSummary::default());
        Some(Self {
            remaining: pages.len(),
            pages,
            used: [0; 3],
            raw: [0; STATES],
        })
    }
    pub fn replace(&mut self, page: u16, rows: [Option<Entry>; SLOTS]) -> Result<(), Error> {
        let p = self.pages.get_mut(page as usize).ok_or(Error::Page)?;
        if rows.iter().flatten().any(|e| e.state == State::Empty) {
            return Err(Error::Page);
        }
        let next = PageSummary::summarize(rows);
        if !p.ready {
            self.remaining -= 1
        }
        for i in 0..3 {
            self.used[i] = self.used[i] - u32::from(p.count[i]) + u32::from(next.count[i]);
        }
        for i in 0..STATES {
            self.raw[i] = self.raw[i] - u32::from(p.raw[i]) + u32::from(next.raw[i]);
        }
        *p = next;
        Ok(())
    }
    pub fn choose(&self, incoming: Stream, targets: [u32; 3]) -> Result<Choice, Error> {
        if self.remaining != 0 {
            return Err(Error::Incomplete);
        }
        if targets.iter().copied().map(u64::from).sum::<u64>() != (self.pages.len() * SLOTS) as u64
        {
            return Err(Error::Targets);
        }
        let dest = incoming as usize;
        if targets[dest] == 0 {
            return Err(Error::Disabled);
        }
        let mut best = None;
        for (id, p) in self.pages.iter().enumerate() {
            if p.free != NONE {
                return Ok(Choice {
                    page: id as u16,
                    index: p.free as usize,
                    reason: Reason::Free,
                });
            }
            for group in 0..4 {
                if p.oldest[group] == NONE {
                    continue;
                }
                let (rank, reason) = if group == CONFIRMED {
                    (0, Reason::Confirmed)
                } else if targets[group] == 0 {
                    (1, Reason::Disabled)
                } else if self.used[dest] < targets[dest] && self.used[group] > targets[group] {
                    (2, Reason::Reclaim)
                } else if group == dest {
                    (3, Reason::Own)
                } else {
                    continue;
                };
                let key = (rank, p.order[group], id, p.oldest[group]);
                if best.as_ref().is_none_or(|(k, _)| key < *k) {
                    best = Some((key, reason));
                }
            }
        }
        let ((_, _, page, index), reason) = best.ok_or(Error::Missing)?;
        Ok(Choice {
            page: page as u16,
            index: index as usize,
            reason,
        })
    }
}

use crate::{
    afm_store::{
        status::{self, Binding, Patch, State, Status},
        Descriptor, Error as StorageError, Store,
    },
    media::Flash,
    radio_task::{Driver, Task},
    raw_writer::{self, Plan, Prepared, Receipt},
};
use atomfast_core::{
    afm::{Page, Slot},
    decoder::Session,
};
pub const PAGES: usize = status::SLOTS / SLOTS;

#[derive(Debug, PartialEq, Eq)]
pub enum Failure<E> {
    Storage(StorageError<E>),
    Index(Error),
    Mismatch,
}
impl<E> From<StorageError<E>> for Failure<E> {
    fn from(e: StorageError<E>) -> Self {
        Self::Storage(e)
    }
}
impl<E> From<Error> for Failure<E> {
    fn from(e: Error) -> Self {
        Self::Index(e)
    }
}

pub(crate) enum Admission {
    Checked(bool),
    /// Resolve the immutable sensor reference before admitting this row.
    LocalEnvironment(u64),
}

// One entry per live M1 sensor in the common case. Older revisions may
// evict entries, but every miss reloads from the same active root.
#[derive(Default)]
struct EnvironmentCache {
    rows: [Option<(u32, crate::catalog::environment::Environment)>; 4],
    next: usize,
}
impl EnvironmentCache {
    fn validate<F: Flash>(
        &mut self,
        store: &mut Store<'_, F>,
        id: u16,
        body: &Slot,
        current: Status,
        config: u64,
        d: &mut Descriptor,
        buf: &mut Page,
    ) -> Result<(), Failure<F::Error>> {
        if current.state != State::Ready
            || !current.internal
            || current.card
            || !current.correction
            || body[..24] != store.instance()
        {
            return Err(Failure::Mismatch);
        }
        let idx = u32::from_le_bytes(body[28..32].try_into().unwrap());
        let row = if let Some((_, row)) = self.rows.iter().flatten().find(|(key, _)| *key == idx) {
            *row
        } else {
            let row = store
                .environment_dictionary(d, buf)?
                .get(idx)
                .ok_or(StorageError::Dependencies)?;
            store.read_page(id, buf)?;
            self.rows[self.next] = Some((idx, row));
            self.next = (self.next + 1) % self.rows.len();
            row
        };
        let mut ctx = row.context(store.instance(), idx);
        // Only occurrence data comes from the row. The
        // registration ledger bounds the first three
        // numbers. UTC and corrections are unsupported.
        let wide = |i: usize| u64::from_le_bytes(body[i..i + 8].try_into().unwrap());
        ctx.seq = wide(40);
        ctx.registration_order = wide(48);
        ctx.boot = wide(56);
        ctx.read_us = wide(64);
        if ctx.config_revision > config
            || ctx.read_us == 0
            || ctx.seq > ctx.registration_order
            || crate::poll::record::decode(body, &ctx).is_err()
        {
            return Err(Failure::Mismatch);
        }
        Ok(())
    }
}

#[cfg(all(test, feature = "f1"))]
#[path = "f1_observer/replace_test.rs"]
mod replace_test;

/// Tied to one verified binding and root. Never reuse after an unrelated
/// publication, rebind, media replacement or indeterminate transaction.
pub struct Directory<'a> {
    #[cfg(not(feature = "f1-local"))]
    recent: outbox::Recent,
    index: Index<'a>,
    binding: Binding,
    instance: [u8; 24],
    generation: u64,
    next: usize,
}
fn slot(page: &Page, i: usize) -> &Slot {
    let start = 64 + i * 192;
    page[start..start + 192].try_into().unwrap()
}
pub(crate) fn rows<F: Flash>(
    store: &mut Store<'_, F>,
    id: usize,
    statuses: &Page,
    buf: &mut Page,
) -> Result<[Option<Entry>; SLOTS], Failure<F::Error>> {
    let mut entries = [None; SLOTS];
    let exists = id < usize::from(store.count());
    if exists {
        store.read_page(id as u16, buf)?;
    }
    for (i, out) in entries.iter_mut().enumerate() {
        let s = status::placement_status(statuses, id, i).ok_or(Failure::Mismatch)?;
        if !exists || slot(buf, i)[24] == 0 {
            if s != Status::EMPTY {
                return Err(Failure::Mismatch);
            }
            continue;
        }
        if !s.internal || s.state == State::Empty {
            return Err(Failure::Mismatch);
        }
        let b = slot(buf, i);
        let stream = match b[24] {
            1 => Stream::Raw,
            2 => Stream::Aggregate,
            3 => Stream::Environment,
            _ => return Err(Failure::Mismatch),
        };
        let order = u64::from_le_bytes(b[48..56].try_into().unwrap());
        *out = Some(Entry {
            stream,
            order,
            state: s.state,
        });
    }
    Ok(entries)
}
impl<'a> Directory<'a> {
    pub fn start<F: Flash>(
        store: &Store<'_, F>,
        binding: Binding,
        pages: &'a mut [PageSummary],
    ) -> Result<Self, Failure<F::Error>> {
        if pages.len() != PAGES || store.staged() || store.uncertain() {
            return Err(Failure::Mismatch);
        }
        Ok(Self {
            #[cfg(not(feature = "f1-local"))]
            recent: outbox::Recent::default(),
            index: Index::new(pages).ok_or(Error::Page)?,
            binding,
            instance: store.instance(),
            generation: store.generation(),
            next: 0,
        })
    }
    fn valid<F: Flash>(&self, store: &Store<'_, F>) -> bool {
        self.generation == store.generation()
            && self.instance == store.instance()
            && store.settled()
    }
    /// One group per turn. Never infer free space from a partial read.
    pub fn rebuild<F: Flash>(
        &mut self,
        store: &mut Store<'_, F>,
        d: &mut Descriptor,
        statuses: &mut Page,
        buf: &mut Page,
    ) -> Result<bool, Failure<F::Error>> {
        if !self.valid(store) {
            return Err(Failure::Mismatch);
        }
        if self.next == PAGES {
            return Ok(true);
        }
        store.placement_group(self.binding, self.next / status::GROUP, d, statuses)?;
        let end = (self.next + status::GROUP).min(PAGES);
        for id in self.next..end {
            self.index
                .replace(id as u16, rows(store, id, statuses, buf)?)?;
        }
        self.next = end;
        Ok(end == PAGES)
    }
    pub fn reserve_raw<F: Flash>(
        &self,
        store: &mut Store<'_, F>,
        targets: [u32; 3],
        d: &mut Descriptor,
        statuses: &mut Page,
        buf: &mut Page,
    ) -> Result<Reservation, Failure<F::Error>> {
        self.reserve(store, Stream::Raw, targets, d, statuses, buf)
    }
    fn reserve<F: Flash>(
        &self,
        store: &mut Store<'_, F>,
        incoming: Stream,
        targets: [u32; 3],
        d: &mut Descriptor,
        statuses: &mut Page,
        buf: &mut Page,
    ) -> Result<Reservation, Failure<F::Error>> {
        if !self.valid(store) {
            return Err(Failure::Mismatch);
        }
        let choice = self.index.choose(incoming, targets)?;
        let id = usize::from(choice.page);
        if choice.page > store.count() {
            return Err(Failure::Mismatch);
        }
        store.placement_group(self.binding, id / status::GROUP, d, statuses)?;
        let current = rows(store, id, statuses, buf)?;
        if PageSummary::summarize(current) != self.index.pages[id] {
            return Err(Failure::Mismatch);
        }
        let expected =
            status::placement_status(statuses, id, choice.index).ok_or(Failure::Mismatch)?;
        let displaced = current[choice.index].map(|_| *slot(buf, choice.index));
        let interruption = if expected.state == State::Sending {
            Some(store.interruption(
                self.binding,
                id * SLOTS + choice.index,
                displaced.as_ref().ok_or(Failure::Mismatch)?,
                d,
                statuses,
                buf,
            )?)
        } else {
            None
        };
        Ok(Reservation {
            interruption,
            choice,
            expected,
            displaced,
            current,
            generation: self.generation,
            instance: self.instance,
            binding: self.binding,
        })
    }
}
pub struct Reservation {
    interruption: Option<crate::afm_store::batch::Interruption>,
    current: [Option<Entry>; SLOTS],
    choice: Choice,
    expected: Status,
    displaced: Option<Slot>,
    generation: u64,
    instance: [u8; 24],
    binding: Binding,
}
impl Reservation {
    pub fn choice(&self) -> Choice {
        self.choice
    }
    pub fn displaced(&self) -> Option<&Slot> {
        self.displaced.as_ref()
    }
    /// Stage the status shadow, never the data or root. The writer supplies
    /// loss and dictionary dependencies and verifies them before publication.
    fn stage_raw<'a, F: Flash>(
        &'a self,
        store: &mut Store<'_, F>,
        session: Session,
        boot: &crate::registration::Boot,
        fields: crate::registration::Raw,
        d: &'a mut Descriptor,
        buf: &mut Page,
        dependencies: impl FnOnce(&mut [u8], Option<&Slot>, Reason) -> bool,
        joint: Option<crate::afm_store::measure_store::Joint<'_>>,
    ) -> Result<Plan<'a>, Failure<F::Error>> {
        if store.instance() != self.instance {
            return Err(Failure::Mismatch);
        }
        let patch = Patch {
            slot: usize::from(self.choice.page) * SLOTS + self.choice.index,
            expected: self.expected,
            next: Status {
                state: State::Ready,
                internal: true,
                card: false,
                correction: matches!(fields.timestamp, atomfast_core::raw::Timestamp::Unknown),
            },
        };
        #[cfg(feature = "f1-local")]
        store.history_before_raw(
            usize::from(self.choice.page),
            self.choice.index,
            self.displaced(),
            self.expected.word(),
            d,
            buf,
        );
        if let Some(v) = &self.interruption {
            v.prepare(store, self.binding, patch, d, buf)?;
        } else {
            store.prepare_status(self.generation, self.binding, &[patch], d, buf)?;
        }
        if matches!(fields.timestamp, atomfast_core::raw::Timestamp::Derived(_)) {
            return Err(Failure::Mismatch);
        }
        let source = crate::catalog::Source {
            device: session.device,
            source_id: fields.source_id,
            config_revision: fields.config_revision,
            dictionary_revision: fields.dictionary_revision,
            source_revision: fields.source_revision,
        };
        let index = store.add_source(source, d, buf)?;
        let stream = crate::catalog::stream_at(buf, index).ok_or(Failure::Mismatch)?;
        let meta = boot
            .raw_for(d, session, fields, index, stream)
            .ok_or(Failure::Mismatch)?;
        if let Some(body) = self.displaced() {
            if let Some(v) = &self.interruption {
                store.stage_interrupted(
                    body,
                    self.expected,
                    d,
                    buf,
                    v.number(),
                    self.choice.reason,
                )?;
            } else {
                store.stage_loss(body, self.expected, d, buf, self.choice.reason)?;
            }
        }
        if !dependencies(
            &mut d[crate::afm_store::measure_store::END..],
            self.displaced(),
            self.choice.reason,
        ) {
            return Err(Failure::Mismatch);
        }
        if let Some(j) = joint {
            if j.candidate.session.reservation().0.dictionary_revision != source.dictionary_revision
                || j.candidate.config != source.config_revision
            {
                return Err(Failure::Mismatch);
            }
            store.stage_joint(self.generation, j, d, buf)?;
        }
        Ok(Plan {
            generation: self.generation,
            page: self.choice.page,
            index: self.choice.index,
            displaced: self.displaced(),
            meta,
            descriptor: d,
        })
    }
}

use atomfast_core::ledger::Reading;
#[derive(Debug, PartialEq)]
pub enum PrepareError<E> {
    Allocation(Failure<E>),
    Sample(raw_writer::Error<core::convert::Infallible>),
}
pub struct Write<'a> {
    prepared: Prepared<'a>,
    reservation: &'a Reservation,
    order: u64,
}
impl Reservation {
    /// The descriptor tail belongs to the dictionary and loss owner. Never
    /// expose the status map or live batch links for modification here.
    pub fn prepare_raw<'a, F: Flash, D: Driver>(
        &'a self,
        store: &mut Store<'_, F>,
        task: &Task<D>,
        boot: &crate::registration::Boot,
        fields: crate::registration::Raw,
        d: &'a mut Descriptor,
        buf: &mut Page,
        dependencies: impl FnOnce(&mut [u8], Option<&Slot>, Reason) -> bool,
        verify: impl FnOnce(&Plan<'_>, &Reading, Option<&Reading>) -> bool,
    ) -> Result<Write<'a>, PrepareError<F::Error>> {
        self.prepare_joint(
            store,
            task,
            boot,
            fields,
            d,
            buf,
            dependencies,
            verify,
            None,
        )
    }
    pub(crate) fn prepare_joint<'a, F: Flash, D: Driver>(
        &'a self,
        store: &mut Store<'_, F>,
        task: &Task<D>,
        boot: &crate::registration::Boot,
        fields: crate::registration::Raw,
        d: &'a mut Descriptor,
        buf: &mut Page,
        dependencies: impl FnOnce(&mut [u8], Option<&Slot>, Reason) -> bool,
        verify: impl FnOnce(&Plan<'_>, &Reading, Option<&Reading>) -> bool,
        joint: Option<crate::afm_store::measure_store::Joint<'_>>,
    ) -> Result<Write<'a>, PrepareError<F::Error>> {
        let pending = task
            .pending()
            .ok_or(PrepareError::Sample(raw_writer::Error::NotReading))?;
        if !matches!(
            pending.record,
            crate::radio_task::Record::Update(atomfast_core::ledger::Update {
                arrival: atomfast_core::ledger::Arrival::Reading(..),
                ..
            })
        ) {
            return Err(PrepareError::Sample(raw_writer::Error::NotReading));
        }
        let paired = joint.is_some();
        let plan = self
            .stage_raw(
                store,
                pending.session,
                boot,
                fields,
                d,
                buf,
                dependencies,
                joint,
            )
            .map_err(PrepareError::Allocation)?;
        let order = plan.meta.registration_order;
        let end = crate::afm_store::measure_store::END;
        let link = paired.then(|| plan.descriptor[end - 6..end].try_into().unwrap());
        let mut prepared = Prepared::prepare(task, plan, verify).map_err(PrepareError::Sample)?;
        prepared.link = link;
        prepared.interruption = self.interruption.as_ref();
        Ok(Write {
            prepared,
            reservation: self,
            order,
        })
    }
}
impl Write<'_> {
    /// Keep this same operation across a remount. A different root requires
    /// a complete rebuild. Advance the volatile index only after copy-back.
    pub fn persist<F: Flash, D: Driver>(
        &self,
        directory: &mut Directory<'_>,
        task: &mut Task<D>,
        store: &mut Store<'_, F>,
        buf: &mut Page,
        verify: impl FnOnce(&Descriptor) -> bool,
    ) -> Result<Receipt, raw_writer::Error<F::Error>> {
        self.persist_observed(directory, task, store, buf, verify, None)
    }

    pub(crate) fn persist_observed<F: Flash, D: Driver>(
        &self,
        directory: &mut Directory<'_>,
        task: &mut Task<D>,
        store: &mut Store<'_, F>,
        buf: &mut Page,
        verify: impl FnOnce(&Descriptor) -> bool,
        scratch: Option<&mut Page>,
    ) -> Result<Receipt, raw_writer::Error<F::Error>> {
        let r = self.reservation;
        let page = usize::from(r.choice.page);
        if directory.generation != r.generation
            || directory.instance != r.instance
            || directory.binding != r.binding
            || directory.next != PAGES
            || directory.index.pages[page] != PageSummary::summarize(r.current)
        {
            return Err(raw_writer::Error::Conflict);
        }
        let receipt = self.prepared.persist_observed(
            task,
            store,
            buf,
            verify,
            scratch,
            r.choice.reason,
            r.expected.word(),
        )?;
        directory
            .install_registration(r, Stream::Raw, self.order)
            .map_err(|e| match e {
                Error::Page => raw_writer::Error::Location,
                _ => raw_writer::Error::Conflict,
            })?;
        directory.generation = store.generation();
        #[cfg(not(feature = "f1-local"))]
        directory
            .recent
            .published(self.order, page * SLOTS + r.choice.index);
        Ok(receipt)
    }
}

impl Directory<'_> {
    fn install_registration(
        &mut self,
        r: &Reservation,
        stream: Stream,
        order: u64,
    ) -> Result<(), Error> {
        let page = usize::from(r.choice.page);
        let mut next = r.current;
        if let Some(v) = &r.interruption {
            for at in v.others() {
                if at / SLOTS == page {
                    next[at % SLOTS].as_mut().ok_or(Error::Missing)?.state = State::Unknown;
                } else {
                    let counts = &mut self.index.pages[at / SLOTS].raw;
                    counts[bucket(State::Sending)] -= 1;
                    counts[bucket(State::Unknown)] += 1;
                    self.index.raw[bucket(State::Sending)] -= 1;
                    self.index.raw[bucket(State::Unknown)] += 1;
                }
            }
        }
        next[r.choice.index] = Some(Entry {
            stream,
            order,
            state: State::Ready,
        });
        // Same index and bounds as the checked reservation above.
        self.index.replace(r.choice.page, next)
    }
}

impl<'a> Directory<'a> {
    /// Check the active mapping and all its status words before copy-back.
    /// Do not expose the index until the new boot is durably recorded.
    pub(crate) fn recover<F: Flash>(
        store: &mut Store<'_, F>,
        binding: Binding,
        pages: &'a mut [PageSummary],
        d: &mut Descriptor,
        statuses: &mut Page,
        buf: &mut Page,
        delivery: Option<crate::afm_store::batch::BootBuffers<'_>>,
        mut check: impl FnMut(&Slot, Status) -> Admission,
    ) -> Result<(Self, crate::registration::Boot, u64), Failure<F::Error>> {
        if pages.len() != PAGES {
            return Err(Failure::Mismatch);
        }
        let mut sending = 0usize;
        #[cfg(feature = "f1")]
        let lineage = crate::registration::boot_lineage(store, d, buf, statuses)?;
        #[cfg(feature = "f1")]
        let head = lineage.head;
        #[cfg(not(feature = "f1"))]
        let head = crate::registration::check_lineage(store, d, buf)?;
        let sources = store.sources(d, buf)?;
        store.clocks(d, buf)?;
        store.check_wall(d, buf)?;
        store.check_losses(d, buf)?;
        store.check_events(d, statuses, buf)?;
        let checkpoint = store.check_measures(d, statuses, buf)?;
        let diagnostic = crate::afm_store::ingress_log::Diagnostics::read(d, store.instance())
            .ok_or(Failure::Mismatch)?;
        let mut high = (
            1,
            crate::registration::last(d, store.instance(), 1).ok_or(Failure::Mismatch)?,
        );
        let mut boundary = None;
        // The active root cannot change during this read-only pass.
        let mut environment = EnvironmentCache::default();
        let mut cache: Option<(u32, crate::afm_store::clock_store::Evidence)> = None;
        let mut index = Index::new(pages).ok_or(Error::Page)?;
        for start in (0..PAGES).step_by(status::GROUP) {
            store.placement_group(binding, start / status::GROUP, d, statuses)?;
            for id in start..(start + status::GROUP).min(PAGES) {
                let entries = rows(store, id, statuses, buf)?;
                for (i, entry) in entries.iter().enumerate() {
                    if entry.is_some() {
                        let body = *slot(buf, i);
                        let mut idx = u32::from_le_bytes(body[28..32].try_into().unwrap());
                        if body[24] == 1 && body[..24] == store.instance() {
                            let raw =
                                atomfast_core::raw::decode(&body).map_err(|_| Failure::Mismatch)?;
                            // Only the exact local high-water mark is a usable
                            // boundary. An older surviving row cannot stand in.
                            let latest =
                                !cfg!(feature = "f1-local") || raw.meta.session == head.session;
                            if latest
                                && raw.meta.boot == head.boot
                                && raw.meta.stream != high.0
                                && crate::registration::is_raw_stream(raw.meta.stream)
                            {
                                high = (
                                    raw.meta.stream,
                                    crate::registration::last(d, store.instance(), raw.meta.stream)
                                        .ok_or(Failure::Mismatch)?,
                                );
                            }
                            if raw.meta.boot == head.boot
                                && latest
                                && raw.meta.stream == high.0
                                && high.1 != 0
                                && raw.meta.seq == high.1
                                && raw.meta.valid
                            {
                                if boundary
                                    .replace((
                                        raw.mono_us,
                                        raw.meta.config_revision,
                                        raw.meta.registration_order,
                                        raw.meta.stream,
                                    ))
                                    .is_some()
                                {
                                    return Err(Failure::Mismatch);
                                }
                            }
                            if matches!(
                                raw.meta.timestamp,
                                atomfast_core::raw::Timestamp::Derived(_)
                            ) {
                                if cache.map(|c| c.0) != Some(idx) {
                                    cache = Some((idx, store.active_clock(idx, buf)?));
                                    store.read_page(id as u16, buf)?;
                                }
                                idx = cache
                                    .ok_or(Failure::Mismatch)?
                                    .1
                                    .derived_source(&raw)
                                    .ok_or(Failure::Mismatch)?;
                            } else if raw.meta.version != 1 {
                                return Err(Failure::Mismatch);
                            }
                        }
                        let current =
                            status::placement_status(statuses, id, i).ok_or(Failure::Mismatch)?;
                        sending += usize::from(current.state == State::Sending);
                        if !crate::registration::covers(d, head, &body)
                            || !sources.accepts(&body, idx)
                        {
                            return Err(Failure::Mismatch);
                        }
                        match check(&body, current) {
                            Admission::Checked(true) => {}
                            Admission::Checked(false) => return Err(Failure::Mismatch),
                            Admission::LocalEnvironment(config) => {
                                environment
                                    .validate(store, id as u16, &body, current, config, d, buf)?;
                            }
                        }
                    }
                }
                index.replace(id as u16, entries)?;
            }
        }
        let mut expected_preboot=store.generation().checked_add(u64::from(store.staged())).ok_or(StorageError::Exhausted)?;
        let needed = (if store.staged() { 2 } else { 1 })
            + u64::from(checkpoint)
            + u64::from(boundary.is_some())
            + u64::from(boundary.is_some() && diagnostic.open_seq != 0);
        store
            .generation()
            .checked_add(needed)
            .ok_or(StorageError::Exhausted)?;
        if head.boot == u64::MAX {
            return Err(StorageError::Exhausted.into());
        }
        #[cfg(feature = "f1")]
        lineage.restore(store, d, buf, statuses)?;
        #[cfg(not(feature = "f1"))]
        store.restore(buf)?;
        if let Some(work) = delivery {
            // Recovery converts every interrupted claim to Unknown on flash.
            let (batches, reset) = store.recover_counted(
                binding,
                crate::afm_store::batch::Scratch {
                    pair: work.pair,
                    patches: work.patches,
                    descriptor: d,
                    page: buf,
                },
            )?;
            // Each recovered batch publishes one status, even for zero changed rows.
            if !cfg!(feature = "f1") {
                expected_preboot = expected_preboot
                    .checked_add(u64::try_from(batches).map_err(|_| StorageError::Exhausted)?)
                    .ok_or(StorageError::Exhausted)?;
            }
            if reset != sending {
                return Err(Failure::Mismatch);
            }
            if reset != 0 {
                for page in index.pages.iter_mut() {
                    page.raw[bucket(State::Unknown)] +=
                        core::mem::take(&mut page.raw[bucket(State::Sending)]);
                }
                index.raw[bucket(State::Unknown)] +=
                    core::mem::take(&mut index.raw[bucket(State::Sending)]);
            }
        }
        if store.generation()!=expected_preboot {return Err(Failure::Mismatch);}
        let recovered = store.close_interrupted(d, statuses, buf)?;
        if recovered != checkpoint {
            return Err(Failure::Mismatch);
        }
        if recovered {
            expected_preboot = expected_preboot.checked_add(1).ok_or(StorageError::Exhausted)?;
        }
        if store.generation()!=expected_preboot {return Err(Failure::Mismatch);}
        if let Some((at, config, order, stream)) = boundary {
            if diagnostic.open_seq == 0
                || store.finish_interrupted_gap(head.boot, at, config, order, d, statuses, buf)?
            {
                expected_preboot=expected_preboot.checked_add(u64::from(diagnostic.open_seq!=0)).ok_or(StorageError::Exhausted)?;
                if store.generation()!=expected_preboot {return Err(Failure::Mismatch);}
                store.open_boot_gap(head.boot, at, config, stream, d, statuses, buf)?;
                expected_preboot=expected_preboot.checked_add(1).ok_or(StorageError::Exhausted)?;
            }
        }
        let generation = store.generation();
        if generation!=expected_preboot {return Err(Failure::Mismatch);}
        let boot = crate::registration::Boot::begin(store, generation, d, buf)?;
        if Some(store.generation())!=generation.checked_add(1) {return Err(Failure::Mismatch);}
        Ok((
            Self {
                #[cfg(not(feature = "f1-local"))]
                recent: outbox::Recent::default(),
                index,
                binding,
                instance: store.instance(),
                generation: store.generation(),
                next: PAGES,
            },
            boot,generation,
        ))
    }
}

impl Directory<'_> {
    pub(crate) fn save_clock<F: Flash>(
        &mut self,
        store: &mut Store<'_, F>,
        e: crate::afm_store::clock_store::Evidence,
        proven: (crate::clock::Boundary, u64),
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<u32, crate::afm_store::Error<F::Error>> {
        if !self.valid(store) {
            return Err(crate::afm_store::Error::Conflict);
        }
        let index = store.save_clock(self.generation, e, proven, d, p)?;
        #[cfg(feature = "f1")]
        if self.generation != store.generation()
            && crate::f1_observer::records::refinement::clock(store, index, e, p).is_none()
        {
            crate::f1_observer::live::lost(crate::f1_observer::records::time(0));
        }
        self.generation = store.generation();
        Ok(index)
    }
}

impl Directory<'_> {
    /// Scan at most one physical page per idle turn, with no retained flash borrow.
    pub(crate) fn correction_candidate<F: Flash>(
        &self,
        store: &mut Store<'_, F>,
        cursor: &mut usize,
        d: &mut Descriptor,
        map: &mut Page,
        p: &mut Page,
    ) -> Result<Option<(usize, Slot)>, Failure<F::Error>> {
        if !self.valid(store) {
            return Err(Failure::Mismatch);
        }
        let page = *cursor / SLOTS;
        if page >= usize::from(store.count()) {
            return Ok(None);
        }
        store.placement_group(self.binding, page / status::GROUP, d, map)?;
        store.read_page(page as u16, p)?;
        for i in *cursor % SLOTS..SLOTS {
            let pos = page * SLOTS + i;
            *cursor = pos + 1;
            let st = status::placement_status(map, page, i).ok_or(Failure::Mismatch)?;
            let b = slot(p, i);
            if !st.internal
                || st.card
                || !st.correction
                || matches!(st.state, State::Empty | State::Conflict | State::Sending)
                || b[..24] != self.instance
                || b[24] != 1
            {
                continue;
            }
            return Ok(Some((pos, *b)));
        }
        Ok(None)
    }
    /// Publish a separate complete raw version. No new registration, BLE
    /// session, or stream sequence is issued for a corrected timestamp.
    pub(crate) fn refine<F: Flash>(
        &mut self,
        store: &mut Store<'_, F>,
        r: &Reservation,
        position: usize,
        original: &Slot,
        clock: u32,
        d: &mut Descriptor,
        buf: &mut Page,
        dependencies: impl FnOnce(&mut [u8], &Slot, Option<&Slot>, Reason) -> bool,
        verify: impl FnOnce(&Descriptor) -> bool,
    ) -> Result<Slot, Failure<F::Error>> {
        use crate::afm_store::Edit;
        use atomfast_core::afm::Change;
        let target = usize::from(r.choice.page) * SLOTS + r.choice.index;
        if !self.valid(store)
            || self.next != PAGES
            || r.generation != self.generation
            || r.binding != self.binding
            || r.instance != self.instance
            || position >= status::SLOTS
            || target == position
            || self.index.pages[usize::from(r.choice.page)] != PageSummary::summarize(r.current)
            || matches!(
                r.expected.state,
                State::Sending | State::Unknown | State::Conflict
            )
        {
            return Err(Failure::Mismatch);
        }
        store.read_page((position / SLOTS) as u16, buf)?;
        if slot(buf, position % SLOTS) != original {
            return Err(Failure::Mismatch);
        }
        store.placement_group(self.binding, position / SLOTS / status::GROUP, d, buf)?;
        let prior = status::placement_status(buf, position / SLOTS, position % SLOTS)
            .ok_or(Failure::Mismatch)?;
        if !prior.internal
            || !prior.correction
            || matches!(prior.state, State::Empty | State::Conflict)
        {
            return Err(Failure::Mismatch);
        }
        let projection = store.project_time(clock, original, d, buf)?;
        let mut corrected = *original;
        corrected[28..32].copy_from_slice(&clock.to_le_bytes());
        corrected[36..40].copy_from_slice(&2u32.to_le_bytes());
        corrected[72..80].copy_from_slice(&projection.utc_us.to_le_bytes());
        corrected[88] = 1;
        corrected[92] = 4;
        let mut patches = [
            Patch {
                slot: position,
                expected: prior,
                next: Status {
                    correction: false,
                    ..prior
                },
            },
            Patch {
                slot: target,
                expected: r.expected,
                next: Status {
                    internal: true,
                    card: false,
                    state: State::Ready,
                    correction: false,
                },
            },
        ];
        if target < position {
            patches.swap(0, 1)
        }
        #[cfg(feature = "f1-local")]
        {
            store.history_before_raw(
                position / SLOTS,
                position % SLOTS,
                Some(original),
                prior.word(),
                d,
                buf,
            );
            store.history_before_raw(
                target / SLOTS,
                target % SLOTS,
                r.displaced(),
                r.expected.word(),
                d,
                buf,
            );
        }
        store.prepare_status(self.generation, self.binding, &patches, d, buf)?;
        if let Some(body) = r.displaced() {
            store.stage_loss(body, r.expected, d, buf, r.choice.reason)?;
        }
        if !dependencies(
            &mut d[crate::afm_store::measure_store::END..],
            &corrected,
            r.displaced(),
            r.choice.reason,
        ) {
            return Err(Failure::Mismatch);
        }
        let edit = Edit {
            page: r.choice.page,
            index: r.choice.index,
            slot: &corrected,
            change: if r.displaced.is_some() {
                Change::Replace
            } else {
                Change::Insert
            },
        };
        store.commit(self.generation, &[edit], d, verify, buf)?;
        #[cfg(feature = "f1")]
        let observed = if r.displaced().is_none() {
            crate::f1_observer::records::refinement::corrected(
                store,
                d,
                buf,
                position,
                original,
                prior.word(),
                target,
                &corrected,
            )
        } else {
            None
        };
        store.restore(buf)?;
        #[cfg(feature = "f1")]
        if observed
            .and_then(|before| {
                crate::f1_observer::records::refinement::restored(
                    store,
                    buf,
                    before,
                    r.choice.page,
                    u64::from_le_bytes(original[64..72].try_into().unwrap()),
                )
            })
            .is_none()
        {
            crate::f1_observer::live::lost(crate::f1_observer::records::time(0));
        }
        let mut entries = r.current;
        entries[r.choice.index] = Some(Entry {
            stream: Stream::Raw,
            order: u64::from_le_bytes(original[48..56].try_into().unwrap()),
            state: State::Ready,
        });
        self.index.replace(r.choice.page, entries)?;
        self.generation = store.generation();
        Ok(corrected)
    }
}

impl Directory<'_> {
    pub(crate) fn append_event<F: Flash>(
        &mut self,
        store: &mut Store<'_, F>,
        e: crate::afm_store::events::Event<'_>,
        d: &mut Descriptor,
        map: &mut Page,
        p: &mut Page,
        verify: impl FnOnce(&Slot, u64) -> bool,
    ) -> Result<Slot, StorageError<F::Error>> {
        if !self.valid(store) {
            return Err(StorageError::Conflict);
        }
        let slot = store.append_event(self.generation, e, d, map, p, verify)?;
        self.generation = store.generation();
        Ok(slot)
    }
}

impl Directory<'_> {
    pub(crate) fn record_ingress<F: Flash>(
        &mut self,
        store: &mut Store<'_, F>,
        pending: crate::radio_task::Pending,
        before_raw: bool,
        revision: u64,
        config: u64,
        d: &mut Descriptor,
        map: &mut Page,
        p: &mut Page,
    ) -> Result<bool, StorageError<F::Error>> {
        if !self.valid(store) {
            return Err(StorageError::Conflict);
        }
        let reading = store.record_ingress(pending, before_raw, revision, config, d, map, p)?;
        self.generation = store.generation();
        Ok(reading)
    }
}

impl Directory<'_> {
    #[cfg(not(feature = "f1-local"))]
    pub(crate) fn raw_states(&self) -> [u32; STATES] {
        self.index.raw
    }
    #[cfg(not(feature = "f1-local"))]
    pub(crate) fn raw_unconfirmed(&self) -> u32 {
        self.index.used[Stream::Raw as usize] - self.index.raw[bucket(State::Witnessed)]
    }
    #[cfg(not(feature = "f1-local"))]
    pub(crate) fn raw_pending(&self) -> bool {
        self.next == PAGES && self.raw_unconfirmed() != 0
    }
    pub(crate) fn local_records(&self) -> u32 {
        self.index.used.iter().sum()
    }
}

impl Directory<'_> {
    pub(crate) fn append_history<F: Flash>(
        &mut self,
        store: &mut Store<'_, F>,
        input: crate::afm_store::measure_store::Measurement<'_>,
        receipt: crate::afm_store::measure_store::HistoryReceipt,
        time: atomfast_core::raw::Timestamp,
        d: &mut Descriptor,
        m: &mut Page,
        p: &mut Page,
    ) -> Result<(), StorageError<F::Error>> {
        if !self.valid(store) {
            return Err(StorageError::Conflict);
        }
        let instance = self.instance;
        let dictionary = input.dictionary;
        store.prepare_attempt(
            self.generation,
            input,
            d,
            m,
            p,
            |b, k| b.instance == instance && k == dictionary,
            None,
            false,
            Some((receipt, time)),
        )?;
        self.generation = store.generation();
        Ok(())
    }
    pub(crate) fn append_measurement<F: Flash>(
        &mut self,
        store: &mut Store<'_, F>,
        input: crate::afm_store::measure_store::Measurement<'_>,
        d: &mut Descriptor,
        map: &mut Page,
        p: &mut Page,
        verify: impl FnOnce(&atomfast_core::measure_record::Binding, u64) -> bool,
    ) -> Result<u64, StorageError<F::Error>> {
        if !self.valid(store) {
            return Err(StorageError::Conflict);
        }
        let seq = store.append_measurement(self.generation, input, d, map, p, verify)?;
        self.generation = store.generation();
        Ok(seq)
    }
}

impl Directory<'_> {
    pub(crate) fn save_measure_step<F: Flash>(
        &mut self,
        store: &mut Store<'_, F>,
        candidate: crate::afm_store::measure_store::checkpoint::Checkpoint<'_>,
        attempt: Option<&atomfast_core::measurement::Attempt>,
        d: &mut Descriptor,
        m: &mut Page,
        p: &mut Page,
    ) -> Result<(), StorageError<F::Error>> {
        use crate::afm_store::measure_store::Measurement;
        if !self.valid(store) {
            return Err(StorageError::Conflict);
        }
        let (key, plan, held, _) = candidate.session.reservation();
        if candidate.plan.plan != plan || key.instance != self.instance {
            return Err(StorageError::Dependencies);
        }
        if let Some(a) = attempt {
            let input = Measurement {
                series: candidate.series,
                config: candidate.config,
                plan: candidate.plan,
                dictionary: key.dictionary_revision,
                attempt: a,
                segments: candidate.closed,
            };
            store.append_and_next(
                self.generation,
                input,
                d,
                m,
                p,
                |b, k| b.instance == key.instance && k == key.dictionary_revision,
                (held.primary != 0).then_some(candidate.session),
            )?;
        } else if held.primary != 0 {
            store.checkpoint_measurement(self.generation, candidate, d, m, p)?;
        } else {
            store.cancel_waiting(candidate, d, m, p)?;
        }
        self.generation = store.generation();
        Ok(())
    }
}

impl Directory<'_> {
    pub(crate) fn install_wall<F: Flash>(
        &mut self,
        store: &mut Store<'_, F>,
        boot: u64,
        next: crate::wall::Wall,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<(), StorageError<F::Error>> {
        if !self.valid(store) {
            return Err(StorageError::Conflict);
        }
        store.install_wall(self.generation, boot, next, d, p)?;
        self.generation = store.generation();
        Ok(())
    }
}

#[cfg(not(feature = "f1-local"))]
#[path = "outbox.rs"]
pub mod outbox;

impl Directory<'_> {
    #[cfg(not(feature = "f1-local"))]
    pub(crate) fn manifest_update<F: Flash, T>(
        &mut self,
        store: &mut Store<'_, F>,
        change: impl FnOnce(&mut Store<'_, F>, Binding) -> Result<T, StorageError<F::Error>>,
    ) -> Result<T, Failure<F::Error>> {
        if !self.valid(store) || self.next != PAGES {
            return Err(Failure::Mismatch);
        }
        let result = change(store, self.binding)?;
        self.generation = store.generation();
        Ok(result)
    }
}

impl Directory<'_> {
    #[cfg(not(feature = "f1-local"))]
    pub(crate) fn change_recipient<F: Flash>(
        &mut self,
        store: &mut Store<'_, F>,
        next: atomfast_core::pg::grant::Scope,
        grant: atomfast_core::pg::grant::Grant,
        live: impl FnOnce() -> Option<u64>,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<(), Failure<F::Error>> {
        let raw = Stream::Raw as usize;
        if !self.valid(store)
            || self.next != PAGES
            || self.index.remaining != 0
            || self.raw_unconfirmed() != 0
            || self
                .index
                .used
                .iter()
                .enumerate()
                .any(|(i, &n)| i != raw && n != 0)
        {
            return Err(Failure::Mismatch);
        }
        self.binding = store.change_recipient(self.binding, next, grant, live, d, p)?;
        self.generation = store.generation();
        self.recent = outbox::Recent::default();
        // Only witnessed raw rows were eligible. Their oldest member
        // becomes the oldest unconfirmed raw row on the same page.
        for page in self.index.pages.iter_mut() {
            page.order[raw] = page.order[CONFIRMED];
            page.oldest[raw] = page.oldest[CONFIRMED];
            page.oldest[CONFIRMED] = NONE;
            page.order[CONFIRMED] = 0;
            page.raw = [0; STATES];
            page.raw[bucket(State::Unknown)] = page.count[raw];
        }
        self.index.raw = [0; STATES];
        self.index.raw[bucket(State::Unknown)] = self.index.used[raw];
        Ok(())
    }
    #[cfg(not(feature = "f1-local"))]
    pub(crate) fn first_binding<F: Flash>(
        &mut self,
        store: &mut Store<'_, F>,
        grant: atomfast_core::pg::grant::Grant,
        live: impl FnOnce() -> Option<u64>,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<(), Failure<F::Error>> {
        if !self.valid(store) || self.next != PAGES {
            return Err(Failure::Mismatch);
        }
        self.binding = store.assign_primary(self.binding, grant, live, d, p)?;
        self.generation = store.generation();
        Ok(())
    }
    #[cfg(not(feature = "f1-local"))]
    pub(crate) fn grant_scope(&self, worker: u8) -> Option<atomfast_core::pg::grant::Scope> {
        let b = self.binding;
        if worker > 1 || b.target == [0; 24] || b.database_generation == 0 || b.revision == 0 {
            return None;
        }
        Some(atomfast_core::pg::grant::Scope {
            worker,
            instance: self.instance,
            target: b.target,
            generation: b.database_generation,
            revision: b.revision,
        })
    }
}

impl Directory<'_> {
    pub(crate) fn local_binding(&self) -> Binding {
        self.binding
    }
    #[cfg(not(feature = "f1-local"))]
    pub(crate) fn delivery_binding(&self) -> Option<Binding> {
        self.grant_scope(0)?;
        Some(self.binding)
    }
}

#[path = "afm_store/environment.rs"]
mod environment;
