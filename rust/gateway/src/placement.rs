//! ХР-06. Volatile summaries of AFM1 data pages only. A selection is a
//! proposal, never permission to erase before loss accounting is durable.
use atomfast_core::{afm::SLOTS, retention::Stream};

#[derive(Clone, Copy)]
pub struct Entry {
    pub stream: Stream,
    pub order: u64,
    pub confirmed: bool,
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
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct PageSummary {
    order: [u64; 4],
    oldest: [u8; 4],
    count: [u8; 3],
    free: u8,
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
            let group = if entry.confirmed { CONFIRMED } else { stream };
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
        })
    }
    pub fn replace(&mut self, page: u16, rows: [Option<Entry>; SLOTS]) -> Result<(), Error> {
        let p = self.pages.get_mut(page as usize).ok_or(Error::Page)?;
        let next = PageSummary::summarize(rows);
        if !p.ready {
            self.remaining -= 1
        }
        for i in 0..3 {
            self.used[i] = self.used[i] - u32::from(p.count[i]) + u32::from(next.count[i]);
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

/// Tied to one verified binding and root. Never reuse after an unrelated
/// publication, rebind, media replacement or indeterminate transaction.
pub struct Directory<'a> {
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
fn rows<F: Flash>(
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
            confirmed: s.state == State::Witnessed,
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
            && !store.staged()
            && !store.uncertain()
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
        if !self.valid(store) {
            return Err(Failure::Mismatch);
        }
        let choice = self.index.choose(Stream::Raw, targets)?;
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
        Ok(Reservation {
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
                correction: false,
            },
        };
        store.prepare_status(self.generation, self.binding, &[patch], d, buf)?;
        let meta = boot.raw(d, session, fields).ok_or(Failure::Mismatch)?;
        if !dependencies(
            &mut d[crate::registration::END..],
            self.displaced(),
            self.choice.reason,
        ) {
            return Err(Failure::Mismatch);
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
        let plan = self
            .stage_raw(store, pending.session, boot, fields, d, buf, dependencies)
            .map_err(PrepareError::Allocation)?;
        let order = plan.meta.registration_order;
        let prepared = Prepared::prepare(task, plan, verify).map_err(PrepareError::Sample)?;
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
        let receipt = self.prepared.persist(task, store, buf, verify)?;
        let mut next = r.current;
        next[r.choice.index] = Some(Entry {
            stream: Stream::Raw,
            order: self.order,
            confirmed: false,
        });
        // Same index and bounds as the checked reservation above.
        directory
            .index
            .replace(r.choice.page, next)
            .map_err(|_| raw_writer::Error::Location)?;
        directory.generation = store.generation();
        Ok(receipt)
    }
}
