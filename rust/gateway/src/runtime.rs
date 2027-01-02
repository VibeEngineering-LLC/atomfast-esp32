//! Serialized BLE and settings owner. A settings transaction may run only
//! between journal handoffs. Keep page and settings scratch outside the stack.
use crate::{
    discovery::{Context, Failure, Gateway, Reply, Scanner, Step},
    media::{Flash, Media},
    radio_task::{Action, Driver, Task},
    settings::{self, Active},
};
use atomfast_core::afm::Page;

pub mod environment;

#[path = "measure_live.rs"]
mod live;
pub use live::{MeasureError, MeasureState};
pub struct Owner<D, S, F> {
    gateway: Gateway<D, S>,
    media: Media<F>,
    active: Option<Active>,
    started: bool,
}
#[derive(Debug, PartialEq)]
pub enum Error<D, F> {
    RecoveryRequired,
    Link(Failure<D>),
    Settings(settings::Error<F>),
}
#[derive(Debug, PartialEq)]
#[must_use]
pub enum Event {
    Link(Step),
    Bound(u64),
    Forgotten,
    NeedsInitialSettings,
}
pub enum Buffer<'a> {
    /// A verified complete factory record, with a reserved zero BLE prefix.
    Initial(&'a mut [u8]),
    /// Scratch only. Never initialize erased settings from this buffer.
    Scratch(&'a mut [u8]),
}
impl<D: Driver, S: Scanner, F: Flash> Owner<D, S, F> {
    /// Called once immediately after verified restore and before radio start.
    pub fn attach(
        mut gateway: Gateway<D, S>,
        media: Media<F>,
        active: Option<Active>,
    ) -> Option<Self> {
        let radio = gateway.radio()?;
        if !radio.scan_allowed()
            || radio.committed_peer() != active.and_then(|a| a.peer)
            || radio.selection()
                != active.map_or(
                    crate::config::Selection {
                        revision: 0,
                        device: None,
                    },
                    |a| a.selection,
                )
        {
            return None;
        }
        Some(Self {
            gateway,
            media,
            active,
            started: false,
        })
    }
    /// Open once, before any link attempt. Do not enable acquisition if
    /// recovery or a required catalog check fails.
    pub fn open<'a>(
        &'a mut self,
        fmt: atomfast_core::afm::Format,
        instance: [u8; 24],
        binding: crate::afm_store::status::Binding,
        pages: &'a mut [crate::placement::PageSummary],
        d: &mut crate::afm_store::Descriptor,
        statuses: &mut Page,
        page: &mut Page,
        verify: impl FnMut(&crate::afm_store::Descriptor) -> bool,
        mut check: impl FnMut(&atomfast_core::afm::Slot) -> bool,
    ) -> Result<Running<'a, D, S, F>, crate::placement::Failure<F::Error>> {
        self.open_checked(
            fmt,
            instance,
            |_| Some(binding),
            pages,
            d,
            statuses,
            page,
            None,
            verify,
            |slot, _| crate::placement::Admission::Checked(check(slot)),
        )
    }
    pub fn installed(
        &mut self,
        page: &mut Page,
    ) -> Result<crate::volume::Volume, crate::afm_store::Error<F::Error>> {
        crate::volume::Volume::load(&mut self.media, page)
    }
    /// Explicit first-install API. This is never called as an open fallback.
    pub fn install(
        &mut self,
        volume: crate::volume::Volume,
        d: &mut crate::afm_store::Descriptor,
        page: &mut Page,
    ) -> Result<(), crate::afm_store::Error<F::Error>> {
        if self.started || self.active.is_some() {
            return Err(crate::afm_store::Error::Conflict);
        }
        volume.prepare(&mut self.media, d, page)
    }
    pub fn resume_install(
        &mut self,
        board: [u8; 6],
        d: &mut crate::afm_store::Descriptor,
        page: &mut Page,
    ) -> Result<crate::volume::Volume, crate::afm_store::Error<F::Error>> {
        if self.started || self.active.is_some() {
            return Err(crate::afm_store::Error::Conflict);
        }
        crate::volume::Volume::resume_install(&mut self.media, board, d, page)
    }
    /// Local startup refuses foreign streams, unrecovered attempts and
    /// references to a settings generation that is no longer available.
    pub fn open_local<'a>(
        &'a mut self,
        volume: crate::volume::Volume,
        pages: &'a mut [crate::placement::PageSummary],
        d: &mut crate::afm_store::Descriptor,
        statuses: &mut Page,
        page: &mut Page,
    ) -> Result<Running<'a, D, S, F>, crate::placement::Failure<F::Error>> {
        self.open_local_with_delivery(volume, pages, d, statuses, page, None)
    }
    pub fn open_local_with_delivery<'a>(
        &'a mut self,
        volume: crate::volume::Volume,
        pages: &'a mut [crate::placement::PageSummary],
        d: &mut crate::afm_store::Descriptor,
        statuses: &mut Page,
        page: &mut Page,
        delivery: Option<crate::afm_store::batch::BootBuffers<'_>>,
    ) -> Result<Running<'a, D, S, F>, crate::placement::Failure<F::Error>> {
        #[cfg(feature = "f1-local")]
        if delivery.is_some()
            || volume.binding.target != [0; 24]
            || volume.binding.database_generation != 0
        {
            return Err(crate::placement::Failure::Mismatch);
        }
        let recover = delivery.is_some();
        use crate::afm_store::{batch, status};
        if crate::volume::Volume::load(&mut self.media, page)? != volume {
            return Err(crate::placement::Failure::Mismatch);
        }
        let config = self.active.map_or(0, |v| v.generation);
        self.open_checked(
            crate::volume::FORMAT,
            volume.instance,
            |root| volume.effective(root),
            pages,
            d,
            statuses,
            page,
            delivery,
            |root| {
                #[cfg(feature = "f1-local")]
                if root[4] != 1 {
                    return false;
                }
                volume.effective(root).is_some()
                    && (recover || root[status::SIZE..batch::END].iter().all(|&b| b == 0))
            },
            |slot, state| {
                use crate::placement::Admission;
                #[cfg(feature = "f1-local")]
                if state.state == status::State::Sending {
                    return Admission::Checked(false);
                }
                if slot[24] == 3 {
                    return Admission::LocalEnvironment(config);
                }
                let allowed = ((recover && state.state == status::State::Sending)
                    || matches!(
                        state.state,
                        status::State::Ready
                            | status::State::Stored
                            | status::State::Witnessed
                            | status::State::Unknown
                            | status::State::Conflict
                    ))
                    && state.internal
                    && !state.card
                    && atomfast_core::raw::decode(slot).is_ok_and(|raw| {
                        raw.meta.instance == volume.instance
                            && crate::registration::is_raw_stream(raw.meta.stream)
                            && raw.meta.config_revision <= config
                    });
                Admission::Checked(allowed)
            },
        )
    }
    pub(crate) fn open_checked<'a>(
        &'a mut self,
        fmt: atomfast_core::afm::Format,
        instance: [u8; 24],
        resolve: impl FnOnce(&crate::afm_store::Descriptor) -> Option<crate::afm_store::status::Binding>,
        pages: &'a mut [crate::placement::PageSummary],
        d: &mut crate::afm_store::Descriptor,
        statuses: &mut Page,
        page: &mut Page,
        delivery: Option<crate::afm_store::batch::BootBuffers<'_>>,
        verify: impl FnMut(&crate::afm_store::Descriptor) -> bool,
        check: impl FnMut(
            &atomfast_core::afm::Slot,
            crate::afm_store::status::Status,
        ) -> crate::placement::Admission,
    ) -> Result<Running<'a, D, S, F>, crate::placement::Failure<F::Error>> {
        if self.started || !self.gateway.radio().is_some_and(|task| task.scan_allowed()) {
            return Err(crate::placement::Failure::Mismatch);
        }
        let journal = crate::cold::Journal::open_checked(
            &mut self.media,
            fmt,
            instance,
            resolve,
            pages,
            d,
            statuses,
            page,
            delivery,
            verify,
            check,
        )?;
        self.started = true;
        Ok(Running {
            gateway: &mut self.gateway,
            active: &mut self.active,
            journal,
            live: None,
            trail: None,
            #[cfg(not(feature = "f1-local"))]
            pg: Default::default(),
            resolved: None,
            identity: None,
            environment: environment::State::Unclaimed,
        })
    }
}
pub struct Running<'a, D, S, F> {
    gateway: &'a mut Gateway<D, S>,
    active: &'a mut Option<Active>,
    #[cfg(not(feature = "f1-local"))]
    pub(crate) pg: crate::pg_control::Control,
    pub(crate) journal: crate::cold::Journal<'a, F>,
    live: Option<live::Live>,
    trail: Option<&'a mut [atomfast_core::measurement::Segment]>,
    identity: Option<(Active, u64, u64)>,
    resolved: Option<(crate::catalog::Source, u64, u64)>,
    environment: environment::State,
}
impl<'a, D: Driver, S: Scanner, F: Flash> Running<'a, D, S, F> {
    pub(crate) fn wall(&self) -> crate::wall::Wall {
        self.journal.wall()
    }
    pub(crate) fn install_wall(
        &mut self,
        next: crate::wall::Wall,
        d: &mut crate::afm_store::Descriptor,
        p: &mut Page,
    ) -> Result<(), crate::afm_store::Error<F::Error>> {
        self.journal.install_wall(next, d, p)
    }
    pub(crate) fn wall_log(
        &mut self,
        d: &mut crate::afm_store::Descriptor,
        p: &mut Page,
    ) -> Result<(), crate::afm_store::Error<F::Error>> {
        self.journal.wall_log(d, p)
    }
    pub fn boot(&self) -> u64 {
        self.journal.boot()
    }
    pub fn active(&self) -> Option<Active> {
        *self.active
    }
    pub fn bench_history(&mut self,page:&mut Page)->Result<(), &'static str> {
        // Forget advances the saved revision and leaves prior rows intact.
        // The mount already checked each row against the volume and config.
        let bound = self.active().is_some_and(|a| {
            a.selection.device == a.peer.map(crate::gatt::Peer::device)
                && (a.peer.is_some() || a.selection.revision > 0)
        });
        self.journal.bench_history(page, bound)
    }
    pub fn bench(&mut self, _now: u64, _stage: &mut u8) -> Result<(), &'static str> {
        crate::ring_ack::poll();
        Ok(())
    }
    pub fn source_room(&self) -> usize {
        self.journal.source_room()
    }
    pub fn post(&mut self, now: u64, path: &str, body: &[u8], ctx: Context) -> Reply {
        if ctx.csrf_verified
            && self.source_room() == 0
            && matches!(
                path,
                "/api/ble/manual" | "/api/ble/select" | "/api/ble/rescan" | "/api/ble/forget"
            )
        {
            return Reply::error(409, "catalog_full");
        }
        self.gateway.post(
            now,
            path,
            body,
            Context {
                measuring: ctx.measuring || self.measuring(),
                ..ctx
            },
        )
    }
    pub(crate) fn ble_snapshot(&self, now: u64) -> Option<crate::http::Ble> {
        self.gateway.snapshot(now)
    }
    pub fn candidates(&self, now: u64, dst: &mut [u8]) -> Option<usize> {
        self.gateway.render_candidates(now, dst)
    }
    pub fn turn(
        &mut self,
        now: u64,
        buf: Buffer<'_>,
        page: &mut Page,
    ) -> Result<Event, Error<D::Error, F::Error>> {
        if self.environment == environment::State::Stopped {
            return Err(Error::RecoveryRequired);
        }
        advance(
            self.gateway,
            self.journal.settings_media(),
            self.active,
            now,
            buf,
            page,
        )
    }
    pub fn handoff(
        &mut self,
        ticket: u64,
    ) -> Option<(&mut Task<D>, &mut crate::cold::Journal<'a, F>)> {
        if self.environment == environment::State::Stopped {
            return None;
        }
        let task = self.gateway.radio()?;
        (task.pending()?.ticket == ticket).then_some((task, &mut self.journal))
    }
}
fn advance<D: Driver, S: Scanner, F: Flash>(
    gateway: &mut Gateway<D, S>,
    media: &mut Media<F>,
    active: &mut Option<Active>,
    now: u64,
    buf: Buffer<'_>,
    page: &mut Page,
) -> Result<Event, Error<D::Error, F::Error>> {
    let expected = active.map_or(0, |v| v.generation);
    let step = gateway.poll(now).map_err(Error::Link)?;
    match step {
        Step::Radio(Action::Confirm(ticket)) => {
            let bytes = match (*active, buf) {
                (None, Buffer::Initial(v)) | (Some(_), Buffer::Scratch(v)) => v,
                (None, Buffer::Scratch(_)) => return Ok(Event::NeedsInitialSettings),
                (Some(_), Buffer::Initial(_)) => {
                    return Err(Error::Settings(settings::Error::Conflict))
                }
            };
            let saved = gateway
                .confirm(ticket, expected, media, bytes, page)
                .map_err(Error::Settings)?;
            *active = Some(saved);
            crate::idf_f1_start::report(format_args!("BOUND ticket={ticket}"));
            Ok(Event::Bound(ticket))
        }
        Step::Forget => {
            let Buffer::Scratch(bytes) = buf else {
                return Err(Error::Settings(settings::Error::Conflict));
            };
            if let Some(saved) = gateway
                .finish_forget(expected, media, bytes, page)
                .map_err(Error::Settings)?
            {
                *active = Some(saved);
            }
            Ok(Event::Forgotten)
        }
        other => Ok(Event::Link(other)),
    }
}

/// Storage policy, independent of the instrument selected by the user.
#[derive(Clone, Copy)]
pub struct LocalProfile {
    pub first_dictionary: u64,
    pub event_dictionary: u64,
    pub targets: [u32; 3],
}
/// Local operation without a card or target session.
/// The catalog owner supplies the device identity and its immutable revisions.
#[derive(Clone, Copy)]
pub struct LocalRoute {
    pub device: u64,
    pub selection: u64,
    pub source: u64,
    pub source_revision: u64,
    /// Lower bound for allocating a new local source revision.
    pub first_dictionary: u64,
    pub event_dictionary: u64,
    pub targets: [u32; 3],
}
#[derive(Debug, PartialEq)]
pub enum Cycle {
    Control(Event),
    Diagnostic(u64),
    Reading(u64, crate::raw_writer::Receipt),
}
#[derive(Debug, PartialEq)]
pub enum CycleError<D, F> {
    Control(Error<D, F>),
    Route,
    Storage(crate::afm_store::Error<F>),
    Reserve(crate::placement::Failure<F>),
    Append(crate::cold::AppendError<F>),
    Measure(MeasureError<F>),
}
impl<D: Driver, S: Scanner, F: Flash> Running<'_, D, S, F> {
    /// Resolve only committed settings. A newly confirmed trial is returned
    /// as Bound first, so its pending sample uses the new identity next turn.
    pub fn local_cycle(
        &mut self,
        now: u64,
        settings: Buffer<'_>,
        profile: LocalProfile,
        d: &mut crate::afm_store::Descriptor,
        statuses: &mut Page,
        page: &mut Page,
    ) -> Result<Cycle, CycleError<D::Error, F::Error>> {
        if self.environment == environment::State::Stopped {
            return Err(CycleError::Storage(crate::afm_store::Error::Uncertain));
        }
        if profile.first_dictionary == 0 || profile.event_dictionary == 0 {
            return Err(CycleError::Route);
        }
        let mut route = LocalRoute {
            device: 0,
            selection: 0,
            source: 0,
            source_revision: 0,
            first_dictionary: profile.first_dictionary,
            event_dictionary: profile.event_dictionary,
            targets: profile.targets,
        };
        if let Some(active) = self.active() {
            if let Some(device) = active.selection.device {
                if active.peer.map(crate::gatt::Peer::device) != Some(device) {
                    return Err(CycleError::Route);
                }
                let (source, revision) = match self.identity {
                    Some((saved, id, rev)) if saved == active => (id, rev),
                    _ => {
                        let (id, rev) = self
                            .journal
                            .instrument(device, active.generation, page)
                            .map_err(CycleError::Storage)?;
                        self.identity = Some((active, id, rev));
                        (id, rev)
                    }
                };
                route.device = device;
                route.selection = active.selection.revision;
                route.source = source;
                route.source_revision = revision;
            }
        }
        #[cfg(feature = "f1")]
        {
            let session = self.gateway.radio().and_then(|t| t.observer_session());
            let mut observed = (route.device, route.selection, route.source);
            if let Some(s) =
                session.filter(|s| (s.device, s.selection) != (route.device, route.selection))
            {
                // A trial connects before its settings transaction is committed.
                // Resolve its source from the existing catalog, without writing.
                if !crate::f1_observer::live::routed(now, s) {
                    let next = self.active().map_or(0, |a| a.generation).checked_add(1);
                    let source = next
                        .and_then(|g| self.journal.instrument(s.device, g, page).ok())
                        .map_or(0, |v| v.0);
                    observed = (s.device, s.selection, source);
                    crate::f1_observer::live::route(
                        now,
                        observed.0,
                        observed.1,
                        observed.2,
                        self.journal.generation(),
                    );
                }
            } else {
                crate::f1_observer::live::route(
                    now,
                    observed.0,
                    observed.1,
                    observed.2,
                    self.journal.generation(),
                );
            }
        }
        self.cycle(now, settings, route, d, statuses, page)
    }
    /// Consume at most one radio handoff. Never infer the selected source from
    /// the transport address alone. A settings confirmation retains the sample
    /// for the next turn with the newly committed selection.
    pub fn cycle(
        &mut self,
        now: u64,
        settings: Buffer<'_>,
        route: LocalRoute,
        d: &mut crate::afm_store::Descriptor,
        statuses: &mut Page,
        page: &mut Page,
    ) -> Result<Cycle, CycleError<D::Error, F::Error>> {
        use crate::radio_task::Record;
        use atomfast_core::ledger::{Arrival, Update};
        #[cfg(target_os = "espidf")]
        let ble = crate::supervisor::LOCATION.enter(crate::supervisor::Activity::Ble);
        let event = self
            .turn(now, settings, page)
            .map_err(CycleError::Control)?;
        // Count completed acquisition polls, including genuine idle turns.
        #[cfg(target_os = "espidf")]
        {
            use crate::supervisor::{Unit, PROGRESS};
            if matches!(event, Event::Link(Step::Radio(Action::Busy))) {
                if PROGRESS.take_busy_request() {
                    use crate::supervisor::Dispatch;
                    let outcome = if self.journal.settled() {
                        self.gateway
                            .radio()
                            .map_or(Dispatch::Skipped, Task::recover_busy)
                    } else {
                        Dispatch::Skipped
                    };
                    let current = PROGRESS.finish_busy(outcome);
                    std::eprintln!("M1 BLE recovery close={outcome:?} current={current}");
                }
            } else {
                PROGRESS.advance(Unit::Acquisition);
            }
        }
        #[cfg(target_os = "espidf")]
        drop(ble);
        let Event::Link(Step::Radio(Action::Persist(pending))) = event else {
            match &event {
                Event::Link(Step::Radio(Action::Released)) => self
                    .measure_idle(now, true, d, statuses, page)
                    .map_err(CycleError::Measure)?,
                Event::Link(Step::Radio(
                    Action::Idle | Action::WaitUntil(_) | Action::Unselected,
                )) => {
                    self.measure_idle(now, false, d, statuses, page)
                        .map_err(CycleError::Measure)?;
                    if self
                        .journal
                        .refine_step(route.targets, d, statuses, page)
                        .map_err(CycleError::Reserve)?
                        .is_some()
                    {
                        #[cfg(not(feature = "f1-local"))]
                        self.pg_urgent_raw();
                    }
                }
                _ => {}
            }
            return Ok(Cycle::Control(event));
        };
        let active = self.active();
        let ticket = pending.ticket;
        let config = active.map_or(0, |a| a.generation);
        let fields = if let Record::Update(Update {
            arrival: Arrival::Reading(r, dt),
            ..
        }) = pending.record
        {
            let saved = active.ok_or(CycleError::Route)?;
            if saved.selection.device != Some(route.device)
                || saved.selection.revision != route.selection
                || pending.session.device != route.device
                || pending.session.selection != route.selection
                || pending.session != r.session
                || route.source == 0
                || route.source_revision == 0
                || route.first_dictionary == 0
            {
                return Err(CycleError::Route);
            }
            let request = crate::catalog::Source {
                device: route.device,
                config_revision: config,
                source_id: route.source,
                source_revision: route.source_revision,
                dictionary_revision: route.first_dictionary,
            };
            let revision = match self.resolved {
                Some((key, event, revision))
                    if key == request && event == route.event_dictionary =>
                {
                    revision
                }
                _ => {
                    let next = self
                        .journal
                        .local_revision(request, route.event_dictionary, d, page)
                        .map_err(CycleError::Storage)?;
                    self.resolved = Some((request, route.event_dictionary, next));
                    next
                }
            };
            Some(crate::registration::Raw {
                dictionary_revision: revision,
                source_revision: route.source_revision,
                source_id: route.source,
                config_revision: config,
                timestamp: self.wall().raw(r.at_us),
                interval_us: dt.map_or(0, |v| v.elapsed_us),
                sample_flags: 0,
                valid: true,
            })
        } else {
            None
        };
        if fields.is_none() {
            #[cfg(feature = "f1-local")]
            if matches!(pending.record, Record::Overflow { .. })
                && (config == 0
                    || active.is_none_or(|saved| {
                        saved.selection.device != Some(pending.session.device)
                            || saved.selection.revision != pending.session.selection
                    }))
            {
                // A trial connection cannot create a source for an older selection.
                return Err(CycleError::Route);
            }
            let (task, journal) = self.handoff(ticket).ok_or(CycleError::Route)?;
            if journal
                .log_pending(
                    task,
                    ticket,
                    route.event_dictionary,
                    config,
                    d,
                    statuses,
                    page,
                )
                .map_err(CycleError::Storage)?
            {
                return Err(CycleError::Route);
            }
            // Keep the ticket until both the diagnostic and the affected
            // attempt are durable. A restart closes the old checkpoint.
            self.measure_diagnostic(pending, d, statuses, page)
                .map_err(CycleError::Measure)?;
            let (task, _) = self.handoff(ticket).ok_or(CycleError::Route)?;
            if !task.acknowledge(ticket) {
                return Err(CycleError::Route);
            }
            #[cfg(feature = "f1")]
            if let Record::Update(Update {
                arrival: Arrival::Rejected(reason),
                ..
            }) = pending.record
            {
                crate::f1_observer::live::finish(
                    pending.observed,
                    crate::f1_observer::records::time(now),
                    self.journal.generation(),
                    crate::afm_store::ingress_log::rejection(reason),
                    None,
                );
            }
            return Ok(Cycle::Diagnostic(ticket));
        }
        let raw = fields.ok_or(CycleError::Route)?;
        let Record::Update(Update {
            arrival: Arrival::Reading(r, ..),
            ..
        }) = pending.record
        else {
            return Err(CycleError::Route);
        };
        let gate=self.journal.ring_gate(page).map_err(|_|CycleError::Route)?;
        if matches!(gate, crate::cold::RingGate::Blocked) {
            if self.measuring() {
                self.interrupt_local(MeasureError::Space,d,statuses,page).map_err(CycleError::Measure)?;
            }
            let (task,_)=self.handoff(ticket).ok_or(CycleError::Route)?;
            if !task.skip_unarchived(ticket) {return Err(CycleError::Route);}
            #[cfg(feature="f1")]
            if pending.observed!=0 {
                crate::f1_observer::live::lost(crate::f1_observer::records::time(now));
            }
            crate::idf_f1_start::report(format_args!("SKIP ticket={ticket} reason=archive_pending"));
            return Ok(Cycle::Diagnostic(ticket));
        }
        if matches!(
            pending.record,
            Record::Update(Update {
                gap_after: Some(_),
                ..
            })
        ) {
            self.journal
                .begin_reading_gap(pending, route.event_dictionary, config, d, statuses, page)
                .map_err(CycleError::Storage)?;
        }
        #[cfg(not(feature = "f1-local"))]
        let undated = matches!(raw.timestamp, atomfast_core::raw::Timestamp::Unknown);
        let receipt = self.measure_packet(r, ticket, route.targets, raw, d, statuses, page, &gate)?;
        // A cut after the raw root but before this closure is reconciled
        // from the durable row during the next mount.
        self.journal
            .finish_reading(pending, route.event_dictionary, config, d, statuses, page)
            .map_err(CycleError::Storage)?;
        #[cfg(not(feature = "f1-local"))]
        if undated {
            self.pg_urgent_raw();
        }
        self.journal.bench_commit(page,ticket,r.value.raw).ok_or(CycleError::Route)?;
        Ok(Cycle::Reading(ticket, receipt))
    }
}

impl<D: Driver, S: Scanner, F: Flash> Running<'_, D, S, F> {
    /// Borrow boot credentials from separate storage, never from cycle scratch.
    pub fn station<'b>(
        &mut self,
        bytes: &'b mut [u8],
        page: &mut Page,
    ) -> Result<crate::wifi_record::Saved<'b>, settings::Error<F::Error>> {
        let active = settings::load(self.journal.settings_media(), page, Some(bytes))?;
        if active != *self.active {
            return Err(settings::Error::Conflict);
        }
        match active {
            None => Ok(crate::wifi_record::Saved::Empty),
            Some(a) => crate::wifi_record::decode(&bytes[..a.len]).ok_or(settings::Error::Invalid),
        }
    }
    pub fn change_station(
        &mut self,
        change: crate::wifi_record::Change<'_>,
        scratch: &mut [u8],
        page: &mut Page,
    ) -> Result<Active, settings::Error<F::Error>> {
        self.settings_guard(
            if matches!(change, crate::wifi_record::Change::Connect(_)) {
                2
            } else {
                1
            },
        )?;
        let result = crate::wifi_record::update(
            self.journal.settings_media(),
            *self.active,
            change,
            scratch,
            page,
        );
        self.settings_result(result, scratch, page)
    }
    pub(crate) fn settings_guard(
        &mut self,
        needed: usize,
    ) -> Result<(), settings::Error<F::Error>> {
        if self.measuring() {
            return Err(settings::Error::Conflict);
        }
        let radio = self.gateway.radio().ok_or(settings::Error::Conflict)?;
        if radio.pending().is_some()
            || radio.selection()
                != self.active.map_or(
                    crate::config::Selection {
                        revision: 0,
                        device: None,
                    },
                    |v| v.selection,
                )
            || radio.committed_peer() != self.active.and_then(|a| a.peer)
        {
            return Err(settings::Error::Conflict);
        }
        if self.journal.source_room() < needed {
            return Err(settings::Error::CatalogFull);
        }
        Ok(())
    }
    pub(crate) fn settings_result(
        &mut self,
        result: Result<Active, settings::Error<F::Error>>,
        scratch: &mut [u8],
        page: &mut Page,
    ) -> Result<Active, settings::Error<F::Error>> {
        scratch.fill(0);
        page.fill(0);
        match result {
            Ok(saved) => {
                *self.active = Some(saved);
                Ok(saved)
            }
            Err(settings::Error::Uncertain) => {
                if let Some(radio) = self.gateway.radio() {
                    radio.stop_for_recovery();
                }
                Err(settings::Error::Uncertain)
            }
            Err(e) => Err(e),
        }
    }
}

impl<D: Driver, S: Scanner, F: Flash> Running<'_, D, S, F> {
    pub fn local_records(&self) -> u32 {
        self.journal.local_records()
    }
    /// Call only after the HTTP owner has stopped admitting new commands.
    /// The caller must keep ticking the driver until release is observed.
    pub fn drain_for_restart(&mut self) -> bool {
        if !self.journal.settled() {
            return false;
        }
        let Some(task) = self.gateway.radio() else {
            return false;
        };
        if task.pending().is_some() {
            return false;
        }
        if task.scan_allowed() {
            return true;
        }
        let _ = task.request_close();
        false
    }
}

fn write_packet<D: Driver, F: Flash>(
    task: &mut Task<D>,
    journal: &mut crate::cold::Journal<'_, F>,
    targets: [u32; 3],
    raw: crate::registration::Raw,
    d: &mut crate::afm_store::Descriptor,
    page: &mut Page,
    statuses: &mut Page,
    gate: &crate::cold::RingGate,
    candidate: Option<(
        crate::afm_store::measure_store::checkpoint::Checkpoint<'_>,
        Option<&atomfast_core::measurement::Attempt>,
    )>,
) -> Result<crate::raw_writer::Receipt, CycleError<D::Error, F::Error>> {
    let config = raw.config_revision;
    let session = task.pending().ok_or(CycleError::Route)?.session;
    let place = journal
        .reserve_raw(targets, d, statuses, page)
        .map_err(CycleError::Reserve)?;
    if !gate.matches(&place) {return Err(CycleError::Route);}
    let (joint, scratch) = match candidate {
        Some((candidate, attempt)) => (
            Some(crate::afm_store::measure_store::Joint {
                candidate,
                attempt,
                map: statuses,
            }),
            None,
        ),
        None => (None, Some(statuses)),
    };
    let boot = journal.boot();
    let instance = journal.instance();
    let receipt = journal
        .append_joint(
            &place,
            task,
            raw,
            d,
            page,
            |_, old, why| old.is_some() == (why != crate::placement::Reason::Free),
            |plan, reading, _| {
                reading.session == session
                    && plan.meta.boot == boot
                    && plan.meta.config_revision == config
            },
            |root| crate::registration::read(root, instance).is_some_and(|h| h.boot == boot),
            joint,
            scratch,
        )
        .map_err(CycleError::Append)?;

    Ok(receipt)
}

#[path = "measure_results.rs"]
pub(crate) mod results;

#[cfg(test)]
pub(crate) fn ring_test_write<D:Driver,F:Flash>(
    task:&mut Task<D>,journal:&mut crate::cold::Journal<'_, F>,gate:&crate::cold::RingGate,
    d:&mut crate::afm_store::Descriptor, p:&mut Page,m:&mut Page,
)->Result<crate::raw_writer::Receipt,CycleError<D::Error,F::Error>>{
    let raw=crate::registration::Raw{dictionary_revision:1,source_revision:1,source_id:1,config_revision:1,
        timestamp:atomfast_core::raw::Timestamp::Unknown,interval_us:0,sample_flags:0,valid:true};
    write_packet(task,journal,[crate::afm_store::status::SLOTS as u32,0,0],raw,d,p,m,gate,None)
}
