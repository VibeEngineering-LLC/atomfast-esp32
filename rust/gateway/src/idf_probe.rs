//! One network thread with up to two independently admitted connections. Only a flush receives a mailbox. Network I/O never borrows flash.
use super::Owner;
use crate::{
    afm_store::{
        batch::{BootBuffers, Scratch},
        Descriptor,
    },
    cold::dispatch::{Flush, FlushBuffers, Reception},
    pg_bridge::{Mailbox, Worker},
    pg_pair::{LossQueue, LossTurn, Pair},
};
use crate::{
    batch_socket::{Duplex, Pinned},
    idf_access::ClientIdentity,
    idf_batch_tls::{Identity, Opening},
    pg_config::Endpoint,
    pg_control::{Action, ResultCode as Code, Ticket},
};
use atomfast_core::{
    afm::Page,
    pg::probe::{self, Phase},
};
use core::{
    ffi::CStr,
    sync::atomic::{AtomicBool, Ordering},
};
use std::{
    io::{self, Read, Write},
    sync::{
        mpsc::{self, Receiver, TryRecvError},
        Arc,
    },
    thread,
    time::Duration,
};

use atomfast_core::pg::grant::{Discovery, Grant, Scope};

struct Enrollment {
    expected: Option<Scope>,
    instance: [u8; 24],
    offer: mpsc::SyncSender<Grant>,
}

pub(super) struct Delivery {
    ep: Endpoint,
    bounds: (i64, i64),
    scope: Option<Scope>,
    area: Option<[u8; 24]>,
    publish: Option<mpsc::SyncSender<Pair>>,
    enrollment: Option<Enrollment>,
    result: mpsc::SyncSender<(Code, Option<Scope>)>,
}

pub(super) fn deliver(
    request: crate::network_worker::Request<std::vec::Vec<Delivery>>,
    state: impl FnMut() -> (u32, Option<u64>),
) {
    // Dropping the reply sender on cancellation/expiry reports Network.
    // No result can be mistaken for a reply to a later request.
    let epoch = request.epoch;
    if let Some(Some((slot, result))) = request.perform(state, |mut slot, end, stop| {
        let work = slot.first_mut()?;
        let mut mismatch = None;
        let code = run(
            epoch,
            &mut mismatch,
            &work.ep,
            work.bounds,
            end,
            stop,
            work.scope,
            work.area,
            work.publish.take(),
            work.enrollment.take(),
        )
        .err()
        .unwrap_or(Code::Ok);
        Some((slot, (code, mismatch)))
    }) {
        let _ = slot[0].result.try_send(result);
    }
}

struct Job {
    offer: Option<Receiver<Grant>>,
    ticket: Ticket,
    clock: crate::wall::SessionTime,
    start: u64,
    end: u64,
    stop: Arc<AtomicBool>,
    rx: Receiver<(Code, Option<Scope>)>,
    ready: Receiver<Pair>,
    mail: Option<Pair>,
    inserted: u64,
    loss_area: Option<[u8; 24]>,
}
pub(super) struct Service<'a> {
    job: Option<Job>,
    seen: Option<u64>,
    endpoint: Option<Endpoint>,
    work: BootBuffers<'a>,
    storage: FlushBuffers<'a>,
    flush: Option<Flush<'a>>,
    storage_fault: bool,
    losses: LossQueue<'a>,
}
impl<'a> Service<'a> {
    pub fn new(
        work: BootBuffers<'a>,
        storage: &'a mut [[u8; 1024]; 2],
        losses: &'a mut [[u8; 2944]; 2],
    ) -> Self {
        Self {
            job: None,
            seen: None,
            endpoint: None,
            work,
            storage: FlushBuffers::new(storage),
            flush: None,
            storage_fault: false,
            losses: LossQueue::new(losses),
        }
    }
    fn abort(
        &mut self,
        owner: &mut Owner<'_>,
        descriptor: &mut Descriptor,
        page: &mut Page,
        keep_cursor: bool,
    ) -> bool {
        if let Some(j) = self.job.as_mut() {
            j.stop.store(true, Ordering::Release);
            j.mail = None;
        }
        if self.storage_fault {
            return false;
        }
        let work = Scratch {
            descriptor,
            page,
            pair: self.work.pair,
            patches: self.work.patches,
        };
        let closed = if keep_cursor {
            self.losses.suspend(owner, work)
        } else {
            self.losses.abort(owner, work)
        };
        if closed.is_err() {
            self.storage_fault = true;
            return false;
        }
        if let Some(q) = self.flush.as_mut() {
            while let Some(a) = q.pending() {
                let w = Scratch {
                    descriptor,
                    page,
                    pair: self.work.pair,
                    patches: self.work.patches,
                };
                self.storage_fault = !matches!(
                    owner.flush_reply(q, a, None, || None, w),
                    Ok(Reception::Lost)
                );
                if self.storage_fault {
                    return false;
                }
            }
        }
        true
    }
    // Revoke the worker before a changed clock is committed to flash.
    // The owner closes an outstanding claim as lost on its next turn.
    pub fn stop_for_clock_change(&self) {
        if let Some(job) = &self.job {
            job.stop.store(true, Ordering::Release);
        }
    }
    pub fn cancel(&mut self, owner: &mut Owner<'_>, descriptor: &mut Descriptor, page: &mut Page) {
        self.abort(owner, descriptor, page, false);
        if let Some(g) = self.seen.take() {
            owner.pg_worker(owner.boot(), g, false);
        }
        self.endpoint = None;
    }
    pub fn invalidate_if_changed(
        &mut self,
        owner: &mut Owner<'_>,
        descriptor: &mut Descriptor,
        page: &mut Page,
    ) {
        if self
            .job
            .as_ref()
            .is_some_and(|j| !j.stop.load(Ordering::Acquire) && !owner.pg_current(j.ticket))
        {
            self.cancel(owner, descriptor, page);
        }
    }
    pub fn turn(
        &mut self,
        network: &super::ntp::Service,
        now: u64,
        owner: &mut Owner<'_>,
        scratch: &mut [u8],
        page: &mut Page,
        descriptor: &mut Descriptor,
    ) {
        if let Some(j) = &mut self.job {
            let ticket = j.ticket;
            let elapsed_ms = elapsed(j.start, now);
            let active = owner.pg_current(ticket);
            let terminal = match j.rx.try_recv() {
                Ok(code) => Some(code),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some((Code::Network, None)),
            };
            let result =
                if !active || j.stop.load(Ordering::Acquire) || !j.clock.valid(owner.wall(), now) {
                    Code::Network
                } else if let Some((code, _)) = terminal {
                    code
                } else if ticket.action() == Action::Connect {
                    let Some(grant) = j.offer.as_ref().and_then(|rx| rx.try_recv().ok()) else {
                        return;
                    };
                    let tick = || {
                        remaining(j.end, &j.stop)
                            .ok()
                            .map(|d| j.end - d.as_micros() as u64)
                    };
                    if tick().and_then(|t| grant.live_scope(t)).is_none() {
                        Code::Auth
                    } else if self.flush.as_ref().is_some_and(|q| q.pending().is_some()) {
                        Code::Storage
                    } else if owner.pg_bind(ticket, grant, tick, descriptor, page).is_ok() {
                        if let Some(previous) = self.flush.take() {
                            self.storage = previous.into_buffers();
                        }
                        Code::Ok
                    } else {
                        Code::Storage
                    }
                } else if ticket.action() == Action::Flush {
                    if j.mail.is_none() {
                        j.mail = j.ready.try_recv().ok();
                    }
                    let Some(mail) = j.mail.as_mut() else { return };
                    let Some(q) = self.flush.as_mut() else { return };
                    let work = Scratch {
                        descriptor,
                        page,
                        pair: self.work.pair,
                        patches: self.work.patches,
                    };
                    let tick = || remaining(j.end, &j.stop).map(|d| j.end - d.as_micros() as u64);
                    if let Some(area) = j.loss_area {
                        match mail.drive_mixed(
                            owner,
                            q,
                            &mut self.losses,
                            area,
                            ticket.generation(),
                            tick,
                            work,
                        ) {
                            Ok((n, state)) => {
                                j.inserted = j.inserted.saturating_add(n);
                                match state {
                                    LossTurn::More => return,
                                    LossTurn::Done => Code::Ok,
                                    LossTurn::Deferred => Code::Server,
                                }
                            }
                            Err(e) => e,
                        }
                    } else {
                        match mail.drive(owner, q, tick, work) {
                            Ok(None) => return,
                            Ok(Some((n, ok))) => {
                                j.inserted = j.inserted.saturating_add(n);
                                if ok && q.more() {
                                    return;
                                }
                                if ok {
                                    Code::Ok
                                } else {
                                    Code::Server
                                }
                            }
                            Err(e) => e,
                        }
                    }
                } else {
                    return;
                };
            let inserted = j.inserted;
            // Retryable session failures retain only the local position.
            // Explicit cancellation and authorization failures discard it.
            let keep_cursor =
                j.loss_area.is_some() && matches!(result, Code::Network | Code::Server);
            let code = if self.abort(owner, descriptor, page, keep_cursor) {
                result
            } else {
                Code::Storage
            };
            if active {
                let reported = matches!(code, Code::Conflict)
                    && terminal
                        .and_then(|(_, s)| s)
                        .is_some_and(|s| owner.pg_conflict(ticket, s, elapsed_ms, now));
                if !reported {
                    owner.pg_finish_at(ticket, code, elapsed_ms, inserted, now, jitter());
                }
            }
            if terminal.is_none() {
                return;
            }
            self.job = None;
            self.seen = None;
        }
        if self.storage_fault {
            return;
        }
        let Some(g) = owner.active().map(|v| v.generation) else {
            return;
        };
        // Avoid reopening flash settings every turn while offline.
        if !owner.wall().synced() {
            self.cancel(owner, descriptor, page);
            return;
        }
        if self.seen != Some(g) {
            self.endpoint = owner.probe_endpoint(scratch, page);
            self.seen = Some(g);
        }
        let Some(ep) = &self.endpoint else { return };
        let end = now.saturating_add(u64::from(ep.timeout) * 1_000_000);
        let Some(clock) = owner.wall().session(now, end) else {
            self.cancel(owner, descriptor, page);
            return;
        };
        // Leave queued tests/flushes untouched when SNTP is due first.
        if !network.admits(end) {
            return;
        }
        let scope = owner.grant_scope(0);
        let checked = owner.pg_check_destination(now);
        if ep.raw && checked && self.flush.is_none() && owner.local_records() > 0 {
            self.flush = owner.prepare_flush(&mut self.storage, page, ep.rows, ep.bytes, now);
        }
        let enabled =
            ep.raw && checked && self.flush.as_ref().is_some_and(|q| q.pending().is_none());
        if enabled {
            if !owner.pg_worker(owner.boot(), g, true) {
                return;
            }
        } else if !owner.pg_probe_ready(owner.boot(), g) {
            return;
        }
        if ep.raw && checked {
            owner.pg_poll_enabled(
                now,
                ep.period,
                jitter,
                (enabled && ep.losses).then_some((&mut *descriptor, &mut *page)),
            );
        }
        let Some(ticket) = owner.pg_take() else {
            return;
        };
        let flush = ticket.action() == Action::Flush;
        if flush
            && (!enabled
                || !self.flush.as_mut().is_some_and(|q| {
                    q.restart_with_event_source(ep.rows, ep.bytes, ep.event_source)
                }))
        {
            owner.pg_finish_at(ticket, Code::Unsupported, 0, 0, now, jitter());
            return;
        }
        if flush
            && !self
                .flush
                .as_mut()
                .is_some_and(|q| owner.freeze_delivery(q, page).is_ok())
        {
            owner.pg_finish_at(ticket, Code::Storage, 0, 0, now, jitter());
            return;
        }
        let area = self.flush.as_ref().and_then(|q| q.accounting_area());
        let loss_area = area.filter(|_| flush && ep.losses);
        let ep = self.endpoint.take().unwrap();

        let (enrollment, offer) = if ticket.action() == Action::Connect {
            let (tx, rx) = mpsc::sync_channel(1);
            (
                Some(Enrollment {
                    expected: owner.pg_switch_target(ticket),
                    instance: owner.journal.instance(),
                    offer: tx,
                }),
                Some(rx),
            )
        } else {
            (None, None)
        };
        let (publish, ready) = mpsc::sync_channel(1);
        let stop = Arc::new(AtomicBool::new(false));

        let (tx, rx) = mpsc::sync_channel(1);
        let delivery = Delivery {
            ep,
            bounds: clock.bounds(),
            scope: if enrollment.is_some() { None } else { scope },
            area,
            publish: flush.then_some(publish),
            enrollment,
            result: tx,
        };
        if network.offer(end, stop.clone(), delivery).is_err() {
            self.seen = None;
            owner.pg_finish_at(ticket, Code::Memory, 0, 0, now, jitter());
        } else {
            self.job = Some(Job {
                offer,
                ticket,
                clock,
                start: now,
                end,
                stop,
                rx,
                ready,
                mail: None,
                inserted: 0,
                loss_area,
            })
        }
    }
}
fn jitter() -> u8 {
    // SAFETY: same radio preconditions as the session challenge. The
    // scheduling offset need not be secret. Zero selects the lower bound.
    unsafe { crate::idf_identity::random::<4>() }.map_or(0, |v| v[0])
}
fn elapsed(start: u64, t: u64) -> u32 {
    (t.saturating_sub(start) / 1000).min(u32::MAX as u64) as u32
}
fn remaining(end: u64, stop: &AtomicBool) -> Result<Duration, Code> {
    if stop.load(Ordering::Acquire) {
        return Err(Code::Network);
    }
    // SAFETY: this worker starts only after initialization of the SDK timer.
    let now =
        u64::try_from(unsafe { esp_idf_sys::esp_timer_get_time() }).map_err(|_| Code::Network)?;
    if now >= end {
        return Err(Code::Network);
    }
    Ok(Duration::from_micros(end - now))
}
fn pump(
    end: u64,
    stop: &AtomicBool,
    n: usize,
    mut step: impl FnMut(usize) -> io::Result<usize>,
) -> Result<(), Code> {
    let mut i = 0;
    while i < n {
        remaining(end, stop)?;
        match step(i) {
            Ok(k) if k > 0 && k <= n - i => i += k,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                thread::sleep(Duration::from_millis(2))
            }
            _ => return Err(Code::Network),
        }
    }
    Ok(())
}
fn name(bytes: &[u8]) -> Result<&str, Code> {
    CStr::from_bytes_until_nul(bytes)
        .ok()
        .and_then(|s| s.to_str().ok())
        .ok_or(Code::Identity)
}
fn run(
    epoch: u32,
    mismatch: &mut Option<Scope>,
    ep: &Endpoint,
    bounds: (i64, i64),
    end: u64,
    stop: &AtomicBool,
    scope: Option<atomfast_core::pg::grant::Scope>,
    area: Option<[u8; 24]>,
    publish: Option<mpsc::SyncSender<Pair>>,
    enrollment: Option<Enrollment>,
) -> Result<(), Code> {
    let host = name(&ep.host)?;
    let authority = std::format!("{host}:{}", ep.port);
    if enrollment.is_some() && (scope.is_some() || publish.is_some()) {
        return Err(Code::Identity);
    }
    let (route, ids) = ClientIdentity::load(host, ep.port).ok_or(Code::Identity)?;
    if let Pinned::Service(second_port) = route {
        // The service authenticates an already bound instance. It does not
        // implement PostgreSQL discovery or authorize an implicit rebind.
        if enrollment.is_some() {
            return Err(Code::Unsupported);
        }
        let scope = scope.ok_or(Code::Identity)?;
        let secondary = second_port.map(|p| std::format!("{host}:{p}"));
        let connect = |peer, port, worker| {
            let stream = authenticated(epoch, ep, peer, port, route, &ids, bounds, end, stop)?;
            crate::pg_bridge::service_pair(
                stream,
                Scope { worker, ..scope },
                challenge()?,
                area,
                end,
                || {
                    remaining(end, stop)
                        .ok()
                        .map(|d| end - d.as_micros() as u64)
                },
                || thread::sleep(Duration::from_millis(2)),
            )
            .map_err(|e| match e.kind() {
                io::ErrorKind::InvalidData => Code::Protocol,
                io::ErrorKind::InvalidInput => Code::Identity,
                _ => Code::Network,
            })
        };
        let (mail, first) = connect(&authority, ep.port, 0)?;
        let second = match (secondary.as_deref(), second_port) {
            (Some(peer), Some(port)) => Some(connect(peer, port, 1)?),
            _ => None,
        };
        drop(ids);
        let Some(tx) = publish else { return Ok(()) };
        return drive(tx, mail, first, second, end, stop);
    }
    let first = open(
        epoch,
        ep,
        &authority,
        &ids,
        bounds,
        end,
        stop,
        scope,
        area,
        publish.is_none().then_some(mismatch),
        enrollment,
    )?;
    let Some(tx) = publish else { return Ok(()) };
    let (mail, first) = first.ok_or(Code::Auth)?;
    let s = scope.ok_or(Code::Auth)?;
    let second = open(
        epoch,
        ep,
        &authority,
        &ids,
        bounds,
        end,
        stop,
        Some(atomfast_core::pg::grant::Scope { worker: 1, ..s }),
        area,
        None,
        None,
    )?;
    drop(ids);
    drive(tx, mail, first, second, end, stop)
}
fn drive<T: Duplex>(
    tx: mpsc::SyncSender<Pair>,
    mail: Mailbox,
    mut first: Worker<T>,
    second: Option<(Mailbox, Worker<T>)>,
    end: u64,
    stop: &AtomicBool,
) -> Result<(), Code> {
    let (other, mut second) = match second {
        Some((mail, worker)) => (Some(mail), Some(worker)),
        None => (None, None),
    };
    let mut buffers = std::vec::Vec::new();
    buffers.try_reserve_exact(2).map_err(|_| Code::Memory)?;
    buffers.resize_with(2, || [0u8; crate::batch_http::RESPONSE]);
    let rx: &mut [[u8; crate::batch_http::RESPONSE]; 2] = buffers
        .as_mut_slice()
        .try_into()
        .map_err(|_| Code::Memory)?;
    tx.try_send(Pair::new(mail, other))
        .map_err(|_| Code::Network)?;
    let tick = || {
        remaining(end, stop)
            .ok()
            .map(|d| end - d.as_micros() as u64)
    };
    let pause = || thread::sleep(Duration::from_millis(2));
    loop {
        let progress = match second.as_mut() {
            Some(other) => crate::pg_bridge::step_pair(&mut first, other, tick, pause, rx),
            None => first.step(tick, pause, &mut rx[0]),
        }
        .map_err(|_| Code::Network)?;
        if !progress {
            pause();
        }
    }
}
fn authenticated<'a>(
    epoch: u32,
    ep: &'a Endpoint,
    authority: &'a str,
    port: u16,
    route: Pinned,
    ids: &ClientIdentity,
    bounds: (i64, i64),
    end: u64,
    stop: &AtomicBool,
) -> Result<crate::idf_batch_tls::Verified<'a>, Code> {
    let host = name(&ep.host)?;
    if !crate::batch_socket::matches_peer(host, authority, port) {
        return Err(Code::Identity);
    }
    let left = || {
        if !super::ntp::current(epoch) {
            return None;
        }
        remaining(end, stop).ok().map(|d| d.as_micros() as u64)
    };
    let ip = super::wait::resolve(host, left).ok_or_else(|| {
        if left().is_some() {
            Code::Dns
        } else {
            Code::Network
        }
    })?;
    let mut tcp = super::wait::connect(ip, port, left).ok_or(Code::Network)?;
    if matches!(route, Pinned::Direct) {
        pump(end, stop, 8, |i| tcp.write(&probe::SSL_REQUEST[i..]))?;
        let mut answer = [0; 1];
        pump(end, stop, 1, |i| tcp.read(&mut answer[i..]))?;
        if answer != [b'S'] {
            return Err(Code::Unsupported);
        }
    }
    let id = Identity {
        ca_der: &ids.ca,
        client_der: &ids.cert,
        key_der: &ids.key,
        dns: CStr::from_bytes_until_nul(&ep.host).map_err(|_| Code::Identity)?,
        authority,
    };
    let mut opening = Opening::begin(tcp, id, Some(bounds), end).ok_or(Code::Identity)?;
    let tls = loop {
        remaining(end, stop)?;
        match opening.poll() {
            Ok(s) => break s,
            Err(None) => return Err(Code::Auth),
            Err(Some(s)) => {
                opening = s;
                thread::sleep(Duration::from_millis(2))
            }
        }
    };
    Ok(tls)
}
fn open<'a>(
    epoch: u32,
    ep: &'a Endpoint,
    authority: &'a str,
    ids: &ClientIdentity,
    bounds: (i64, i64),
    end: u64,
    stop: &AtomicBool,
    scope: Option<atomfast_core::pg::grant::Scope>,
    area: Option<[u8; 24]>,
    mismatch: Option<&mut Option<Scope>>,
    enrollment: Option<Enrollment>,
) -> Result<
    Option<(
        Mailbox,
        Worker<crate::batch_socket::Prepared<crate::idf_batch_tls::Verified<'a>>>,
    )>,
    Code,
> {
    let mut tls = authenticated(
        epoch,
        ep,
        authority,
        ep.port,
        Pinned::Direct,
        ids,
        bounds,
        end,
        stop,
    )?;

    let mut buf = [0; 1024];
    let startup = probe::startup(name(&ep.user)?, name(&ep.db)?, &mut buf).ok_or(Code::Protocol)?;
    pump(end, stop, startup.len(), |i| tls.write(&startup[i..]))?;
    let mut p = probe::Probe::default();
    loop {
        let mut head = [0; 5];
        pump(end, stop, 5, |i| tls.read(&mut head[i..]))?;
        let n = u32::from_be_bytes(head[1..].try_into().unwrap())
            .checked_sub(4)
            .ok_or(Code::Protocol)? as usize;
        let b = buf.get_mut(..n).ok_or(Code::Protocol)?;
        pump(end, stop, n, |i| tls.read(&mut b[i..]))?;
        match p.accept(head[0], b).map_err(|e| match e {
            probe::Fault::Unsupported => Code::Unsupported,
            probe::Fault::Server => Code::Server,
            _ => Code::Protocol,
        })? {
            Phase::SendQuery => {
                pump(end, stop, probe::QUERY.len(), |i| {
                    tls.write(&probe::QUERY[i..])
                })?;
                p.sent();
            }
            Phase::Complete => {
                remaining(end, stop)?;
                let primary = if let Some(e) = &enrollment {
                    let q = Discovery::new(e.instance, challenge()?).ok_or(Code::Identity)?;
                    let discovered = exchange(
                        &mut tls,
                        end,
                        stop,
                        |out| q.encode(out).map(|w| w.len()),
                        |_, b| q.reply(b),
                    )?;
                    if e.expected.is_some_and(|expected| expected != discovered) {
                        return Err(Code::Conflict);
                    }
                    Some(discovered)
                } else {
                    scope
                };
                if let Some(s) = primary {
                    if let (Some(out), None) = (mismatch, &enrollment) {
                        let q = Discovery::new(s.instance, challenge()?).ok_or(Code::Identity)?;
                        let actual = exchange(
                            &mut tls,
                            end,
                            stop,
                            |out| q.encode(out).map(|w| w.len()),
                            |_, b| q.reply(b),
                        )?;
                        if actual != s {
                            *out = Some(actual);
                            return Err(Code::Conflict);
                        }
                    }
                    // Only the issuing session can execute a submitted batch.
                    let grant = match lookup(&mut tls, s, end, stop) {
                        // A site may only have enrolled worker zero. No data
                        // may be sent over a session lacking its own grant.
                        Ok(None) if s.worker == 1 => return Ok(None),
                        r => r?.ok_or(Code::Auth)?,
                    };
                    let until = end.min(grant.deadline());
                    let prepared = crate::batch_socket::Prepared::open(
                        tls,
                        || remaining(until, stop).is_ok(),
                        || thread::sleep(Duration::from_millis(2)),
                    )
                    .map_err(|e| {
                        if e.kind() == io::ErrorKind::InvalidData {
                            Code::Protocol
                        } else {
                            Code::Network
                        }
                    })?;
                    if let Some(e) = enrollment {
                        // Keep this exact prepared connection alive until the owner
                        // commits, cancels or runs out of time. Never open a mailbox.
                        remaining(until, stop)?;
                        e.offer.try_send(grant).map_err(|_| Code::Network)?;
                        while remaining(until, stop).is_ok() {
                            thread::sleep(Duration::from_millis(2));
                        }
                        drop(prepared);
                        return Err(Code::Network);
                    }
                    return Ok(Some(crate::pg_bridge::pair(
                        prepared, grant, s.instance, area, until,
                    )));
                }
                return Ok(None);
            }
            _ => (),
        }
    }
}

fn lookup(
    tls: &mut crate::idf_batch_tls::Verified<'_>,
    scope: atomfast_core::pg::grant::Scope,
    end: u64,
    stop: &AtomicBool,
) -> Result<Option<atomfast_core::pg::grant::Grant>, Code> {
    use atomfast_core::pg::grant::{Decision, Lookup};
    let nonce = challenge()?;
    let now = end - remaining(end, stop)?.as_micros() as u64;
    let request = Lookup::new(scope, nonce, now).ok_or(Code::Identity)?;
    match exchange(
        tls,
        end,
        stop,
        |out| request.encode(out).map(|w| w.len()),
        |now, b| request.decision(now, b),
    )? {
        Decision::Issued(grant) => Ok(Some(grant)),
        Decision::Absent => Ok(None),
    }
}

fn challenge() -> Result<[u8; 24], Code> {
    // SAFETY: the application boot owner keeps the radio active without
    // sleep. random checks SDK readiness before and after generation.
    unsafe { crate::idf_identity::random::<24>() }.ok_or(Code::Identity)
}

fn exchange<T>(
    tls: &mut crate::idf_batch_tls::Verified<'_>,
    end: u64,
    stop: &AtomicBool,
    encode: impl FnOnce(&mut [u8]) -> Option<usize>,
    decode: impl Fn(u64, &[u8]) -> Result<Option<T>, atomfast_core::pg::Error>,
) -> Result<T, Code> {
    use atomfast_core::pg;
    let mut buffer = [0; pg::EXTRA];
    let len = encode(&mut buffer).ok_or(Code::Protocol)?;
    pump(end, stop, len, |i| tls.write(&buffer[i..len]))?;
    let mut n = 0;
    loop {
        let now = end - remaining(end, stop)?.as_micros() as u64;
        match decode(now, &buffer[..n]) {
            Ok(Some(value)) => return Ok(value),
            Err(pg::Error::Destination) => return Err(Code::Conflict),
            Err(pg::Error::Grant) => return Err(Code::Auth),
            Err(_) => return Err(Code::Protocol),
            Ok(None) if n == buffer.len() => return Err(Code::Protocol),
            Ok(None) => (),
        }
        match tls.read(&mut buffer[n..]) {
            Ok(0) => return Err(Code::Network),
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(2))
            }
            Err(_) => return Err(Code::Network),
        }
    }
}
