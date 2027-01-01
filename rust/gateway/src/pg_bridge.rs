//! One mailbox per authenticated session. The network thread never holds
//! journal references. Closing either half invalidates outstanding attempts.
use crate::{
    batch_http,
    batch_socket::{Admission, Connection, Duplex, Prepared},
    cold::dispatch::Route,
    flight::State,
};
use atomfast_core::{
    exchange::Attempt,
    pg::{self, grant::Grant},
};
use core::{
    cell::Cell,
    future::{poll_fn, Future},
    pin::pin,
    sync::atomic::{AtomicBool, Ordering},
    task::{Context, Poll, Waker},
};
use std::{
    sync::{
        mpsc::{sync_channel, Receiver, SyncSender, TryRecvError},
        Arc,
    },
    vec::Vec,
};

struct Lease {
    route: Route,
    grant: Grant,
    instance: [u8; 24],
    area: [u8; 24],
    end: u64,
    open: AtomicBool,
}
impl Lease {
    fn valid(&self, a: &Attempt, now: u64) -> bool {
        self.open.load(Ordering::Acquire)
            && now < self.end
            && atomfast_core::loss::attempt_number(self.area, a.attempt) == Some(a.batch_generation)
            && self
                .grant
                .attempt(self.instance, now, a.batch_generation, a.attempt)
                == Some(*a)
    }
}
struct Request {
    admission: Admission,
    bytes: Vec<u8>,
}
pub struct Reply {
    pub sent: Attempt,
    pub envelope: Vec<u8>,
}
pub struct Mailbox {
    lease: Arc<Lease>,
    tx: SyncSender<Request>,
    rx: Receiver<Reply>,
    pending: Option<Attempt>,
    last_generation: u64,
}
pub struct Worker<T> {
    lease: Arc<Lease>,
    tx: SyncSender<Reply>,
    rx: Receiver<Request>,
    socket: Option<T>,
}
impl Drop for Mailbox {
    fn drop(&mut self) {
        self.lease.open.store(false, Ordering::Release)
    }
}
impl<T> Drop for Worker<T> {
    fn drop(&mut self) {
        self.lease.open.store(false, Ordering::Release)
    }
}
pub fn pair<T: Duplex>(
    socket: Prepared<T>,
    grant: Grant,
    instance: [u8; 24],
    accounting_area: Option<[u8; 24]>,
    deadline: u64,
) -> (Mailbox, Worker<Prepared<T>>) {
    channel(
        socket,
        grant,
        instance,
        accounting_area,
        deadline,
        Route::Postgres,
    )
}
/// Acquire the grant and keep its authenticated connection exclusively
/// in the worker. The journal never receives the transport itself.
pub fn service_pair<T: Duplex>(
    socket: T,
    scope: pg::grant::Scope,
    challenge: [u8; 24],
    accounting_area: Option<[u8; 24]>,
    deadline: u64,
    clock: impl FnMut() -> Option<u64>,
    wait: impl FnMut(),
) -> std::io::Result<(Mailbox, Worker<T>)> {
    let (io, grant) =
        crate::batch_socket::service_open(socket, scope, challenge, deadline, clock, wait)?;
    Ok(channel(
        io,
        grant,
        scope.instance,
        accounting_area,
        deadline,
        Route::Http,
    ))
}
fn channel<T: Duplex>(
    socket: T,
    grant: Grant,
    instance: [u8; 24],
    accounting_area: Option<[u8; 24]>,
    deadline: u64,
    route: Route,
) -> (Mailbox, Worker<T>) {
    let (tx, requests) = sync_channel(1);
    let (answers, rx) = sync_channel(1);
    let lease = Arc::new(Lease {
        route,
        end: deadline.min(grant.deadline()),
        grant,
        instance,
        area: accounting_area.unwrap_or(instance),
        open: AtomicBool::new(true),
    });
    (
        Mailbox {
            lease: lease.clone(),
            tx,
            rx,
            pending: None,
            last_generation: 0,
        },
        Worker {
            lease,
            tx: answers,
            rx: requests,
            socket: Some(socket),
        },
    )
}
impl Mailbox {
    #[cfg(any(test, target_os = "espidf"))]
    pub(crate) fn live_scope(&self, now: u64) -> Option<pg::grant::Scope> {
        if now >= self.lease.end || !self.lease.open.load(Ordering::Acquire) {
            return None;
        }
        self.lease
            .grant
            .live_scope(now)
            .filter(|s| s.instance == self.lease.instance)
    }
    pub fn route(&self) -> Route {
        self.lease.route
    }
    pub fn attempt(&self, now: u64, generation: u64) -> Option<Attempt> {
        if self.pending.is_some()
            || generation <= self.last_generation
            || now >= self.lease.end
            || !self.lease.open.load(Ordering::Acquire)
        {
            return None;
        }
        // AFM1 commits a unique successor generation before sending, even
        // for a manifest. Gaps are legal. Both workers use the same root.
        let id = atomfast_core::loss::attempt_id(self.lease.area, generation)?;
        self.lease
            .grant
            .attempt(self.lease.instance, now, generation, id)
    }
    pub fn active(&self, a: Attempt, now: u64) -> Option<Attempt> {
        self.lease.valid(&a, now).then_some(a)
    }
    /// A failed handoff must be closed as lost by the journal owner.
    pub fn submit(
        &mut self,
        now: u64,
        binding: crate::afm_store::status::Binding,
        a: Attempt,
        bytes: Vec<u8>,
    ) -> bool {
        if self.pending.is_some()
            || a.batch_generation <= self.last_generation
            || !binding.accepts(&a)
            || !self.lease.valid(&a, now)
            || pg::bind(&a, &bytes, &mut [0; 19]).is_none()
        {
            return false;
        }
        let admission = Admission {
            binding,
            attempt: a,
            route: self.route(),
            expires_us: self.lease.end,
        };
        if self.tx.try_send(Request { admission, bytes }).is_err() {
            return false;
        }
        self.last_generation = a.batch_generation;
        self.pending = Some(a);
        true
    }
    pub fn receive(&mut self, now: u64) -> Result<Option<Reply>, Lost> {
        let sent = self.pending.ok_or(Lost)?;
        if !self.lease.valid(&sent, now) {
            return Err(Lost);
        }
        match self.rx.try_recv() {
            Ok(answer) if answer.sent == sent => {
                self.pending = None;
                Ok(Some(answer))
            }
            Err(TryRecvError::Empty) => Ok(None),
            _ => Err(Lost),
        }
    }
}
#[derive(Debug)]
pub struct Lost;

/// Drive both sessions on one thread. An idle mailbox stays pollable until
/// the other session finishes. No pending flight survives a failed pair.
pub fn step_pair<T: Duplex>(
    first: &mut Worker<T>,
    second: &mut Worker<T>,
    clock: impl Fn() -> Option<u64>,
    mut wait: impl FnMut(),
    rx: &mut [[u8; batch_http::RESPONSE]; 2],
) -> Result<bool, Lost> {
    let [left, right] = rx;
    let busy = Cell::new(false);
    let worked = Cell::new(false);
    {
        // Either owner can cancel between polls. Check both leases before
        // each I/O boundary, even if the other mailbox is currently idle.
        let leases = [first.lease.clone(), second.lease.clone()];
        let live = || {
            clock().filter(|&now| {
                leases
                    .iter()
                    .all(|lease| now < lease.end && lease.open.load(Ordering::Acquire))
            })
        };
        let mut a = pin!(first.serve(&live, left, &busy, &worked));
        let mut b = pin!(second.serve(&live, right, &busy, &worked));
        let mut cx = Context::from_waker(Waker::noop());
        loop {
            busy.set(false);
            if a.as_mut().poll(&mut cx).is_ready() || b.as_mut().poll(&mut cx).is_ready() {
                break;
            }
            if !busy.get() {
                return Ok(worked.get());
            }
            wait();
        }
    }
    for worker in [first, second] {
        worker.lease.open.store(false, Ordering::Release);
        worker.socket = None;
    }
    Err(Lost)
}

impl<T: Duplex> Worker<T> {
    pub fn step(
        &mut self,
        clock: impl Fn() -> Option<u64>,
        mut wait: impl FnMut(),
        rx: &mut [u8; batch_http::RESPONSE],
    ) -> Result<bool, Lost> {
        let result = {
            let busy = Cell::new(false);
            let mut task = pin!(self.exchange(&clock, rx, &busy));
            let mut cx = Context::from_waker(Waker::noop());
            loop {
                match task.as_mut().poll(&mut cx) {
                    Poll::Ready(result) => break result.map(|()| true),
                    Poll::Pending if !busy.get() => break Ok(false),
                    Poll::Pending => wait(),
                }
            }
        };
        if result.is_err() {
            self.lease.open.store(false, Ordering::Release);
        }
        result
    }
    // Only failure terminates this loop. An empty queue yields without
    // setting busy, so two idle workers never cause a wait.
    async fn serve(
        &mut self,
        clock: &impl Fn() -> Option<u64>,
        rx: &mut [u8; batch_http::RESPONSE],
        busy: &Cell<bool>,
        worked: &Cell<bool>,
    ) -> Result<(), Lost> {
        loop {
            self.exchange(clock, rx, busy).await?;
            worked.set(true);
        }
    }
    async fn exchange(
        &mut self,
        clock: &impl Fn() -> Option<u64>,
        rx: &mut [u8; batch_http::RESPONSE],
        busy: &Cell<bool>,
    ) -> Result<(), Lost> {
        let lease = &self.lease;
        let r = poll_fn(|_| {
            if !lease.open.load(Ordering::Acquire) || clock().ok_or(Lost)? >= lease.end {
                return Poll::Ready(Err(Lost));
            }
            match self.rx.try_recv() {
                Ok(r) => Poll::Ready(Ok(r)),
                Err(TryRecvError::Empty) => Poll::Pending,
                _ => Poll::Ready(Err(Lost)),
            }
        })
        .await?;
        let g = r.admission;
        let sent = g.attempt;
        let sample = || {
            let now = clock().unwrap_or(u64::MAX);
            (now, lease.valid(&sent, now).then_some(g))
        };
        let socket = self.socket.take().ok_or(Lost)?;
        let mut head = [0; batch_http::OVERHEAD];
        let frames = match g.route {
            Route::Postgres => pg::bind(
                &sent,
                &r.bytes,
                (&mut head[..19]).try_into().map_err(|_| Lost)?,
            )
            .ok_or(Lost)?,
            Route::Http => [
                batch_http::post_header(socket.authority().ok_or(Lost)?, r.bytes.len(), &mut head)
                    .ok_or(Lost)?,
                r.bytes.as_slice(),
                &[],
            ],
        };
        let mut flight = Connection::start(
            socket, sample, g.binding, g.route, sent, frames, rx, lease.end,
        )
        .ok_or(Lost)?;
        poll_fn(|_| match flight.poll() {
            State::Pending => {
                busy.set(true);
                Poll::Pending
            }
            State::Complete | State::Lost => Poll::Ready(()),
        })
        .await;
        let (conn, bytes, _) = flight.response().ok_or(Lost)?;
        let mut envelope = Vec::new();
        envelope.try_reserve_exact(bytes.len()).map_err(|_| Lost)?;
        envelope.extend_from_slice(bytes);
        self.tx
            .try_send(Reply { sent, envelope })
            .map_err(|_| Lost)?;
        self.socket = Some(conn.into_inner());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::afm_store::status::Binding;
    use atomfast_core::{
        batch,
        exchange::{HEADER, ROW},
        pg::grant::{Lookup, Scope},
    };
    use std::{
        io::{Read, Write},
        net::{TcpListener, TcpStream},
        time::{Duration, Instant},
        vec,
    };
    fn setup() -> (Mailbox, Worker<Prepared<TcpStream>>, TcpStream, Binding) {
        let binding = Binding {
            target: [1; 24],
            database_generation: 2,
            revision: 3,
            medium: [4; 16],
        };
        let instance = [5; 24];
        let scope = Scope {
            worker: 0,
            target: binding.target,
            generation: 2,
            revision: 3,
            instance,
        };
        let lookup = Lookup::new(scope, [6; 24], 1).unwrap();
        let mut buf = [0; pg::EXTRA];
        let query = lookup.encode(&mut buf).unwrap();
        let off = query.len() - pg::END.len();
        let mut b = b"1\0\0\0\x042\0\0\0\x04D\0\0\0\xa2\0\x01\0\0\0\x98".to_vec();
        b.extend_from_slice(&query[off - 96..off]);
        b.extend_from_slice(&[7; 48]);
        b.extend_from_slice(&99u64.to_le_bytes());
        b.extend_from_slice(b"C\0\0\0\x0dSELECT 1\0Z\0\0\0\x05I");
        let grant = lookup.reply(2, &b).unwrap().unwrap();
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let mut server = listener.accept().unwrap().0;
        server
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        server.write_all(b"1\0\0\0\x04Z\0\0\0\x05I").unwrap();
        let start = Instant::now();
        let socket = Prepared::open(
            client,
            || start.elapsed() < Duration::from_secs(2),
            std::thread::yield_now,
        )
        .unwrap();
        let n = pg::prepare(&mut buf).unwrap();
        server.read_exact(&mut buf[..n]).unwrap();
        let (mail, worker) = pair(socket, grant, instance, None, 150);
        (mail, worker, server, binding)
    }
    fn request(a: Attempt) -> Vec<u8> {
        let mut b = vec![0; HEADER + batch::WIDTH];
        let n = b.len();
        b[..HEADER].copy_from_slice(&batch::request_header(&a, 1, n).unwrap());
        b
    }
    fn reply(a: Attempt) -> Vec<u8> {
        let mut reply = b"2\0\0\0\x04D\0\0\0\xca\0\x01\0\0\0\xc0".to_vec();
        reply.extend_from_slice(&a.response_header(1).unwrap());
        reply.extend_from_slice(&[0; ROW]);
        reply.extend_from_slice(b"C\0\0\0\x09CALL\0Z\0\0\0\x05I");
        reply
    }
    #[test]
    fn http_worker_uses_issuing_socket_and_expires() {
        let binding = Binding {
            target: [1; 24],
            database_generation: 2,
            revision: 3,
            medium: [4; 16],
        };
        let scope = Scope {
            worker: 0,
            target: binding.target,
            generation: 2,
            revision: 3,
            instance: [5; 24],
        };
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let mut server = listener.accept().unwrap().0;
        server
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut response=b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 152\r\n\r\n".to_vec();
        let q = Lookup::new(scope, [6; 24], 1).unwrap();
        response.extend_from_slice(q.service_request());
        response.extend_from_slice(&[7; 48]);
        response.extend_from_slice(&99u64.to_le_bytes());
        server.write_all(&response).unwrap();
        let start = Instant::now();
        let clock = || (start.elapsed() < Duration::from_secs(2)).then_some(1);
        let (mut mail, mut worker) = service_pair(
            client,
            scope,
            [6; 24],
            None,
            150,
            clock,
            std::thread::yield_now,
        )
        .unwrap();
        assert!(mail.route() == Route::Http);
        let mut expected=b"POST /v1/grant HTTP/1.1\r\nHost: test.invalid\r\nContent-Type: application/octet-stream\r\nContent-Length: 96\r\n\r\n".to_vec();
        expected.extend_from_slice(q.service_request());
        for generation in [8, 9] {
            let a = mail.attempt(3, generation).unwrap();
            let body = request(a);
            let mut head = [0; 512];
            expected.extend_from_slice(
                batch_http::post_header("test.invalid", body.len(), &mut head).unwrap(),
            );
            expected.extend_from_slice(&body);
            assert!(mail.submit(3, binding, a, body));
            let mut envelope=b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 192\r\n\r\n".to_vec();
            envelope.extend_from_slice(&a.response_header(1).unwrap());
            envelope.extend_from_slice(&[0; ROW]);
            server.write_all(&envelope).unwrap();
            assert!(worker
                .step(
                    || clock().map(|_| 4),
                    std::thread::yield_now,
                    &mut [0; batch_http::RESPONSE]
                )
                .unwrap());
            assert_eq!(mail.receive(5).unwrap().unwrap().envelope, envelope);
            let mut bytes = vec![0; expected.len()];
            server.read_exact(&mut bytes).unwrap();
            assert_eq!(bytes, expected);
            expected.clear();
        }
        assert!(mail.attempt(100, 10).is_none());
    }
    #[test]
    fn late_second_request_precedes_first_reply() {
        let (mut left, mut first, mut p, b) = setup();
        let (mut right, mut second, mut q, c) = setup();
        let a = left.attempt(3, 8).unwrap();
        let z = right.attempt(3, 9).unwrap();
        for (sent, number) in [(a, 8u64), (z, 9u64)] {
            assert_eq!(sent.attempt[..16], [5; 16]);
            assert_eq!(sent.attempt[16..], number.to_le_bytes());
            assert_eq!(request(sent)[72..96], sent.attempt);
        }
        let wrong = Attempt {
            attempt: z.attempt,
            ..a
        };
        assert!(left.active(wrong, 3).is_none());
        assert!(!left.submit(3, b, wrong, request(wrong)));
        let len = 19 + request(a).len() + pg::END.len();
        let mut buf = vec![0; len];
        p.set_nonblocking(true).unwrap();
        q.set_nonblocking(true).unwrap();
        assert!(left.submit(3, b, a, request(a)));
        let start = Instant::now();
        let mut stage = 0;
        let mut rx = [[0; batch_http::RESPONSE]; 2];
        let clock = || (start.elapsed() < Duration::from_secs(2)).then_some(4);
        let wait = || {
            if stage == 0 && p.peek(&mut buf).ok() == Some(len) {
                assert!(right.submit(4, c, z, request(z)));
                stage = 1;
            }
            if stage == 1 && q.peek(&mut buf).ok() == Some(len) {
                q.write_all(&reply(z)).unwrap();
                p.write_all(&reply(a)).unwrap();
                stage = 2;
            }
            std::thread::yield_now();
        };
        assert!(step_pair(&mut first, &mut second, clock, wait, &mut rx).unwrap());
        assert_eq!(left.receive(5).unwrap().unwrap().envelope, reply(a));
        assert_eq!(right.receive(5).unwrap().unwrap().envelope, reply(z));
    }
    #[test]
    fn idle_partner_does_not_hold_a_completed_request() {
        let (mut left, mut first, mut p, b) = setup();
        let (_right, mut second, _q, _) = setup();
        let mut rx = [[0; batch_http::RESPONSE]; 2];
        let idle = || panic!("wait with two empty queues");
        assert!(!step_pair(&mut first, &mut second, || Some(3), idle, &mut rx).unwrap());
        let a = left.attempt(3, 8).unwrap();
        assert!(left.submit(3, b, a, request(a)));
        p.write_all(&reply(a)).unwrap();
        let start = Instant::now();
        let clock = || (start.elapsed() < Duration::from_secs(2)).then_some(4);
        assert!(step_pair(
            &mut first,
            &mut second,
            clock,
            std::thread::yield_now,
            &mut rx
        )
        .unwrap());
        assert_eq!(left.receive(5).unwrap().unwrap().envelope, reply(a));
    }
    #[test]
    fn closing_idle_partner_cancels_active_request() {
        let (mut left, mut first, mut p, b) = setup();
        let (right, mut second, _q, _) = setup();
        let a = left.attempt(3, 8).unwrap();
        assert!(left.submit(3, b, a, request(a)));
        let mut partner = Some(right);
        assert!(step_pair(
            &mut first,
            &mut second,
            || Some(4),
            || drop(partner.take().unwrap()),
            &mut [[0; batch_http::RESPONSE]; 2]
        )
        .is_err());
        assert!(left.receive(5).is_err());
        assert!(left.active(a, 5).is_none());
        drop(first);
        let mut bytes = Vec::new();
        p.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes.len(), 19);
    }
    #[test]
    fn no_second_or_replayed_batch() {
        let (mut m, mut w, mut peer, b) = setup();
        let a = m.attempt(3, 8).unwrap();
        assert!(m.submit(3, b, a, request(a)));
        assert!(!m.submit(3, b, a, request(a)));
        assert!(m.receive(3).unwrap().is_none());
        let reply = reply(a);
        peer.write_all(&reply).unwrap();
        let start = Instant::now();
        assert!(w
            .step(
                || (start.elapsed() < Duration::from_secs(2)).then_some(4),
                std::thread::yield_now,
                &mut [0; batch_http::RESPONSE]
            )
            .unwrap());
        let result = m.receive(5).unwrap().unwrap();
        assert_eq!(result.sent, a);
        assert_eq!(result.envelope, reply);
        assert!(!m.submit(6, b, a, request(a)));
        assert!(m.attempt(6, 8).is_none());
        assert!(m.attempt(6, 9).is_some());
    }
    #[test]
    fn cancel_after_header_blocks_body_and_receipt() {
        let (mut m, mut w, mut peer, b) = setup();
        let a = m.attempt(3, 8).unwrap();
        assert!(m.attempt(100, 9).is_none());
        assert!(m.submit(3, b, a, request(a)));
        let now = core::cell::Cell::new(Some(3));
        assert!(w
            .step(
                || now.get(),
                || now.set(None),
                &mut [0; batch_http::RESPONSE]
            )
            .is_err());
        assert!(m.receive(4).is_err());
        assert!(m.active(a, 4).is_none());
        drop(w);
        let mut bytes = Vec::new();
        peer.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes.len(), 19);
    }
}
