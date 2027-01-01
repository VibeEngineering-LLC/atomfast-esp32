//! A connection owner holds one channel per worker. Never open sockets
//! or wait for a response while the journal writer is borrowed.
use crate::{
    afm_store::batch::Scratch,
    batch_http,
    catalog::Source,
    media::Flash,
    placement::{outbox::Lane, Failure},
    runtime::Running,
};
use atomfast_core::{exchange::Attempt, pg};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Route {
    Http,
    Postgres,
}
impl Route {
    // A reply cannot select its own decoder. Use the route fixed when
    // reserving this worker's attempt, including after a lane swap.
    fn payload<'a>(
        self,
        active: Option<&Attempt>,
        sent: &Attempt,
        count: usize,
        bytes: &'a [u8],
    ) -> Result<Option<&'a [u8]>, ()> {
        match self {
            Self::Http => batch_http::payload(active, sent, count, bytes).map_err(|_| ()),
            Self::Postgres => pg::reply(active, sent, count, bytes).map_err(|_| ()),
        }
    }
}
#[derive(Debug, PartialEq, Eq)]
pub enum Reception {
    Pending,
    Stale,
    Lost,
    Processed,
}
pub struct Channel {
    worker: u8,
    route: Route,
    lane: Lane,
    sent: bool,
    boot: u64,
    instance: [u8; 24],
}
impl Channel {
    pub fn raw_limit(rows: usize, bytes: usize) -> Option<usize> {
        use atomfast_core::{
            batch::WIDTH,
            exchange::{HEADER, MAX_ROWS},
        };
        let n = rows.min(MAX_ROWS).min(bytes.checked_sub(HEADER)? / WIDTH);
        (n != 0).then_some(n)
    }
    pub fn with_limits(worker: u8, route: Route, rows: usize, bytes: usize) -> Option<Self> {
        let mut ch = Self::new(worker, route)?;
        ch.lane.set_limit(Self::raw_limit(rows, bytes)?);
        Some(ch)
    }

    pub fn new(worker: u8, route: Route) -> Option<Self> {
        if worker > 1 {
            return None;
        }
        Some(Self {
            worker,
            route,
            lane: Lane::default(),
            sent: false,
            boot: 0,
            instance: [0; 24],
        })
    }
}
impl<D, S, F: Flash> Running<'_, D, S, F> {
    /// Called only by the owner of an explicit connect request. The live
    /// callback checks the issuing session and clock just before publication.
    pub fn first_binding(
        &mut self,
        grant: pg::grant::Grant,
        live: impl FnOnce() -> Option<u64>,
        d: &mut crate::afm_store::Descriptor,
        page: &mut atomfast_core::afm::Page,
    ) -> Result<(), Failure<F::Error>> {
        let j = &mut self.journal;
        let volume = crate::volume::Volume::load(j.settings_media(), page)?;
        if volume.instance != j.instance()
            || volume.binding.target != [0; 24]
            || !volume.binding.matches(j.store.active_descriptor(page)?)
        {
            return Err(Failure::Mismatch);
        }
        j.directory
            .first_binding(&mut j.store, grant, live, d, page)?;
        j.prefix_generation = j.generation();
        Ok(())
    }
    /// The command owner supplies the exact pair shown to the operator,
    /// a separate fresh grant and the live session deadline check.
    pub fn change_recipient(
        &mut self,
        current: pg::grant::Scope,
        next: pg::grant::Scope,
        grant: pg::grant::Grant,
        live: impl FnOnce() -> Option<u64>,
        d: &mut crate::afm_store::Descriptor,
        page: &mut atomfast_core::afm::Page,
    ) -> Result<(), Failure<F::Error>> {
        if self.grant_scope(0) != Some(current) {
            return Err(Failure::Mismatch);
        }
        let j = &mut self.journal;
        let volume = crate::volume::Volume::load(j.settings_media(), page)?;
        if volume.instance != j.instance()
            || volume.effective(j.store.active_descriptor(page)?) != j.directory.delivery_binding()
        {
            return Err(Failure::Mismatch);
        }
        j.directory
            .change_recipient(&mut j.store, next, grant, live, d, page)?;
        j.prefix_generation = j.generation();
        self.pg.recipient_changed();
        Ok(())
    }
    /// Only the mounted, verified directory determines the DB identity.
    pub fn grant_scope(&self, worker: u8) -> Option<pg::grant::Scope> {
        self.journal.directory.grant_scope(worker)
    }
    /// Resolve the first stream from the two immutable installation
    /// records and the append-only source table, never from live Wi-Fi.
    pub fn raw_profile(
        &mut self,
        page: &mut atomfast_core::afm::Page,
    ) -> Result<crate::manifest::Profile, Failure<F::Error>> {
        Ok(self.indexed_raw_profile(page)?.1)
    }
    fn indexed_raw_profile(
        &mut self,
        page: &mut atomfast_core::afm::Page,
    ) -> Result<(u32, Profile), Failure<F::Error>> {
        let j = &mut self.journal;
        if !j.settled() {
            return Err(Failure::Mismatch);
        }
        let volume = crate::volume::Volume::load(j.settings_media(), page)?;
        if volume.instance != j.instance()
            || volume.effective(j.store.active_descriptor(page)?).is_none()
        {
            return Err(Failure::Mismatch);
        }
        let (index, first) = j.store.first_raw_source(page)?;
        Ok((
            index,
            Profile {
                accounting_area: volume.accounting_area,
                instance: volume.instance,
                board: volume.board,
                first,
            },
        ))
    }
    /// Use the next durable root as the batch generation. Any intervening
    /// writer invalidates the proposal before the claim.
    pub fn next_delivery_generation(&self) -> Option<u64> {
        self.journal.generation().checked_add(1)
    }
    pub fn start_delivery(
        &mut self,
        ch: &mut Channel,
        a: Attempt,
        active: impl FnMut() -> Option<Attempt>,
        confirmed: impl FnMut(Source) -> bool,
        work: Scratch<'_>,
    ) -> Result<usize, Failure<F::Error>> {
        if ch.worker != a.worker || Some(a.batch_generation) != self.next_delivery_generation() {
            return Err(Failure::Mismatch);
        }
        let j = &mut self.journal;
        let n = ch
            .lane
            .start(&mut j.directory, &mut j.store, a, active, confirmed, work)?;
        ch.boot = j.boot();
        ch.instance = j.instance();
        ch.sent = false;
        Ok(n)
    }
    fn owns_delivery(&self, ch: &Channel) -> bool {
        ch.boot == self.journal.boot()
            && ch.instance == self.journal.instance()
            && self.journal.settled()
    }
    /// Slices are sent in order, once, on the authenticated connection.
    /// Drop the channel on reboot. Signal a failed handoff with receive_delivery(None).
    pub fn delivery_request<'a>(
        &self,
        ch: &'a mut Channel,
        active: Option<&Attempt>,
        host: &str,
        head: &'a mut [u8; batch_http::OVERHEAD],
    ) -> Option<[&'a [u8]; 3]> {
        if !self.owns_delivery(ch) {
            return None;
        }
        let a = ch.lane.attempt()?;
        if !self.journal.store.claim_live(a.worker, a.batch_generation) {
            return None;
        }
        let body = ch.lane.take_request(active)?;
        let frames = match ch.route {
            Route::Http => [
                batch_http::post_header(host, body.len(), head)?,
                body,
                &[][..],
            ],
            Route::Postgres => pg::bind(&a, body, (&mut head[..19]).try_into().ok()?)?,
        };
        ch.sent = true;
        Some(frames)
    }
    /// Data is cumulative. An unrelated completion cannot cancel a newer
    /// request. Missing bytes wait for more data until the caller signals loss.
    pub fn receive_delivery(
        &mut self,
        ch: &mut Channel,
        sent: Attempt,
        data: Option<&[u8]>,
        mut active: impl FnMut() -> Option<Attempt>,
        work: Scratch<'_>,
    ) -> Result<Reception, Failure<F::Error>> {
        if !self.owns_delivery(ch) || ch.lane.attempt() != Some(sent) {
            return Ok(Reception::Stale);
        }
        if !self
            .journal
            .store
            .claim_live(sent.worker, sent.batch_generation)
        {
            ch.lane.retire_interrupted();
            ch.sent = false;
            return Ok(if data.is_none() {
                Reception::Lost
            } else {
                Reception::Stale
            });
        }
        let rows = ch.lane.expected();
        let mut revoked = false;
        let mut sample = || {
            if !revoked && active() == Some(sent) {
                Some(sent)
            } else {
                revoked = true;
                None
            }
        };
        let body = if let Some(buf) = data.filter(|_| ch.sent && sample().is_some()) {
            let parsed = ch.route.payload(Some(&sent), &sent, rows.len(), buf);
            match parsed {
                Ok(None) => return Ok(Reception::Pending),
                Ok(Some(b))
                    if crate::delivery::match_reply(Some(&sent), &sent, rows, b).is_ok() =>
                {
                    Some(b)
                }
                _ => None,
            }
        } else {
            None
        };
        let j = &mut self.journal;
        ch.lane
            .finish(&mut j.directory, &mut j.store, body, sample, work)?;
        ch.sent = false;
        Ok(if body.is_some() && !revoked {
            Reception::Processed
        } else {
            Reception::Lost
        })
    }
}

use crate::{afm_store::Error as StorageError, manifest::Transfer};
impl<D, S, F: Flash> Running<'_, D, S, F> {
    /// Only Ok authorizes handing the resulting slice to the matching live
    /// transport. Clear the output on rejection, including a torn commit.
    pub fn reserve_manifest(
        &mut self,
        t: &mut Transfer<'_>,
        index: u32,
        a: Attempt,
        mut active: impl FnMut() -> Option<Attempt>,
        wire: &mut [u8],
        work: Scratch<'_>,
    ) -> Result<usize, Failure<F::Error>> {
        if matches!(t.key().kind, 15..=17) {
            wire.fill(0);
            return Err(Failure::Mismatch);
        }
        self.reserve_object(t, index, a, &mut active, wire, work)
    }

    /// The local reference for 16 and 17 is the authorized detail number.
    /// Summary 15 has reference 1. Keep the live access check through commit.
    pub fn reserve_loss_manifest(
        &mut self,
        tx: &mut LossDelivery<'_>,
        access: LossAccess,
        t: &mut Transfer<'_>,
        index: u32,
        a: Attempt,
        mut active: impl FnMut() -> Option<(Attempt, LossAccess)>,
        wire: &mut [u8],
        work: Scratch<'_>,
    ) -> Result<usize, Failure<F::Error>> {
        let live = active().filter(|x| x.0 == a && x.1 == access).map(|x| x.1);
        if let Err(e) = tx.authorize(
            &mut self.journal.store,
            live,
            t.key(),
            work.descriptor,
            work.page,
        ) {
            wire.fill(0);
            return Err(e.into());
        }
        self.reserve_object(
            t,
            index,
            a,
            || active().filter(|x| x.1 == access).map(|x| x.0),
            wire,
            work,
        )
    }

    fn reserve_object(
        &mut self,
        t: &mut Transfer<'_>,
        index: u32,
        a: Attempt,
        mut active: impl FnMut() -> Option<Attempt>,
        wire: &mut [u8],
        work: Scratch<'_>,
    ) -> Result<usize, Failure<F::Error>> {
        let j = &mut self.journal;
        let mut next = t.clone();
        let result = j.directory.manifest_update(&mut j.store, |s, b| {
            if !t.bound(b) || active() != Some(a) {
                return Err(StorageError::Dependencies);
            }
            let n = next.plan(&a, wire).ok_or(StorageError::InvalidEdit)?;
            s.claim_manifest(b, &a, index, &wire[..n], || active() == Some(a), work)?;
            Ok(n)
        });
        if result.is_ok() {
            *t = next
        } else {
            wire.fill(0)
        }
        result
    }
    /// A transport failure or revocation consumes this attempt and forces
    /// verification. Never mutate the in-memory result before flash commit.
    pub fn finish_manifest(
        &mut self,
        t: &mut Transfer<'_>,
        a: Attempt,
        wire: &[u8],
        reply: Option<&[u8]>,
        mut active: impl FnMut() -> Option<Attempt>,
        work: Scratch<'_>,
    ) -> Result<bool, Failure<F::Error>> {
        let j = &mut self.journal;
        let mut next = t.clone();
        let mut lost = t.clone();
        if !lost.lost(&a) {
            return Err(Failure::Mismatch);
        }
        let accepted = j.directory.manifest_update(&mut j.store, |s, b| {
            if !t.bound(b) {
                return Err(StorageError::Dependencies);
            }
            let usable = reply.filter(|r| next.accept(active().as_ref(), &a, wire, r).is_some());
            s.close_manifest(b, &a, wire, usable, || active() == Some(a), work)
        })?;
        *t = if accepted { next } else { lost };
        Ok(accepted)
    }
}

use crate::afm_store::loss_store::export::{Access as LossAccess, Delivery as LossDelivery};
use crate::manifest::{Profile, Progress, Status};
/// One mounted boot and one exact catalog entry. Keep the caller-owned
/// buffers alive until both descriptions have been checked.
pub struct Dependencies<'a> {
    boot: u64,
    instance: [u8; 24],
    // The stream description stays pinned when the configuration changes.
    first_index: u32,
    index: u32,
    source: Source,
    // After confirming the configuration, reuse its buffer and progress
    // slot for the current immutable clock. Recheck both after a restart.
    clock: Option<u32>,
    event_source: bool,
    items: [Progress; 2],
    binding: Binding,
    profile: Profile,
    storage: &'a mut [[u8; 1024]; 2],
    pending: Option<(usize, Attempt)>,
}
impl Dependencies<'_> {
    fn reset_source(&mut self) -> Option<()> {
        if self.event_source {
            let obj = self.profile.object(self.source, 7, &mut self.storage[0])?;
            self.items[0] = Progress::new(obj);
            self.event_source = false;
        }
        Some(())
    }
    pub fn confirmed(&self, source: Source) -> bool {
        !self.event_source
            && self.source == source
            && self.pending.is_none()
            && self
                .items
                .iter()
                .all(|t| matches!(t.status(), Status::Stored | Status::Witnessed))
    }
    pub fn next(&self) -> Option<(u8, Status)> {
        self.items
            .iter()
            .enumerate()
            .find_map(|(i, t)| match t.status() {
                Status::Stored | Status::Witnessed => None,
                s => Some((
                    if i == 1 && self.clock.is_some() {
                        10
                    } else {
                        7 + i as u8
                    },
                    s,
                )),
            })
    }
}
/// Keep the two scratch pages available across failed startup reads.
/// A completed flush owns them for all subsequent passes.
pub struct FlushBuffers<'a> {
    slot: Option<&'a mut [[u8; 1024]; 2]>,
}
impl<'a> FlushBuffers<'a> {
    pub fn new(storage: &'a mut [[u8; 1024]; 2]) -> Self {
        Self {
            slot: Some(storage),
        }
    }
}

impl<D, S, F: Flash> Running<'_, D, S, F> {
    pub fn prepare_flush<'b>(
        &mut self,
        buffers: &mut FlushBuffers<'b>,
        page: &mut atomfast_core::afm::Page,
        rows: usize,
        bytes: usize,
        now: u64,
    ) -> Option<Flush<'b>>
    where
        D: crate::radio_task::Driver,
        S: crate::discovery::Scanner,
    {
        use crate::pg_control::Preparation;
        if buffers.slot.is_none()
            || self
                .control()
                .preparation
                .deadline()
                .is_some_and(|at| now < at)
        {
            return None;
        }
        // Failure before the loader runs means the batch limits were rejected.
        let mut state = Preparation::Limits;
        let flush = Flush::build(rows, bytes, || {
            let at = now.saturating_add(1_000_000);
            match self.load_dependencies(None, &mut buffers.slot, page) {
                Ok(deps) => {
                    state = Preparation::Clear;
                    Some(deps)
                }
                Err(e) => {
                    state = match e {
                        Failure::Storage(_) => Preparation::Storage(at),
                        Failure::Index(_) | Failure::Mismatch => Preparation::Metadata(at),
                    };
                    None
                }
            }
        });
        self.control().preparation = state;
        flush
    }
    pub fn dependencies<'b>(
        &mut self,
        index: u32,
        storage: &'b mut [[u8; 1024]; 2],
        page: &mut atomfast_core::afm::Page,
    ) -> Result<Dependencies<'b>, Failure<F::Error>> {
        self.load_dependencies(Some(index), &mut Some(storage), page)
    }
    fn load_dependencies<'b>(
        &mut self,
        requested: Option<u32>,
        slot: &mut Option<&'b mut [[u8; 1024]; 2]>,
        page: &mut atomfast_core::afm::Page,
    ) -> Result<Dependencies<'b>, Failure<F::Error>> {
        let binding = self
            .journal
            .directory
            .delivery_binding()
            .ok_or(Failure::Mismatch)?;
        let (first_index, profile) = self.indexed_raw_profile(page)?;
        let index = requested.unwrap_or(first_index);
        let source = if index == first_index {
            profile.first
        } else {
            self.journal.store.source(index, page)?
        };
        let [first, settings] = slot.as_deref_mut().ok_or(Failure::Mismatch)?;
        let description = profile.object(source, 7, first).ok_or(Failure::Mismatch)?;
        let configuration = profile
            .object(source, 8, settings)
            .ok_or(Failure::Mismatch)?;
        let items = [Progress::new(description), Progress::new(configuration)];
        Ok(Dependencies {
            boot: self.journal.boot(),
            instance: profile.instance,
            first_index,
            index,
            source,
            items,
            event_source: false,
            clock: None,
            profile,
            binding,
            storage: slot.take().ok_or(Failure::Mismatch)?,
            pending: None,
        })
    }
    fn current_dependencies(&self, d: &Dependencies<'_>) -> bool {
        self.journal.settled()
            && d.boot == self.journal.boot()
            && d.instance == self.journal.instance()
            && self
                .journal
                .directory
                .delivery_binding()
                .is_some_and(|b| d.binding == b)
    }
    fn dependency_object<'b>(
        &mut self,
        d: &'b mut Dependencies<'_>,
        i: usize,
        page: &mut atomfast_core::afm::Page,
    ) -> Result<atomfast_core::fragment::Object<'b>, Failure<F::Error>> {
        if i == 0 && d.event_source {
            return d
                .profile
                .event_source(&mut d.storage[0])
                .ok_or(Failure::Mismatch);
        }
        if let (1, Some(clock)) = (i, d.clock) {
            let evidence = self.journal.store.active_clock(clock, page)?;
            if evidence.source_index != d.index {
                return Err(Failure::Mismatch);
            }
            return d
                .profile
                .clock_object(d.source, evidence, &mut d.storage[i])
                .ok_or(Failure::Mismatch);
        }
        d.profile
            .object(d.source, 7 + i as u8, &mut d.storage[i])
            .ok_or(Failure::Mismatch)
    }
    pub fn begin_dependencies(
        &mut self,
        d: &mut Dependencies<'_>,
        a: Attempt,
        active: impl FnMut() -> Option<Attempt>,
        wire: &mut [u8],
        work: Scratch<'_>,
    ) -> Result<usize, Failure<F::Error>> {
        wire.fill(0);
        if !self.current_dependencies(d)
            || d.pending.is_some()
            || self.next_delivery_generation() != Some(a.batch_generation)
        {
            return Err(Failure::Mismatch);
        }
        let (kind, status) = d.next().ok_or(Failure::Mismatch)?;
        let i = usize::from(kind != 7);
        let index = if i == 0 {
            d.first_index
        } else {
            d.clock.unwrap_or(d.index)
        };
        let binding = d.binding;
        let progress = d.items[i].clone();
        let object = self.dependency_object(d, i, work.page)?;
        let mut t = progress.resume(binding, object).ok_or(Failure::Mismatch)?;
        if status == Status::Waiting {
            t.recheck();
        }
        let n = self.reserve_manifest(&mut t, index, a, active, wire, work)?;
        d.items[i] = t.progress();
        d.pending = Some((i, a));
        Ok(n)
    }
    pub fn complete_dependencies(
        &mut self,
        d: &mut Dependencies<'_>,
        sent: Attempt,
        wire: &[u8],
        reply: Option<&[u8]>,
        active: impl FnMut() -> Option<Attempt>,
        work: Scratch<'_>,
    ) -> Result<bool, Failure<F::Error>> {
        let (i, a) = d.pending.ok_or(Failure::Mismatch)?;
        if sent != a || !self.current_dependencies(d) {
            return Err(Failure::Mismatch);
        }
        let binding = d.binding;
        let progress = d.items[i].clone();
        let object = self.dependency_object(d, i, work.page)?;
        let mut t = progress.resume(binding, object).ok_or(Failure::Mismatch)?;
        let accepted = self.finish_manifest(&mut t, sent, wire, reply, active, work)?;
        d.items[i] = t.progress();
        d.pending = None;
        Ok(accepted)
    }
    pub fn start_confirmed_delivery(
        &mut self,
        ch: &mut Channel,
        d: &Dependencies<'_>,
        a: Attempt,
        active: impl FnMut() -> Option<Attempt>,
        work: Scratch<'_>,
    ) -> Result<usize, Failure<F::Error>> {
        if !self.current_dependencies(d) || !d.confirmed(d.source) {
            return Err(Failure::Mismatch);
        }
        ch.lane.approved_clock = d.clock;
        let result = self.start_delivery(ch, a, active, |source| d.confirmed(source), work);
        ch.lane.approved_clock = None;
        result
    }
}

extern crate alloc;
use crate::afm_store::status::Binding;
use alloc::vec::Vec;
pub struct Packet {
    pub binding: Binding,
    pub bytes: Vec<u8>,
}
pub(crate) struct ReceiptSummary {
    pub inserts: u64,
    pub deferred: bool,
    pub stop: bool,
}
pub struct Flush<'a> {
    deps: Dependencies<'a>,
    event_due: bool,
    fragment_limit: u8,
    channel: Channel,
    other: Channel,
    manifest: Vec<u8>,
}
impl<'a> Flush<'a> {
    fn fragment_rows(rows: usize, bytes: usize) -> u8 {
        use atomfast_core::{
            exchange::{HEADER, MAX_ROWS},
            fragment::WIDTH,
        };
        rows.min(MAX_ROWS).min(bytes.saturating_sub(HEADER) / WIDTH) as u8
    }
    #[cfg(any(test, target_os = "espidf", feature = "host-transport"))]
    pub(crate) fn fragment_limit(&self) -> u8 {
        self.fragment_limit
    }
    /// The installed v3 accounting area is independent of the grant scope.
    /// Only v2 catalogues lack a separate area.
    pub fn accounting_area(&self) -> Option<[u8; 24]> {
        self.deps.profile.accounting_area
    }

    /// Discard both lanes and all cached confirmations. Reuse only the scratch memory.
    pub fn into_buffers(self) -> FlushBuffers<'a> {
        self.deps.storage.fill([0; 1024]);
        FlushBuffers::new(self.deps.storage)
    }
    pub fn new(deps: Dependencies<'a>, rows: usize, bytes: usize) -> Option<Self> {
        if deps.pending.is_some() {
            return None;
        }
        Self::build(rows, bytes, || Some(deps))
    }
    fn build(
        rows: usize,
        bytes: usize,
        load: impl FnOnce() -> Option<Dependencies<'a>>,
    ) -> Option<Self> {
        if rows < 10 || bytes < 4096 {
            return None;
        }
        let mut channel = Channel::with_limits(0, Route::Postgres, rows, bytes)?;
        let other = Channel::with_limits(1, Route::Postgres, rows, bytes)?;
        let deps = load()?;
        channel.lane.begin_pass(deps.profile.first);
        Some(Self {
            deps,
            event_due: false,
            fragment_limit: Self::fragment_rows(rows, bytes),
            channel,
            other,
            manifest: Vec::new(),
        })
    }
    pub fn pending(&self) -> Option<Attempt> {
        self.deps
            .pending
            .map(|(_, a)| a)
            .or_else(|| self.channel.lane.attempt())
            .or_else(|| self.other.lane.attempt())
    }
    pub fn pending_for(&self, worker: u8) -> Option<Attempt> {
        self.deps
            .pending
            .map(|(_, a)| a)
            .filter(|a| a.worker == worker)
            .or_else(|| self.lane(worker)?.attempt())
    }
    fn lane(&self, worker: u8) -> Option<&Lane> {
        [&self.channel, &self.other]
            .into_iter()
            .find(|c| c.worker == worker)
            .map(|c| &c.lane)
    }
    fn select(&mut self, worker: u8) {
        if self.other.worker == worker {
            self.channel.lane.swap_scan(&mut self.other.lane);
            core::mem::swap(&mut self.channel, &mut self.other);
        }
    }
    pub fn available(&self, worker: u8) -> bool {
        worker < 2
            && self.deps.pending.is_none()
            && self.pending_for(worker).is_none()
            && if self.deps.next().is_some() {
                !self.raw_pending()
            } else {
                self.channel.lane.more() || (self.event_due && !self.raw_pending())
            }
    }
    /// Only count positive receipts for inserts after flush_reply succeeds.
    pub fn raw_receipts(&self, envelope: &[u8]) -> Option<(u64, bool)> {
        let a = self.channel.lane.attempt()?;
        self.raw_receipts_for(a.worker, envelope)
    }
    pub fn raw_receipts_for(&self, worker: u8, envelope: &[u8]) -> Option<(u64, bool)> {
        let result = self.receipt_summary(worker, envelope)?;
        Some((result.inserts, !result.stop && !result.deferred))
    }
    pub(crate) fn receipt_summary(&self, worker: u8, envelope: &[u8]) -> Option<ReceiptSummary> {
        use atomfast_core::exchange::{Operation, Outcome};
        let ch = [&self.channel, &self.other]
            .into_iter()
            .find(|c| c.worker == worker)?;
        let lane = &ch.lane;
        let a = lane.attempt()?;
        let expected = lane.expected();
        let b = ch
            .route
            .payload(Some(&a), &a, expected.len(), envelope)
            .ok()??;
        let results = crate::delivery::match_reply(Some(&a), &a, expected, b).ok()?;
        let mut inserts = 0;
        let mut stop = false;
        let mut deferred = false;
        for (row, outcome) in expected.iter().zip(results) {
            match outcome {
                Some(Outcome::Stored | Outcome::Witnessed) => {
                    inserts += u64::from(row.operation == Operation::Insert)
                }
                Some(Outcome::NotFound) if row.operation == Operation::Verify => (),
                // Missing predecessors stay queued. Quarantined invalid rows
                // likewise must not keep other rows from making progress.
                Some(Outcome::MissingDependency | Outcome::Invalid) => deferred = true,
                _ => stop = true,
            }
        }
        Some(ReceiptSummary {
            inserts,
            deferred,
            stop,
        })
    }
    pub fn more(&self) -> bool {
        self.pending().is_some()
            || self.deps.next().is_some()
            || self.channel.lane.more()
            || self.event_due
    }
    // The event and measurement descriptions share storage. Switch only
    // at a barrier with no live claims or unfinished dependencies.
    fn activate_event(&mut self) -> Option<()> {
        if !self.event_due || self.pending().is_some() || self.deps.next().is_some() {
            return None;
        }
        let d = &mut self.deps;
        let obj = d.profile.event_source(&mut d.storage[0])?;
        d.items[0] = Progress::new(obj);
        d.event_source = true;
        self.event_due = false;
        Some(())
    }
    #[cfg(any(test, target_os = "espidf", feature = "host-transport"))]
    pub(crate) fn prepare_loss_catalog(&mut self) -> Option<bool> {
        if !self.event_due && !self.deps.event_source {
            return None;
        }
        if self.pending().is_some() || self.deps.next().is_some() {
            return Some(false);
        }
        if self.event_due {
            self.activate_event()?;
            return Some(false);
        }
        self.deps.reset_source()?;
        Some(true)
    }
    pub fn raw_pending(&self) -> bool {
        self.channel.lane.attempt().is_some() || self.other.lane.attempt().is_some()
    }
    pub fn restart(&mut self, rows: usize, bytes: usize) -> bool {
        self.restart_with_event_source(rows, bytes, false)
    }
    /// Opt in for one pass only. A changed endpoint must supply fresh selection.
    pub fn restart_with_event_source(&mut self, rows: usize, bytes: usize, enabled: bool) -> bool {
        if self.pending().is_some() || rows < 10 || bytes < 4096 {
            return false;
        }
        let Some(n) = Channel::raw_limit(rows, bytes) else {
            return false;
        };
        if self.deps.reset_source().is_none() {
            return false;
        }
        self.fragment_limit = Self::fragment_rows(rows, bytes);
        self.event_due = enabled && self.deps.profile.accounting_area.is_some();
        self.channel.lane.set_limit(n);
        self.other.lane.set_limit(n);
        self.channel.lane.begin_pass(self.deps.profile.first);
        if self.deps.clock.is_some() {
            let d = &mut self.deps;
            let Some(config) = d.profile.object(d.source, 8, &mut d.storage[1]) else {
                return false;
            };
            d.items[1] = Progress::new(config);
            d.clock = None;
        }
        for t in &mut self.deps.items {
            t.restart();
        }
        true
    }
    pub fn into_dependencies(mut self) -> Option<Dependencies<'a>> {
        if self.pending().is_some() {
            return None;
        }
        self.deps.reset_source()?;
        Some(self.deps)
    }
}
impl<D, S, F: Flash> Running<'_, D, S, F> {
    /// Mark history before opening the network connection. Keep this
    /// boundary through both handshakes and verification of the catalog.
    pub fn freeze_delivery(
        &mut self,
        q: &mut Flush<'_>,
        page: &mut atomfast_core::afm::Page,
    ) -> Result<(), Failure<F::Error>> {
        if q.pending().is_some() || !self.current_dependencies(&q.deps) {
            return Err(Failure::Mismatch);
        }
        let j = &mut self.journal;
        q.channel.lane.freeze(&mut j.directory, &mut j.store, page)
    }
    /// Allocate the handoff buffer before touching flash. Even if the
    /// receiver disappears, pending() retains the attempt to close as lost.
    pub fn flush_request(
        &mut self,
        q: &mut Flush<'_>,
        a: Attempt,
        active: impl FnMut() -> Option<Attempt>,
        work: Scratch<'_>,
    ) -> Result<Option<Packet>, Failure<F::Error>> {
        self.flush_request_on(q, a, Route::Postgres, active, work)
    }
    pub(crate) fn flush_request_on(
        &mut self,
        q: &mut Flush<'_>,
        a: Attempt,
        route: Route,
        mut active: impl FnMut() -> Option<Attempt>,
        work: Scratch<'_>,
    ) -> Result<Option<Packet>, Failure<F::Error>> {
        use atomfast_core::{
            batch,
            exchange::{HEADER, MAX_ROWS},
        };
        if a.worker > 1 || q.pending_for(a.worker).is_some() {
            return Err(Failure::Mismatch);
        }
        if !q.available(a.worker) {
            return Ok(None);
        }
        q.select(a.worker);
        q.channel.route = route;
        let j = &mut self.journal;
        q.channel
            .lane
            .freeze(&mut j.directory, &mut j.store, work.page)?;
        let binding = self
            .journal
            .directory
            .delivery_binding()
            .ok_or(Failure::Mismatch)?;
        let mut bytes = Vec::new();
        if q.event_due && !q.channel.lane.more() && q.pending().is_none() && q.deps.next().is_none()
        {
            q.activate_event().ok_or(Failure::Mismatch)?;
        }
        if q.deps.next().is_some() {
            bytes
                .try_reserve_exact(2048)
                .map_err(|_| Failure::Mismatch)?;
            q.manifest.clear();
            q.manifest
                .try_reserve_exact(2048)
                .map_err(|_| Failure::Mismatch)?;
            q.manifest.resize(2048, 0);
            let n = self.begin_dependencies(&mut q.deps, a, active, &mut q.manifest, work)?;
            q.manifest.truncate(n);
            bytes.extend_from_slice(&q.manifest);
        } else {
            bytes
                .try_reserve_exact(HEADER + MAX_ROWS * batch::WIDTH)
                .map_err(|_| Failure::Mismatch)?;
            let again = Scratch {
                page: work.page,
                pair: work.pair,
                descriptor: work.descriptor,
                patches: work.patches,
            };
            if self.start_confirmed_delivery(&mut q.channel, &q.deps, a, &mut active, again)? == 0 {
                if let Some((index, source, clock)) = q.channel.lane.needed.take() {
                    let d = &mut q.deps;
                    let object = if let Some(c) = clock {
                        let e = self.journal.store.active_clock(c, work.page)?;
                        if e.source_index != index || d.source != source {
                            return Err(Failure::Mismatch);
                        }
                        d.profile.clock_object(source, e, &mut d.storage[1])
                    } else {
                        d.profile.object(source, 8, &mut d.storage[1])
                    }
                    .ok_or(Failure::Mismatch)?;
                    d.items[1] = Progress::new(object);
                    d.clock = clock;
                    d.index = index;
                    d.source = source;
                }
                return Ok(None);
            }
            let body = q
                .channel
                .lane
                .take_request(active().as_ref())
                .ok_or(Failure::Mismatch)?;
            bytes.extend_from_slice(body);
            q.channel.sent = true;
        }
        Ok(Some(Packet { binding, bytes }))
    }
    /// The mailbox delivers complete envelopes only. Anything truncated
    /// at this boundary is a terminal loss, not an invitation to wait.
    pub fn flush_reply(
        &mut self,
        q: &mut Flush<'_>,
        a: Attempt,
        envelope: Option<&[u8]>,
        mut active: impl FnMut() -> Option<Attempt>,
        work: Scratch<'_>,
    ) -> Result<Reception, Failure<F::Error>> {
        if q.pending_for(a.worker) != Some(a) {
            return Ok(Reception::Stale);
        }
        q.select(a.worker);
        if q.deps.pending.is_some() {
            let count = usize::from(q.manifest[123]);
            let body = envelope.and_then(|b| {
                q.channel
                    .route
                    .payload(active().as_ref(), &a, count, b)
                    .ok()
                    .flatten()
            });
            let accepted =
                self.complete_dependencies(&mut q.deps, a, &q.manifest, body, active, work)?;
            q.manifest.clear();
            return Ok(
                if !accepted || matches!(q.deps.next(), Some((_, Status::Conflict))) {
                    Reception::Lost
                } else {
                    Reception::Processed
                },
            );
        }
        let count = q.channel.lane.expected().len();
        let complete = envelope
            .filter(|b| matches!(q.channel.route.payload(Some(&a), &a, count, b), Ok(Some(_))));
        let result = self.receive_delivery(&mut q.channel, a, complete, active, work)?;
        q.channel.lane.refresh(&self.journal.directory);
        Ok(result)
    }
}

use crate::afm_store::{loss_store::Debt, Descriptor};
use atomfast_core::{
    afm::Page,
    fragment::{Key, Object},
};

#[derive(Default, Debug, PartialEq, Eq)]
struct RangeResult {
    stored: u8,
    missing: u8,
    waiting: bool,
    conflict: bool,
}

/// Replies may be reordered. Only a confirmed prefix can be skipped.
/// Reverify any suffix after a gap, including previously confirmed rows.
fn range_result(a: &Attempt, wire: &[u8], reply: &[u8]) -> Option<RangeResult> {
    use atomfast_core::{
        exchange::{Operation, HEADER, MAX_ROWS, ROW},
        fragment::{request, Fragment, WIDTH},
    };
    let body = request(a, wire)?;
    let count = body.len() / WIDTH;
    if reply.len() != HEADER + count * ROW || reply[..HEADER] != a.response_header(count)? {
        return None;
    }
    let mut outcomes = [0u8; MAX_ROWS];
    let mut result = RangeResult::default();
    for r in reply[HEADER..].chunks_exact(ROW) {
        let i = u32::from_le_bytes(r[60..64].try_into().ok()?) as usize;
        if i >= count || outcomes[i] != 0 {
            return None;
        }
        let f = Fragment::decode(&body[i * WIDTH..(i + 1) * WIDTH])?;
        if f.key().kind != 16 || f.identity() != r[..58] {
            return None;
        }
        match (r[58], r[59]) {
            (1 | 2, 0) | (3, 3) | (5, 5) => (),
            (4, 4) | (7, 7) => result.conflict = true,
            (8, 8) if f.operation() == Operation::Verify => (),
            _ => return None,
        }
        outcomes[i] = r[58];
    }
    for &code in &outcomes[..count] {
        match code {
            1 | 2 if result.missing == 0 => result.stored += 1,
            8 => result.missing += 1,
            3 | 5 => {
                result.waiting = result.missing == 0;
                break;
            }
            _ => break,
        }
    }
    Some(result)
}
impl RangeResult {
    // Combine in logical order, regardless of arrival order. Anything
    // after a hole that is not part of the same missing run is rechecked.
    fn followed_by(mut self, other: Self, width: u8) -> Self {
        self.conflict |= other.conflict;
        if self.stored == width {
            self.stored += other.stored;
            self.missing = other.missing;
            self.waiting = other.waiting;
        } else if self.stored + self.missing == width && other.stored == 0 {
            self.missing += other.missing;
        }
        self
    }
}
#[derive(Default)]
struct Adjacent {
    available: u8,
    width: u8,
    pending: Option<Attempt>,
    staged: Option<RangeResult>,
    wire: Vec<u8>,
}
/// A single authorized AFQ1 pass. The caller owns both large
/// buffers. Retain the original object until the flash claim closes, even
/// when an intervening eviction has invalidated the frozen intervals.
pub struct LossPass<'a> {
    routes: [Route; 2],
    delivery: LossDelivery<'a>,
    access: LossAccess,
    binding: Binding,
    object: &'a mut [u8; 2944],
    progress: Option<(Key, Progress)>,
    details: Option<Key>,
    adjacent: Adjacent,
    missing: u8,
    deferred: bool,
    pending: Option<Attempt>,
    settled: bool,
    wire: Vec<u8>,
}
impl LossPass<'_> {
    pub fn pending(&self) -> Option<Attempt> {
        self.pending.or(self.adjacent.pending)
    }
    pub fn pending_for(&self, worker: u8) -> Option<Attempt> {
        self.pending
            .filter(|x| x.worker == worker)
            .or_else(|| self.adjacent.pending.filter(|x| x.worker == worker))
    }
    pub fn can_extend(&self) -> bool {
        self.adjacent.available != 0
            && self.pending_for(0).is_some()
            && self.adjacent.pending.is_none()
    }
    #[cfg(any(test, target_os = "espidf", feature = "host-transport"))]
    pub(crate) fn authorized(&self, access: Option<LossAccess>) -> bool {
        access == Some(self.access)
    }
    #[cfg(any(test, target_os = "espidf", feature = "host-transport"))]
    pub(crate) fn waiting(&self) -> bool {
        self.deferred
            || self
                .progress
                .as_ref()
                .is_some_and(|(_, v)| matches!(v.status(), Status::Waiting | Status::Stored))
    }
    pub fn settled(&self) -> bool {
        self.settled
    }
}
impl<D, S, F: Flash> Running<'_, D, S, F> {
    pub fn local_loss_debt(
        &mut self,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<Debt, Failure<F::Error>> {
        Ok(self.journal.store.loss_debt(d, p)?)
    }
    pub fn open_loss_pass<'a>(
        &mut self,
        area: [u8; 24],
        access: LossAccess,
        resume: bool,
        buffers: &'a mut [[u8; 2944]; 2],
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<LossPass<'a>, Failure<F::Error>> {
        let j = &mut self.journal;
        let [snapshot, object] = buffers;
        let binding = j.directory.delivery_binding().ok_or(Failure::Mismatch)?;
        let delivery = j.directory.manifest_update(&mut j.store, |s, _| {
            if resume {
                LossDelivery::resume(s, area, access, snapshot, d, p)
            } else {
                LossDelivery::reserve(s, area, access, snapshot, d, p)
            }
        })?;
        Ok(LossPass {
            routes: [Route::Postgres; 2],
            delivery,
            access,
            binding,
            object,
            progress: None,
            details: None,
            adjacent: Adjacent::default(),
            missing: 0,
            deferred: false,
            pending: None,
            settled: false,
            wire: Vec::new(),
        })
    }
    pub fn prepare_loss_pass(
        &mut self,
        q: &mut LossPass<'_>,
        live: Option<LossAccess>,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<bool, Failure<F::Error>> {
        if q.pending().is_some() || q.settled {
            return Err(Failure::Mismatch);
        }
        let j = &mut self.journal;
        j.directory
            .manifest_update(&mut j.store, |s, _| q.delivery.step(s, live, d, p))
    }
    fn begin_loss(
        &mut self,
        q: &mut LossPass<'_>,
        a: Attempt,
        mut active: impl FnMut() -> Option<(Attempt, LossAccess)>,
        wire: &mut [u8],
        work: Scratch<'_>,
    ) -> Result<usize, Failure<F::Error>> {
        wire.fill(0);
        if q.pending().is_some()
            || q.settled
            || self.next_delivery_generation() != Some(a.batch_generation)
        {
            return Err(Failure::Mismatch);
        }
        let live = active().filter(|v| v.0 == a).map(|v| v.1);
        let (index, obj) = q.delivery.next_object(
            &mut self.journal.store,
            live,
            q.object,
            work.descriptor,
            work.page,
        )?;
        let key = obj.key();
        if key.kind == 16 {
            use atomfast_core::{
                batch,
                exchange::{Operation, HEADER},
                fragment::WIDTH,
            };
            let j = &mut self.journal;
            let operation = if q.missing == 0 {
                Operation::Verify
            } else {
                Operation::Insert
            };
            let end = if q.missing == 0 {
                wire.len()
            } else {
                wire.len().min(HEADER + usize::from(q.missing) * WIDTH)
            };
            let n = q.delivery.detail_range(
                &mut j.store,
                live,
                index,
                operation,
                &mut wire[HEADER..end],
                work.descriptor,
                work.page,
            )?;
            let mut extra = if q.missing == 0 {
                44
            } else {
                q.missing.saturating_sub(n as u8)
            };
            if a.worker != 0
                || extra == 0
                || n * WIDTH + HEADER != wire.len()
                || !q
                    .delivery
                    .can_extend(&mut j.store, n, work.descriptor, work.page)?
            {
                extra = 0;
            }
            let size = HEADER + n * WIDTH;
            wire[..HEADER]
                .copy_from_slice(&batch::request_header(&a, n, size).ok_or(Failure::Mismatch)?);
            j.directory.manifest_update(&mut j.store, |s, b| {
                if b != q.binding {
                    return Err(StorageError::Dependencies);
                }
                s.claim_manifest(
                    b,
                    &a,
                    index,
                    &wire[..size],
                    || active() == Some((a, q.access)),
                    work,
                )
            })?;
            q.pending = Some(a);
            q.details = Some(key);
            q.adjacent.available = extra;
            q.adjacent.width = n as u8;
            q.missing = 0;
            q.deferred = false;
            return Ok(size);
        }
        let mut t = match &q.progress {
            Some((_, progress)) => progress.resume(q.binding, obj).ok_or(Failure::Mismatch)?,
            None => Transfer::new(q.binding, obj),
        };
        if matches!(t.status(), Status::Waiting | Status::Stored) {
            t.recheck()
        }
        let n = self.reserve_loss_manifest(
            &mut q.delivery,
            q.access,
            &mut t,
            index,
            a,
            active,
            wire,
            work,
        )?;
        q.pending = Some(a);
        q.progress = Some((key, t.progress()));
        Ok(n)
    }
    /// Accept the decoded transport body only for the outstanding attempt.
    /// A missing body must still close the durable claim.
    fn finish_loss(
        &mut self,
        q: &mut LossPass<'_>,
        a: Attempt,
        wire: &[u8],
        reply: Option<&[u8]>,
        mut active: impl FnMut() -> Option<(Attempt, LossAccess)>,
        work: Scratch<'_>,
    ) -> Result<Reception, Failure<F::Error>> {
        if q.pending_for(a.worker) != Some(a) {
            return Ok(Reception::Stale);
        }
        if let Some(first) = q.details {
            let j = &mut self.journal;
            let parsed = reply.and_then(|r| range_result(&a, wire, r));
            let accepted = j.directory.manifest_update(&mut j.store, |s, b| {
                if b != q.binding {
                    return Err(StorageError::Dependencies);
                }
                s.close_manifest(
                    b,
                    &a,
                    wire,
                    reply.filter(|_| parsed.is_some()),
                    || active() == Some((a, q.access)),
                    Scratch {
                        descriptor: work.descriptor,
                        page: work.page,
                        pair: work.pair,
                        patches: work.patches,
                    },
                )
            })?;
            let second = q.adjacent.pending == Some(a);
            if second {
                q.adjacent.pending = None;
            } else {
                q.pending = None;
            }
            q.adjacent.available = 0;
            let result = parsed.filter(|_| accepted).unwrap_or(RangeResult {
                conflict: true,
                ..Default::default()
            });
            if q.pending().is_some() {
                let lost = result.conflict;
                q.adjacent.staged = Some(result);
                return Ok(if lost {
                    Reception::Lost
                } else {
                    Reception::Processed
                });
            }
            q.details = None;
            let result = match q.adjacent.staged.take() {
                Some(prev) if second => prev.followed_by(result, q.adjacent.width),
                Some(prev) => result.followed_by(prev, q.adjacent.width),
                None => result,
            };
            if result.conflict {
                return Ok(Reception::Lost);
            }
            let auth = (active() == Some((a, q.access))).then_some(q.access);
            j.directory.manifest_update(&mut j.store, |s, _| {
                q.delivery
                    .advance_range(s, auth, first, result.stored, work.descriptor, work.page)
            })?;
            q.missing = result.missing;
            q.deferred = result.waiting;
            return Ok(Reception::Processed);
        }
        let (key, progress) = q.progress.as_ref().ok_or(Failure::Mismatch)?;
        let len = match key.kind {
            15 => 2944,
            16 => 64,
            17 => 72,
            _ => return Err(Failure::Mismatch),
        };
        let obj = Object::new(*key, &q.object[..len]).ok_or(Failure::Mismatch)?;
        let mut t = progress.resume(q.binding, obj).ok_or(Failure::Mismatch)?;
        let mut live = || active().filter(|v| v.1 == q.access).map(|v| v.0);
        let accepted = self.finish_manifest(
            &mut t,
            a,
            wire,
            reply,
            &mut live,
            Scratch {
                descriptor: work.descriptor,
                page: work.page,
                pair: work.pair,
                patches: work.patches,
            },
        )?;
        q.pending = None;
        let status = t.status();
        let summary = key.kind == 15;
        if accepted && (status == Status::Witnessed || (!summary && status == Status::Stored)) {
            let auth = (live() == Some(a)).then_some(q.access);
            let j = &mut self.journal;
            q.progress = None;
            j.directory.manifest_update(&mut j.store, |s, _| {
                if summary {
                    q.delivery.settle(s, auth, &t, work.descriptor, work.page)
                } else {
                    q.delivery.advance(s, auth, &t, work.descriptor, work.page)
                }
            })?;
            q.settled = summary;
        } else {
            q.progress = Some((*key, t.progress()));
        }
        Ok(if accepted && status != Status::Conflict {
            Reception::Processed
        } else {
            Reception::Lost
        })
    }
}

impl<D, S, F: Flash> Running<'_, D, S, F> {
    pub fn loss_request(
        &mut self,
        q: &mut LossPass<'_>,
        a: Attempt,
        active: impl FnMut() -> Option<(Attempt, LossAccess)>,
        work: Scratch<'_>,
    ) -> Result<Packet, Failure<F::Error>> {
        self.loss_request_bounded(q, a, active, work, 44, Route::Postgres)
    }
    pub(crate) fn loss_request_bounded(
        &mut self,
        q: &mut LossPass<'_>,
        a: Attempt,
        active: impl FnMut() -> Option<(Attempt, LossAccess)>,
        work: Scratch<'_>,
        limit: u8,
        route: Route,
    ) -> Result<Packet, Failure<F::Error>> {
        use atomfast_core::{
            batch,
            exchange::{Operation, HEADER},
            fragment::WIDTH,
        };
        let mut active = active;
        if a.worker > 1 || q.pending_for(a.worker).is_some() {
            return Err(Failure::Mismatch);
        }
        q.routes[usize::from(a.worker)] = route;
        let extend = q.pending().is_some();
        let limit = if extend {
            if !q.can_extend()
                || a.worker != 1
                || self.next_delivery_generation() != Some(a.batch_generation)
            {
                return Err(Failure::Mismatch);
            }
            limit.min(q.adjacent.available)
        } else {
            limit
        };
        let capacity = HEADER + usize::from(limit.min(44)) * WIDTH;
        // Reserve transport and recovery copies before committing the claim.
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(capacity)
            .map_err(|_| Failure::Mismatch)?;
        bytes.resize(capacity, 0);
        if extend {
            let base = q.details.ok_or(Failure::Mismatch)?;
            let index = u32::try_from(base.id)
                .ok()
                .and_then(|id| id.checked_add(u32::from(q.adjacent.width)))
                .ok_or(Failure::Mismatch)?;
            let op = if q.wire[HEADER + 45] == 1 {
                Operation::Insert
            } else {
                Operation::Verify
            };
            q.adjacent.wire.clear();
            q.adjacent
                .wire
                .try_reserve_exact(capacity)
                .map_err(|_| Failure::Mismatch)?;
            let live = active().filter(|v| v.0 == a).map(|v| v.1);
            let j = &mut self.journal;
            let n = q.delivery.detail_range(
                &mut j.store,
                live,
                index,
                op,
                &mut bytes[HEADER..],
                work.descriptor,
                work.page,
            )?;
            bytes.truncate(HEADER + n * WIDTH);
            let header = batch::request_header(&a, n, bytes.len()).ok_or(Failure::Mismatch)?;
            bytes[..HEADER].copy_from_slice(&header);
            j.directory.manifest_update(&mut j.store, |s, b| {
                if b != q.binding {
                    return Err(StorageError::Dependencies);
                }
                s.claim_manifest(
                    b,
                    &a,
                    index,
                    &bytes,
                    || active() == Some((a, q.access)),
                    work,
                )
            })?;
            q.adjacent.available = 0;
            q.adjacent.pending = Some(a);
            q.adjacent.wire.extend_from_slice(&bytes);
            return Ok(Packet {
                binding: q.binding,
                bytes,
            });
        }
        q.wire.clear();
        q.wire
            .try_reserve_exact(capacity)
            .map_err(|_| Failure::Mismatch)?;
        let n = self.begin_loss(q, a, active, &mut bytes, work)?;
        bytes.truncate(n);
        q.wire.extend_from_slice(&bytes);
        Ok(Packet {
            binding: q.binding,
            bytes,
        })
    }
    pub fn loss_reply(
        &mut self,
        q: &mut LossPass<'_>,
        a: Attempt,
        envelope: Option<&[u8]>,
        mut active: impl FnMut() -> Option<(Attempt, LossAccess)>,
        work: Scratch<'_>,
    ) -> Result<Reception, Failure<F::Error>> {
        if q.pending_for(a.worker) != Some(a) {
            return Ok(Reception::Stale);
        }
        let second = q.adjacent.pending == Some(a);
        let mut wire = core::mem::take(if second {
            &mut q.adjacent.wire
        } else {
            &mut q.wire
        });
        let count = usize::from(wire[123]);
        let body = envelope.and_then(|b| {
            q.routes[usize::from(a.worker)]
                .payload(Some(&a), &a, count, b)
                .ok()
                .flatten()
        });
        let result = self.finish_loss(q, a, &wire, body, &mut active, work);
        if q.pending_for(a.worker).is_none() {
            wire.fill(0);
            wire.clear();
        }
        if second {
            q.adjacent.wire = wire;
        } else {
            q.wire = wire;
        }
        result
    }
}

#[cfg(any(test, target_os = "espidf", feature = "host-transport"))]
impl<'a> LossPass<'a> {
    pub(crate) fn disconnect(&mut self) {
        // Never carry a missing-part decision or transport bytes to a new grant.
        self.progress = None;
        self.missing = 0;
        self.deferred = false;
        self.object.fill(0);
    }
    pub(crate) fn release(self) -> (&'a mut [u8; 2944], &'a mut [u8; 2944]) {
        (self.delivery.release(), self.object)
    }
}
#[cfg(any(test, target_os = "espidf", feature = "host-transport"))]
impl<D, S, F: Flash> Running<'_, D, S, F> {
    pub(crate) fn still_pinned(
        &mut self,
        q: &LossPass<'_>,
        area: [u8; 24],
        epoch: u64,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<bool, Failure<F::Error>> {
        Ok(q.access.epoch == epoch
            && self.journal.directory.delivery_binding() == Some(q.binding)
            && q.delivery.pinned(area, self.local_loss_debt(d, p)?.pinned))
    }
    pub(crate) fn auto_loss_pass<'a>(
        &mut self,
        area: [u8; 24],
        epoch: u64,
        slot: &mut Option<&'a mut [u8; 2944]>,
        out: &mut Option<&'a mut [u8; 2944]>,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<Option<(LossPass<'a>, LossAccess)>, Failure<F::Error>> {
        let j = &mut self.journal;
        let binding = j.directory.delivery_binding().ok_or(Failure::Mismatch)?;
        if out.is_none() {
            return Err(Failure::Mismatch);
        }
        let Some((delivery, access)) = j.directory.manifest_update(&mut j.store, |s, _| {
            LossDelivery::automatic(s, area, epoch, slot, d, p)
        })?
        else {
            return Ok(None);
        };
        Ok(Some((
            LossPass {
                routes: [Route::Postgres; 2],
                delivery,
                access,
                binding,
                object: out.take().ok_or(Failure::Mismatch)?,
                progress: None,
                details: None,
                adjacent: Adjacent::default(),
                missing: 0,
                deferred: false,
                pending: None,
                settled: false,
                wire: Vec::new(),
            },
            access,
        )))
    }
}

#[cfg(test)]
#[test]
fn decoder_is_bound_to_route_and_attempt() {
    let a = Attempt {
        target: [1; 24],
        worker: 0,
        session: [2; 24],
        grant: [3; 24],
        attempt: [4; 24],
        database_generation: 5,
        binding_revision: 6,
        batch_generation: 7,
    };
    let mut body = a.response_header(1).unwrap().to_vec();
    body.extend_from_slice(&[0; atomfast_core::exchange::ROW]);
    let mut sql = b"2\0\0\0\x04D\0\0\0\xca\0\x01\0\0\0\xc0".to_vec();
    sql.extend_from_slice(&body);
    sql.extend_from_slice(b"C\0\0\0\x09CALL\0Z\0\0\0\x05I");
    let mut http =
        b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 192\r\n\r\n"
            .to_vec();
    http.extend_from_slice(&body);
    let other = Attempt { worker: 1, ..a };
    for (route, ok, wrong) in [(Route::Postgres, &sql, &http), (Route::Http, &http, &sql)] {
        assert_eq!(
            route.payload(Some(&a), &a, 1, ok),
            Ok(Some(body.as_slice()))
        );
        for (live, wire) in [(None, ok), (Some(&other), ok), (Some(&a), wrong)] {
            assert!(!matches!(route.payload(live, &a, 1, wire), Ok(Some(_))));
        }
    }
}
