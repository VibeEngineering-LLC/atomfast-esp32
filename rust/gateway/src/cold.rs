//! Cold AFM1 recovery. Keep one mounted writer throughout acquisition.
//! No erase, reformat or fallback to an empty volume on startup failure.
use crate::{
    afm_store::{status::Binding, Descriptor, Store},
    media::{Flash, Media},
    placement::{Directory, Failure, PageSummary, Reservation},
    registration::{self, Boot},
};
use atomfast_core::afm::{Format, Page, Slot};

// Only the immediately preceding change can be proved disjoint from
// a read window. Other readers still require the exact prefix generation.
struct Replacement {
    from: u64,
    to: u64,
    removed: u64,
    inserted: u64,
}
pub struct Journal<'a, F> {
    store: Store<'a, F>,
    directory: Directory<'a>,
    boot: Boot,
    source_count: u32,
    correction_cursor: usize,
    correction_end: usize,
    // Generation of the last change which can invalidate an existing
    // raw prefix. A new mount also changes the boot in the preview.
    prefix_generation: u64,
    replacement: Option<Replacement>,
    faults: preview::Faults,
    bench_last:Option<crate::placement::Choice>,
    bench_count:u32,
    ring_high:u64,
    recovery:(u64,u64),
    last_append: Option<(u64, u64, atomfast_core::raw::Timestamp)>,
}
impl<'a, F: Flash> Journal<'a, F> {
    /// The owner verifies all external dependencies and the original key,
    /// dictionary and source of every occupied slot. Call only after
    /// reconciling the previous boot's outstanding external obligations.
    pub fn open(
        media: &'a mut Media<F>,
        fmt: Format,
        instance: [u8; 24],
        binding: Binding,
        pages: &'a mut [PageSummary],
        d: &mut Descriptor,
        statuses: &mut Page,
        buf: &mut Page,
        verify: impl FnMut(&Descriptor) -> bool,
        mut check: impl FnMut(&Slot) -> bool,
    ) -> Result<Self, Failure<F::Error>> {
        Self::open_checked(
            media,
            fmt,
            instance,
            |_| Some(binding),
            pages,
            d,
            statuses,
            buf,
            None,
            verify,
            |slot, _| crate::placement::Admission::Checked(check(slot)),
        )
    }
    pub(crate) fn open_checked(
        media: &'a mut Media<F>,
        fmt: Format,
        instance: [u8; 24],
        resolve: impl FnOnce(&Descriptor) -> Option<Binding>,
        pages: &'a mut [PageSummary],
        d: &mut Descriptor,
        statuses: &mut Page,
        buf: &mut Page,
        delivery: Option<crate::afm_store::batch::BootBuffers<'_>>,
        mut verify: impl FnMut(&Descriptor) -> bool,
        check: impl FnMut(&Slot, crate::afm_store::status::Status) -> crate::placement::Admission,
    ) -> Result<Self, Failure<F::Error>> {
        let mut store = Store::mount(media, fmt, instance, buf, |root| {
            registration::read(root, instance).is_some() && verify(root)
        })?;
        let binding = resolve(store.active_descriptor(buf)?).ok_or(Failure::Mismatch)?;
        let mounted=store.generation();
        let (directory, boot, preboot) = Directory::recover(
            &mut store, binding, pages, d, statuses, buf, delivery, check,
        )?;
        Ok(Self {
            prefix_generation: store.generation(),
            replacement: None,
            correction_cursor: 0,
            correction_end: if crate::afm_store::clock_store::present(d) {
                usize::from(store.count()) * atomfast_core::afm::SLOTS
            } else {
                0
            },
            faults: Default::default(),
            bench_last:None,bench_count:0,ring_high:0,recovery:(mounted,preboot),
            last_append: None,
            store,
            directory,
            source_count: crate::catalog::source_count(d),
            boot,
        })
    }
    pub(crate) fn settings_media(&mut self) -> &mut Media<F> {
        self.store.settings_media()
    }
    pub(crate) fn instance(&self) -> [u8; 24] {
        self.store.instance()
    }
    /// An F1 opening event can register a detector before its first sample.
    pub fn source_room(&self) -> usize {
        crate::catalog::MAX.saturating_sub(self.source_count as usize)
    }
    pub(crate) fn wall(&self) -> crate::wall::Wall {
        self.store.wall
    }
    pub(crate) fn install_wall(
        &mut self,
        next: crate::wall::Wall,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<(), crate::afm_store::Error<F::Error>> {
        let prior = self.generation();
        self.directory
            .install_wall(&mut self.store, self.boot.number(), next, d, p)?;
        if self.generation() != prior {
            self.prefix_generation = self.generation()
        }
        Ok(())
    }
    pub(crate) fn wall_log(
        &mut self,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<(), crate::afm_store::Error<F::Error>> {
        d.copy_from_slice(self.store.active_descriptor(p)?);
        self.store.check_wall(d, p)
    }
    pub(crate) fn observer_base(&self, admitted:u64, boot:u64)->Option<u64> {
        let (mounted,preboot)=self.recovery;
        (mounted==admitted && self.boot()==boot && preboot.checked_add(1)==Some(self.generation()) && self.store.settled()).then_some(preboot)
    }
    pub fn boot(&self) -> u64 {
        self.boot.number()
    }
    pub fn generation(&self) -> u64 {
        self.store.generation()
    }
    #[cfg(feature = "f1")]
    pub(crate) fn registered_page(&mut self, d: &mut Descriptor, p: &mut Page) -> Option<u64> {
        let head = registration::check_lineage(&mut self.store, d, p).ok()?;
        self.store.active_descriptor(p).ok()?;
        (head.boot == self.boot() && p[64..] == d[..]).then_some(head.boot)
    }
    pub fn reserve_raw(
        &mut self,
        targets: [u32; 3],
        d: &mut Descriptor,
        statuses: &mut Page,
        buf: &mut Page,
    ) -> Result<Reservation, Failure<F::Error>> {
        self.directory
            .reserve_raw(&mut self.store, targets, d, statuses, buf)
    }
}

use crate::{
    placement::{PrepareError, Reason},
    radio_task::{Driver, Task},
    raw_writer::{self, Plan, Receipt},
};
use atomfast_core::ledger::Reading;
#[derive(Debug, PartialEq)]
pub enum AppendError<E> {
    Prepare(PrepareError<E>),
    Publish(raw_writer::Error<E>),
}
impl<F: Flash> Journal<'_, F> {
    /// Attach dependencies under the same root as the proposed slot.
    /// A failed publication does not release the handoff. After ambiguous
    /// I/O reconcile the persistent key before resuming the writer.
    pub fn append_raw<D: Driver>(
        &mut self,
        place: &Reservation,
        task: &mut Task<D>,
        fields: registration::Raw,
        d: &mut Descriptor,
        buf: &mut Page,
        dependencies: impl FnOnce(&mut [u8], Option<&Slot>, Reason) -> bool,
        verify: impl FnOnce(&Plan<'_>, &Reading, Option<&Reading>) -> bool,
        durable: impl FnOnce(&Descriptor) -> bool,
    ) -> Result<Receipt, AppendError<F::Error>> {
        self.append_joint(
            place,
            task,
            fields,
            d,
            buf,
            dependencies,
            verify,
            durable,
            None,
            None,
        )
    }
    pub(crate) fn append_joint<D: Driver>(
        &mut self,
        place: &Reservation,
        task: &mut Task<D>,
        fields: registration::Raw,
        d: &mut Descriptor,
        buf: &mut Page,
        dependencies: impl FnOnce(&mut [u8], Option<&Slot>, Reason) -> bool,
        verify: impl FnOnce(&Plan<'_>, &Reading, Option<&Reading>) -> bool,
        durable: impl FnOnce(&Descriptor) -> bool,
        joint: Option<crate::afm_store::measure_store::Joint<'_>>,
        scratch: Option<&mut Page>,
    ) -> Result<Receipt, AppendError<F::Error>> {
        let mut added = None;
        let write = place
            .prepare_joint(
                &mut self.store,
                task,
                &self.boot,
                fields,
                d,
                buf,
                dependencies,
                |plan, reading, old| {
                    added = Some((plan.meta.seq, reading.at_us, plan.meta.timestamp));
                    verify(plan, reading, old)
                },
                joint,
            )
            .map_err(AppendError::Prepare)?;
        let receipt = write
            .persist_observed(&mut self.directory, task, &mut self.store, buf, durable, scratch)
            .map_err(AppendError::Publish)?;
        self.bench_last=Some(place.choice());
        self.last_append = added;
        if place.displaced().is_some() || self.last_append.is_none() {
            let from = self.prefix_generation;
            self.prefix_generation = self.generation();
            self.replacement = place
                .displaced()
                .zip(added)
                .and_then(|(slot, (inserted, _, _))| {
                    let old = atomfast_core::raw::decode(slot).ok()?.meta;
                    (old.instance == self.instance() && old.stream == 1 && old.seq < inserted)
                        .then_some(Replacement {
                            from,
                            to: self.prefix_generation,
                            removed: old.seq,
                            inserted,
                        })
                });
        }
        self.source_count = crate::catalog::source_count(d);
        Ok(receipt)
    }
}

impl<F: Flash> Journal<'_, F> {
    pub fn save_clock(
        &mut self,
        e: crate::afm_store::clock_store::Evidence,
        proven: (crate::clock::Boundary, u64),
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<u32, crate::afm_store::Error<F::Error>> {
        let idx = self
            .directory
            .save_clock(&mut self.store, e, proven, d, p)?;
        #[cfg(feature = "f1-local")]
        { self.prefix_generation = self.generation(); }
        self.correction_cursor = 0;
        self.correction_end = usize::from(self.store.count()) * atomfast_core::afm::SLOTS;
        Ok(idx)
    }
}

impl<F: Flash> Journal<'_, F> {
    /// At most one new version, only in free space. Pending originals remain
    /// immutable. A fresh mount or a new clock restarts the bounded pass.
    #[inline(never)]
    pub fn refine_step(
        &mut self,
        targets: [u32; 3],
        d: &mut Descriptor,
        map: &mut Page,
        p: &mut Page,
    ) -> Result<Option<Slot>, Failure<F::Error>> {
        if self.correction_cursor >= self.correction_end || targets[0] == 0 || !self.settled() {
            return Ok(None);
        }
        let Some((pos, original)) = self.directory.correction_candidate(
            &mut self.store,
            &mut self.correction_cursor,
            d,
            map,
            p,
        )?
        else {
            return Ok(None);
        };
        let raw = atomfast_core::raw::decode(&original).map_err(|_| Failure::Mismatch)?;
        if raw.meta.version != 1
            || !registration::is_raw_stream(raw.meta.stream)
            || raw.meta.timestamp != atomfast_core::raw::Timestamp::Unknown
        {
            return Ok(None);
        }
        let Some(clock) = self.store.unique_clock(&raw, d, p)? else {
            return Ok(None);
        };
        let place = self.reserve_raw(targets, d, map, p)?;
        if place.choice().reason != Reason::Free {
            self.correction_cursor = self.correction_end;
            return Ok(None);
        }
        let instance = self.instance();
        let boot = self.boot();
        self.refine_raw(
            &place,
            pos,
            &original,
            clock,
            d,
            p,
            |_, slot, old, reason| {
                old.is_none()
                    && reason == Reason::Free
                    && slot[40..72] == original[40..72]
                    && slot[93..] == original[93..]
            },
            |root| {
                registration::read(root, instance).is_some_and(|head| {
                    head.boot == boot && registration::covers(root, head, &original)
                })
            },
        )
        .map(Some)
    }
    /// The caller supplies the original physical position and its complete
    /// image. Account for any eviction and the new delivery group together.
    pub fn refine_raw(
        &mut self,
        place: &Reservation,
        position: usize,
        original: &Slot,
        clock: u32,
        d: &mut Descriptor,
        buf: &mut Page,
        dependencies: impl FnOnce(&mut [u8], &Slot, Option<&Slot>, Reason) -> bool,
        verify: impl FnOnce(&Descriptor) -> bool,
    ) -> Result<Slot, Failure<F::Error>> {
        let updated = self.directory.refine(
            &mut self.store,
            place,
            position,
            original,
            clock,
            d,
            buf,
            dependencies,
            verify,
        )?;
        self.prefix_generation = self.generation();
        Ok(updated)
    }
}

impl<F: Flash> Journal<'_, F> {
    pub fn append_event<V: FnOnce(&Slot, u64) -> bool>(
        &mut self,
        e: crate::afm_store::events::Event<'_>,
        d: &mut Descriptor,
        map: &mut Page,
        p: &mut Page,
        verify: V,
    ) -> Result<Slot, crate::afm_store::Error<F::Error>> {
        self.directory
            .append_event(&mut self.store, e, d, map, p, verify)
    }
}

impl<F: Flash> Journal<'_, F> {
    pub(crate) fn begin_reading_gap(
        &mut self,
        pending: crate::radio_task::Pending,
        revision: u64,
        config: u64,
        d: &mut Descriptor,
        map: &mut Page,
        p: &mut Page,
    ) -> Result<(), crate::afm_store::Error<F::Error>> {
        #[cfg(feature = "f1-local")]
        let prior = self.generation();
        self.directory.record_ingress(
            &mut self.store,
            pending,
            true,
            revision,
            config,
            d,
            map,
            p,
        )?;
        #[cfg(feature = "f1-local")]
        if self.generation() != prior {
            self.prefix_generation = self.generation();
            self.source_count = crate::catalog::source_count(d);
        }
        Ok(())
    }
    /// The application only records return of reception after raw readback.
    pub(crate) fn finish_reading(
        &mut self,
        pending: crate::radio_task::Pending,
        revision: u64,
        config: u64,
        d: &mut Descriptor,
        map: &mut Page,
        p: &mut Page,
    ) -> Result<(), crate::afm_store::Error<F::Error>> {
        use crate::afm_store::Error;
        let Some((_, at, _)) = self.last_append else {
            return Err(Error::Conflict);
        };
        #[cfg(feature = "f1-local")]
        let prior = self.generation();
        if at != pending.at_us
            || !self.directory.record_ingress(
                &mut self.store,
                pending,
                false,
                revision,
                config,
                d,
                map,
                p,
            )?
        {
            return Err(Error::Conflict);
        }
        #[cfg(feature = "f1-local")]
        if self.generation() != prior {
            self.prefix_generation = self.generation();
            self.source_count = crate::catalog::source_count(d);
        }
        Ok(())
    }
    /// Consume a diagnostic, or leave an accepted reading pending for append_raw.
    pub(crate) fn log_pending<D: Driver>(
        &mut self,
        task: &Task<D>,
        ticket: u64,
        revision: u64,
        config: u64,
        d: &mut Descriptor,
        map: &mut Page,
        p: &mut Page,
    ) -> Result<bool, crate::afm_store::Error<F::Error>> {
        use crate::afm_store::Error;
        let pending = task
            .pending()
            .filter(|v| v.ticket == ticket)
            .ok_or(Error::Conflict)?;
        #[cfg(feature = "f1-local")]
        let prior = self.generation();
        let reading = self.directory.record_ingress(
            &mut self.store,
            pending,
            false,
            revision,
            config,
            d,
            map,
            p,
        )?;
        if let Some(backlog) = pending.coverage_fault() {
            self.faults.mark(pending.at_us, backlog);
        }
        #[cfg(feature = "f1-local")]
        if self.generation() != prior {
            self.prefix_generation = self.generation();
            self.source_count = crate::catalog::source_count(d);
        }
        Ok(reading)
    }
    pub fn record_ingress<D: Driver>(
        &mut self,
        task: &mut Task<D>,
        ticket: u64,
        revision: u64,
        config: u64,
        d: &mut Descriptor,
        map: &mut Page,
        p: &mut Page,
    ) -> Result<bool, crate::afm_store::Error<F::Error>> {
        use crate::afm_store::Error;
        let reading = self.log_pending(task, ticket, revision, config, d, map, p)?;
        if !reading && !task.acknowledge(ticket) {
            return Err(Error::Conflict);
        }
        Ok(reading)
    }
}

impl<F: Flash> Journal<'_, F> {
    pub(crate) fn local_revision(
        &mut self,
        request: crate::catalog::Source,
        event: u64,
        d: &mut Descriptor,
        buf: &mut Page,
    ) -> Result<u64, crate::afm_store::Error<F::Error>> {
        self.store.local_revision(request, event, d, buf)
    }
}

impl<F: Flash> Journal<'_, F> {
    pub(crate) fn instrument(
        &mut self,
        device: u64,
        config: u64,
        p: &mut Page,
    ) -> Result<(u64, u64), crate::afm_store::Error<F::Error>> {
        self.store.instrument(device, config, p)
    }
}

impl<F: Flash> Journal<'_, F> {
    pub(crate) fn loss_block<'p>(
        &mut self,
        index: usize,
        d: &mut Descriptor,
        p: &'p mut Page,
    ) -> Result<
        Option<(
            crate::afm_store::loss_store::Totals,
            impl ExactSizeIterator<Item = atomfast_core::loss::Interval> + 'p,
        )>,
        crate::afm_store::Error<F::Error>,
    > {
        self.store.loss_block(index, d, p)
    }
    pub(crate) fn loss_totals(
        &mut self,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Option<crate::afm_store::loss_store::Totals> {
        self.store.loss_totals(d, p).ok()
    }
    #[cfg(not(feature = "f1-local"))]
    pub(crate) fn raw_states(&self) -> [u32; 7] {
        self.directory.raw_states()
    }
    #[cfg(not(feature = "f1-local"))]
    pub(crate) fn raw_unconfirmed(&self) -> u32 {
        self.directory.raw_unconfirmed()
    }
    #[cfg(not(feature = "f1-local"))]
    pub(crate) fn loss_pending(&mut self, d: &mut Descriptor, p: &mut Page) -> bool {
        // A read error must reach normal preparation and storage reporting.
        self.store
            .loss_debt(d, p)
            .map_or(true, |debt| debt.pending != 0)
    }
    #[cfg(not(feature = "f1-local"))]
    pub(crate) fn raw_pending(&self) -> bool {
        self.directory.raw_pending()
    }
    pub(crate) fn local_records(&self) -> u32 {
        self.directory.local_records()
    }
    pub(crate) fn settled(&self) -> bool {
        self.store.settled()
    }
}

impl<F: Flash> Journal<'_, F> {
    pub fn append_measurement(
        &mut self,
        input: crate::afm_store::measure_store::Measurement<'_>,
        d: &mut Descriptor,
        map: &mut Page,
        p: &mut Page,
        verify: impl FnOnce(&atomfast_core::measure_record::Binding, u64) -> bool,
    ) -> Result<u64, crate::afm_store::Error<F::Error>> {
        self.directory
            .append_measurement(&mut self.store, input, d, map, p, verify)
    }
}

impl<F: Flash> Journal<'_, F> {
    /// Publish a candidate from Session::start/apply. For a closing step
    /// provide every segment of the finished attempt, including this step.
    pub fn save_measure_step(
        &mut self,
        candidate: crate::afm_store::measure_store::checkpoint::Checkpoint<'_>,
        attempt: Option<&atomfast_core::measurement::Attempt>,
        d: &mut Descriptor,
        m: &mut Page,
        p: &mut Page,
    ) -> Result<(), crate::afm_store::Error<F::Error>> {
        self.directory
            .save_measure_step(&mut self.store, candidate, attempt, d, m, p)
    }
}

impl<F: Flash> Journal<'_, F> {
    pub(crate) fn new_series(
        &mut self,
        dict: u64,
        plan: atomfast_core::measurement::Plan,
        d: &mut Descriptor,
        m: &mut Page,
        p: &mut Page,
    ) -> Result<
        (
            u64,
            atomfast_core::measure_plan::SavedPlan,
            crate::measure_space::Group,
            u32,
        ),
        crate::afm_store::Error<F::Error>,
    > {
        self.store.new_series(dict, plan, d, m, p)
    }
}

impl<F: Flash> Journal<'_, F> {
    pub(crate) fn anchors(
        &mut self,
        d: &mut Descriptor,
        m: &mut Page,
        p: &mut Page,
    ) -> Result<(), crate::afm_store::Error<F::Error>> {
        self.store.read_anchors(d, m, p)
    }
    pub(crate) fn history_for_series(
        &mut self,
        id: u64,
        d: &mut Descriptor,
        m: &mut Page,
        p: &mut Page,
    ) -> Result<Option<atomfast_core::history_plan::HistoryPlan>, crate::afm_store::Error<F::Error>>
    {
        self.store.history_for_series(id, d, m, p)
    }
    pub(crate) fn history(
        &mut self,
        walk: &mut crate::afm_store::measure_store::history::Walk,
        index: &mut [u8],
        d: &mut Descriptor,
        m: &mut Page,
        p: &mut Page,
        emit: impl FnMut(crate::afm_store::measure_store::history::Item<'_>) -> bool,
    ) -> Result<
        Option<crate::afm_store::measure_store::history::Summary>,
        crate::afm_store::Error<F::Error>,
    > {
        self.store.walk_items(walk, index, d, m, p, emit)
    }
}

#[path = "journal_preview.rs"]
pub mod preview;

#[path = "csv_proof.rs"]
pub(crate) mod csv_proof;

#[path = "gap_report.rs"]
mod gap_report;

#[path = "readings.rs"]
pub mod readings;
#[cfg(feature = "f1-local")]
#[path = "history.rs"]
pub mod history;
#[cfg(feature = "f1-local")]
#[path = "history_cut.rs"]
pub mod history_cut;

#[cfg(not(feature = "f1-local"))]
#[path = "dispatch.rs"]
pub mod dispatch;

impl<F: Flash> Journal<'_, F> {
    pub(crate) fn environment_row(
        &mut self,
        index: u32,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<crate::catalog::environment::Environment, Failure<F::Error>> {
        self.store
            .environment_dictionary(d, p)?
            .get(index)
            .ok_or(Failure::Mismatch)
    }

    /// Compute the candidate on scratch only. The directory independently
    /// rechecks the published row and numbers before changing the root.
    pub(crate) fn append_environment(
        &mut self,
        index: u32,
        read_us: u64,
        event: &crate::poll::turn::Event,
        attempted: &mut Option<Slot>,
        targets: [u32; 3],
        d: &mut Descriptor,
        map: &mut Page,
        p: &mut Page,
    ) -> Result<(u32, u64, u64), Failure<F::Error>> {
        use crate::afm_store::Error;
        let mut ctx = self.store.resolve_environment(index, d, p)?;
        ctx.boot = self.boot();
        ctx.read_us = read_us;
        let stream = ctx.source.stream;
        (ctx.seq, ctx.registration_order) = self
            .boot
            .register_environment(d, stream)
            .ok_or(Error::Exhausted)?;
        let body = attempted
            .insert(crate::poll::record::encode(event, &ctx).map_err(|_| Error::Dependencies)?);
        let choice = self.directory.append_environment(
            &mut self.store,
            &self.boot,
            body,
            targets,
            |_, _| Some(ctx),
            d,
            map,
            p,
        )?;
        if choice.reason != Reason::Free {
            // A displaced raw row can invalidate an existing read window.
            self.prefix_generation = self.generation();
            self.replacement = None;
        }
        *attempted = None;
        Ok((stream, ctx.seq, ctx.registration_order))
    }
}

pub(crate) enum RingGate {Free, Blocked, Archived(Slot)}
impl RingGate {
    pub(crate) fn matches(&self, place:&Reservation)->bool {
        match (self,place.displaced(),place.choice().reason) {
            (Self::Free,None,Reason::Free)=>true,
            (Self::Archived(expected),Some(actual),Reason::Own)=>expected==actual,
            _=>false,
        }
    }
}
impl<F:Flash> Journal<'_,F> {
    // Stream 1 is a dense prefix until the first wrap. Each replacement
    // then reuses the oldest physical position, never a cursor stored in RAM.
    const CAP: u64 = crate::afm_store::status::SLOTS as u64;
    fn ring_seq(high:u64, pos:u64)->Option<u64>{
        if pos >= Self::CAP || pos >= high {return None;}
        let age=((high-1)%Self::CAP + Self::CAP - pos)%Self::CAP;
        high.checked_sub(age)
    }
    fn oldest(&mut self, page:&mut Page)->Result<Slot, &'static str>{
        let high=self.ring_high;
        let pos=high.saturating_sub(Self::CAP)%Self::CAP;
        let slots=atomfast_core::afm::SLOTS as u64;
        self.store.read_page((pos/slots) as u16,page).map_err(|_|"archive read")?;
        let slot=page[64..].as_chunks::<192>().0[(pos%slots) as usize];
        let row=atomfast_core::raw::decode(&slot).map_err(|_|"archive decode")?;
        let m=row.meta;
        if m.instance!=self.instance() || m.stream!=1 || m.version!=1 || m.boot>self.boot()
            || m.seq!=high.saturating_sub(Self::CAP)+1 || row.sample().is_none() {
            return Err("archive identity")
        }
        Ok(slot)
    }
    fn request_oldest(&mut self,page:&mut Page)->Result<(), &'static str>{
        if self.ring_high>=Self::CAP-1 {
            crate::ring_ack::request(&self.oldest(page)?);
        }
        Ok(())
    }
    pub(crate) fn ring_gate(&mut self,page:&mut Page)->Result<RingGate,&'static str>{
        if self.ring_high<Self::CAP {return Ok(RingGate::Free);}
        let old=self.oldest(page)?;
        Ok(if crate::ring_ack::permit(&old) {RingGate::Archived(old)} else {RingGate::Blocked})
    }
    pub(crate) fn bench_history(&mut self,page:&mut Page,bound:bool)->Result<(), &'static str>{
        use crate::idf_f1_start::report;
        crate::ring_ack::start(self.boot());
        let instance=self.instance();
        let high=registration::last(self.store.active_descriptor(page).map_err(|_|"history root")?,instance,1)
            .ok_or("history sequence")?;
        let mut n=0u64;
        #[cfg(feature="f1-local")]
        let mut head = {
            self.store.history_head = None;
            history::VerifiedHead::empty(self.store.count().saturating_sub(1))
        };
        for id in 0..self.store.count() {
            self.store.read_page(id,page).map_err(|_|"history read")?;
            for (index,slot) in page[64..].as_chunks::<192>().0.iter().enumerate() {
                let pos=u64::from(id)*atomfast_core::afm::SLOTS as u64 + index as u64;
                if slot[24]!=1 {continue;}
                let row=atomfast_core::raw::decode(slot).map_err(|_|"history decode")?;
                let m=row.meta;
                n+=1;
                if !bound || m.stream!=1 || m.instance!=self.instance() || m.boot>=self.boot() || Some(m.seq)!=Self::ring_seq(high,pos) || m.version!=1 || row.sample().is_none() {return Err("history identity");}
                #[cfg(feature="f1-local")]
                head.observe(id,n,m.version,m.registration_order);
                // Keep boot UART output independent of the number of verified records.
            }
        }
        if n!=high.min(Self::CAP) {return Err("history count");}
        self.ring_high=high;
        #[cfg(feature="f1-local")]
        if high < Self::CAP-1 && head.sealed == self.store.count().saturating_sub(1) {
            // The final page may already be full and never receive another
            // append. A zero-length verified prefix also covers a new journal.
            if let Some(id) = self.store.count().checked_sub(1) {
                head.completed(id,self.store.count(),page,self.instance(),self.boot());
            }
            self.store.history_head = Some(head);
        }
        self.request_oldest(page)?;
        report(format_args!("HISTORY count={n}"));
        Ok(())
    }
    pub(crate) fn bench_commit(&mut self,page:&mut Page,ticket:u64,expected:[u8;13])->Option<()>{
        use crate::idf_f1_start::{report,Hex};
        let choice=self.bench_last.take()?;
        let (seq,at,_)=self.last_append?;
        self.store.read_page(choice.page,page).ok()?;
        let row=atomfast_core::raw::decode(page[64..].as_chunks::<192>().0.get(choice.index)?).ok()?;
        let m=row.meta;
        if m.stream!=1 || m.instance!=self.instance() || m.boot!=self.boot() || m.seq!=seq || row.mono_us!=at || row.raw!=expected || row.sample().is_none() {return None;}
        self.bench_count=self.bench_count.checked_add(1)?;
        self.ring_high=seq;
        if seq>=Self::CAP-1 {
            #[cfg(feature="f1-local")]
            { self.store.history_head=None; }
        }
        #[cfg(feature="f1-local")]
        if choice.reason == crate::placement::Reason::Free && self.store.settled() {
            let (count,instance,boot) = (self.store.count(),self.instance(),self.boot());
            if let Some(head) = self.store.history_head.as_mut() {
                head.completed(choice.page,count,page,instance,boot);
            }
        }
        report(format_args!("COMMIT ticket={ticket} boot={} seq={} order={} count={} raw={}",m.boot,m.seq,m.registration_order,self.bench_count,Hex(row.raw)));
        // Last operation: reading the next archive candidate overwrites page.
        self.request_oldest(page).ok()?;
        Some(())
    }
}
