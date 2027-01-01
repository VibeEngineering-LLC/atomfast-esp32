//! Dedicated nonblocking socket after peer authentication and admission.
//! Saving an endpoint cannot open a socket. Admission is sampled on each
//! I/O boundary, including the handoff to the journal owner.
use crate::{
    afm_store::status::Binding,
    batch_http,
    cold::dispatch::Route,
    flight::{Flight, Stream},
};
use atomfast_core::exchange::Attempt;
use std::io::{self, Read, Write};

/// An authenticated transport must set its underlying socket nonblocking
/// and propagate WouldBlock without internal retries or buffered writes.
pub trait Duplex: Read + Write {
    fn nonblocking(&mut self) -> io::Result<()>;
    /// Exact HTTP authority established at authentication. None denotes
    /// a dedicated PostgreSQL connection with the prepared CALL.
    fn authority(&self) -> Option<&str>;
}
/// First exchange on a fresh authenticated HTTP connection. Run only on
/// the network worker. A missing clock sample cancels the operation.
/// Return the issuing socket with its grant or drop both on any error.
pub fn service_open<T: Duplex>(
    mut io: T,
    scope: atomfast_core::pg::grant::Scope,
    challenge: [u8; 24],
    deadline: u64,
    mut clock: impl FnMut() -> Option<u64>,
    mut wait: impl FnMut(),
) -> io::Result<(T, atomfast_core::pg::grant::Grant)> {
    use atomfast_core::pg::grant::{Lookup, ANSWER};
    use io::ErrorKind::{
        Interrupted, InvalidData, InvalidInput, TimedOut, UnexpectedEof, WouldBlock, WriteZero,
    };
    let mut previous = 0;
    let mut sample = || {
        let now = clock()
            .filter(|&t| previous <= t && t < deadline)
            .ok_or(TimedOut)?;
        previous = now;
        Ok::<_, io::Error>(now)
    };
    let q = Lookup::new(scope, challenge, sample()?).ok_or(InvalidInput)?;
    io.nonblocking()?;
    let mut buf = [0; batch_http::OVERHEAD + ANSWER];
    let n = batch_http::grant_header(io.authority().ok_or(InvalidInput)?, &mut buf)
        .ok_or(InvalidInput)?
        .len();
    let end = n + q.service_request().len();
    buf[n..end].copy_from_slice(q.service_request());
    let mut sent = 0;
    let mut used = 0;
    loop {
        sample()?;
        let writing = sent < end;
        let result = if writing {
            io.write(&buf[sent..end])
        } else {
            io.read(&mut buf[used..])
        };
        match result {
            Err(e) if matches!(e.kind(), WouldBlock | Interrupted) => wait(),
            Err(e) => return Err(e),
            Ok(0) => return Err(if writing { WriteZero } else { UnexpectedEof }.into()),
            Ok(k) if writing && k <= end - sent => sent += k,
            Ok(k) if !writing && k <= buf.len() - used => {
                used += k;
                if let Some(g) = batch_http::receive_grant(&q, sample()?, &buf[..used])
                    .map_err(|_| InvalidData)?
                {
                    return Ok((io, g));
                }
                if used == buf.len() {
                    return Err(InvalidData.into());
                }
            }
            _ => return Err(InvalidData.into()),
        }
    }
}

/// A dedicated authenticated PostgreSQL session after the named statement
/// was parsed. Creation never binds parameters or executes the procedure.
pub struct Prepared<T>(T);
impl<T: Duplex> Prepared<T> {
    /// The caller supplies a monotonic deadline/cancellation check and a
    /// bounded yield for nonblocking I/O. Failure consumes the connection.
    pub fn open(
        mut io: T,
        mut live: impl FnMut() -> bool,
        mut wait: impl FnMut(),
    ) -> io::Result<Self> {
        use atomfast_core::pg;
        use io::ErrorKind::{InvalidData, TimedOut, UnexpectedEof, WriteZero};
        io.nonblocking()?;
        let mut buf = [0; pg::EXTRA];
        let n = pg::prepare(&mut buf).ok_or(InvalidData)?;
        let mut sent = 0;
        let mut used = 0;
        loop {
            if !live() {
                return Err(TimedOut.into());
            }
            if sent < n {
                match progress(io.write(&buf[sent..n])) {
                    Some(0) => return Err(WriteZero.into()),
                    Some(k) if k <= n - sent => sent += k,
                    Some(_) => return Err(InvalidData.into()),
                    None => wait(),
                }
                continue;
            }
            if used == buf.len() {
                return Err(InvalidData.into());
            }
            match progress(io.read(&mut buf[used..])) {
                Some(0) => return Err(UnexpectedEof.into()),
                Some(k) if k <= buf.len() - used => used += k,
                Some(_) => return Err(InvalidData.into()),
                None => {
                    wait();
                    continue;
                }
            }
            if pg::prepared(&buf[..used]).map_err(|_| InvalidData)? {
                return if live() {
                    Ok(Self(io))
                } else {
                    Err(TimedOut.into())
                };
            }
        }
    }
}
impl<T: Duplex> Read for Prepared<T> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.0.read(b)
    }
}
impl<T: Duplex> Write for Prepared<T> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0.write(b)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}
impl<T: Duplex> Duplex for Prepared<T> {
    fn nonblocking(&mut self) -> io::Result<()> {
        self.0.nonblocking()
    }
    fn authority(&self) -> Option<&str> {
        None
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Admission {
    pub binding: Binding,
    pub attempt: Attempt,
    pub route: Route,
    /// Local monotonic deadline supplied by the admission owner.
    pub expires_us: u64,
}
pub struct Connection<T, C> {
    io: T,
    sample: C,
    admission: Admission,
}
fn progress(result: io::Result<usize>) -> Option<usize> {
    match result {
        Ok(n) => Some(n),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            ) =>
        {
            None
        }
        Err(_) => Some(0),
    }
}
impl<T: Duplex, C: Fn() -> (u64, Option<Admission>)> Connection<T, C> {
    /// The caller must have authenticated the endpoint and associated this
    /// connection with the live session. PostgreSQL requires prepared CALL.
    pub fn start<'a>(
        mut io: T,
        sample: C,
        binding: Binding,
        route: Route,
        attempt: Attempt,
        frames: [&'a [u8]; 3],
        rx: &'a mut [u8; batch_http::RESPONSE],
        deadline: u64,
    ) -> Option<Flight<'a, Self>> {
        let (now, current) = sample();
        let admission = current?;
        if now >= deadline
            || now >= admission.expires_us
            || admission.binding != binding
            || admission.route != route
            || admission.attempt != attempt
            || !binding.accepts(&attempt)
        {
            return None;
        }
        match (route, io.authority()) {
            (Route::Http, Some(host)) => {
                let mut h = [0; batch_http::OVERHEAD];
                if frames[0] != batch_http::post_header(host, frames[1].len(), &mut h)? {
                    return None;
                }
            }
            (Route::Postgres, None) => (),
            _ => return None,
        }
        io.nonblocking().ok()?;
        Flight::new(
            Self {
                io,
                sample,
                admission,
            },
            attempt,
            route,
            frames,
            rx,
            deadline.min(admission.expires_us),
        )
    }
    pub fn into_inner(self) -> T {
        self.io
    }
}
impl<T: Duplex, C: Fn() -> (u64, Option<Admission>)> Stream for Connection<T, C> {
    fn now_us(&self) -> u64 {
        (self.sample)().0
    }
    fn active(&self) -> Option<Attempt> {
        let (now, current) = (self.sample)();
        (current == Some(self.admission) && now < self.admission.expires_us)
            .then_some(self.admission.attempt)
    }
    fn send(&mut self, b: &[u8]) -> Option<usize> {
        progress(self.io.write(b))
    }
    fn read(&mut self, b: &mut [u8]) -> Option<usize> {
        progress(self.io.read(b))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flight::State;
    use atomfast_core::{
        batch,
        exchange::{HEADER, ROW},
    };
    use core::cell::Cell;
    use std::{
        net::{TcpListener, TcpStream},
        time::{Duration, Instant},
    };
    // Cleartext TCP is confined to synthetic loopback tests.
    impl Duplex for TcpStream {
        fn authority(&self) -> Option<&str> {
            Some("test.invalid")
        }
        fn nonblocking(&mut self) -> io::Result<()> {
            self.set_nonblocking(true)
        }
    }
    fn pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, _) = listener.accept().unwrap();
        server
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        server
            .set_write_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        (client, server)
    }
    fn grant() -> Admission {
        Admission {
            binding: Binding {
                target: [1; 24],
                database_generation: 2,
                revision: 3,
                medium: [4; 16],
            },
            attempt: Attempt {
                target: [1; 24],
                database_generation: 2,
                binding_revision: 3,
                session: [5; 24],
                grant: [6; 24],
                attempt: [7; 24],
                batch_generation: 8,
                worker: 0,
            },
            route: Route::Http,
            expires_us: 100,
        }
    }
    #[test]
    fn pg_prepare_requires_idle_and_live_without_execution() {
        use atomfast_core::pg;
        let mut request = [0; pg::EXTRA];
        let n = pg::prepare(&mut request).unwrap();
        for case in 0..5 {
            let (client, mut server) = pair();
            let mut step = 0;
            let live = Cell::new(case != 4);
            let start = Instant::now();
            let prepared = Prepared::open(
                client,
                || live.get() && start.elapsed() < Duration::from_secs(2),
                || {
                    match step {
                        0 => {
                            let mut received = [0; pg::EXTRA];
                            server.read_exact(&mut received[..n]).unwrap();
                            assert_eq!(received[..n], request[..n]);
                            server.write_all(b"1\0\0\0\x04").unwrap();
                        }
                        1 => match case {
                            0 => server.write_all(b"Z\0\0\0\x05I").unwrap(),
                            1 => server.write_all(b"Z\0\0\0\x05T").unwrap(),
                            2 => live.set(false),
                            3 => server.shutdown(std::net::Shutdown::Write).unwrap(),
                            _ => unreachable!(),
                        },
                        _ => std::thread::yield_now(),
                    }
                    step += 1;
                },
            );
            assert_eq!(prepared.is_ok(), case == 0);
            if let Ok(session) = prepared {
                assert!(session.authority().is_none());
                drop(session);
            }
            if case == 4 {
                assert_eq!(step, 0);
            }
            assert_eq!(server.read(&mut [0; 1]).unwrap(), 0);
        }
    }
    #[test]
    fn connection_requires_current_binding_and_attempt() {
        let g = grant();
        let mut rx = [0; batch_http::RESPONSE];
        let mut body = [0; 512];
        body[..HEADER].copy_from_slice(&batch::request_header(&g.attempt, 1, 512).unwrap());
        let mut h = [0; 512];
        let head = batch_http::post_header("test.invalid", 512, &mut h).unwrap();
        for i in 0..7 {
            let mut wrong = [0; 512];
            let head = if i == 6 {
                batch_http::post_header("other.invalid", 512, &mut wrong).unwrap()
            } else {
                head
            };
            let mut bad = g;
            match i {
                0 => bad.binding.medium[0] ^= 1,
                1 => bad.attempt.session[1] ^= 1,
                2 => bad.attempt.worker = 1,
                3 => bad.route = Route::Postgres,
                4 => bad.expires_us = 1,
                5 => bad.attempt.grant[1] ^= 1,
                _ => (),
            }
            let (client, mut server) = pair();
            assert!(Connection::start(
                client,
                || (1, Some(bad)),
                g.binding,
                g.route,
                g.attempt,
                [head, &body, &[]],
                &mut rx,
                99
            )
            .is_none());
            assert_eq!(server.read(&mut [0; 1]).unwrap(), 0);
        }
    }
    #[test]
    fn loopback_response_and_late_revocation() {
        let g = grant();
        let mut body = [0; 512];
        body[..HEADER].copy_from_slice(&batch::request_header(&g.attempt, 1, 512).unwrap());
        let mut h = [0; 512];
        let head = batch_http::post_header("test.invalid", 512, &mut h).unwrap();
        let mut rx = [0; batch_http::RESPONSE];
        for revoke in [false, true] {
            let live = Cell::new(Some(g));
            let (client, mut server) = pair();
            let mut f = Connection::start(
                client,
                || (1, live.get()),
                g.binding,
                g.route,
                g.attempt,
                [head, &body, &[]],
                &mut rx,
                99,
            )
            .unwrap();
            let until = Instant::now() + Duration::from_secs(3);
            server.set_nonblocking(true).unwrap();
            let mut sent = [0; 1024];
            let mut n = 0;
            while n < head.len() + body.len() {
                assert!(Instant::now() < until);
                assert_eq!(f.poll(), State::Pending);
                if let Some(k) = progress(server.read(&mut sent[n..])) {
                    assert!(k > 0);
                    n += k
                }
                std::thread::yield_now();
            }
            assert_eq!(&sent[..head.len()], head);
            assert_eq!(&sent[head.len()..n], body);
            assert_eq!(f.poll(), State::Pending);
            server.set_nonblocking(false).unwrap();
            server.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 192\r\n\r\n").unwrap();
            server
                .write_all(&g.attempt.response_header(1).unwrap())
                .unwrap();
            assert_eq!(f.poll(), State::Pending);
            server.write_all(&[0; ROW]).unwrap();
            loop {
                assert!(Instant::now() < until);
                match f.poll() {
                    State::Pending => std::thread::yield_now(),
                    State::Complete => break,
                    State::Lost => panic!(),
                }
            }
            if revoke {
                live.set(None)
            }
            let result = f.response();
            assert_eq!(result.is_none(), revoke);
            if let Some((_, _, b)) = result {
                assert_eq!(b.len(), HEADER + ROW)
            }
        }
    }
}

#[cfg(any(test, target_os = "espidf"))]
use crate::net_wait::dns_name;
#[test]
fn certificate_dns_identity() {
    assert!(dns_name("gateway-2.test.invalid"));
    for s in [
        "",
        "*.invalid",
        "test.invalid:443",
        "test..invalid",
        "test-.invalid",
        "127.0.0.1",
        "a\r\nHost",
        "test.invalid@",
        "test.invalid/",
    ] {
        assert!(!dns_name(s))
    }
}

/// The authority goes into Host, only the DNS name goes into SNI.
#[cfg(any(test, target_os = "espidf"))]
pub(crate) fn matches_peer(name: &str, authority: &str, port: u16) -> bool {
    if port == 0 || !dns_name(name) {
        return false;
    }
    match authority.split_once(':') {
        None => port == 443 && name == authority,
        Some((h, p)) => {
            h == name
                && !p.starts_with('0')
                && p.bytes().all(|b| b.is_ascii_digit())
                && p.parse::<u16>() == Ok(port)
        }
    }
}
#[cfg(any(test, target_os = "espidf"))]
pub(crate) fn stage_write(stage: &mut [u8], pending: &mut usize, b: &[u8]) -> Option<usize> {
    let n = stage.len().min(b.len());
    if n == 0 {
        return None;
    }
    if *pending == 0 {
        stage[..n].copy_from_slice(&b[..n]);
        *pending = n
    } else if *pending != n || stage[..n] != b[..n] {
        return None;
    }
    Some(n)
}
#[test]
fn tls_peer_and_pending_bytes() {
    let name = "gateway.test";
    assert!(matches_peer(name, name, 443));
    assert!(matches_peer(name, "gateway.test:8443", 8443));
    for h in [
        "other.test:8443",
        "gateway.test:443",
        "gateway.test:08443",
        "gateway.test",
        "gateway.test:+8443",
    ] {
        assert!(!matches_peer(name, h, 8443));
    }
    let mut stage = [0; 3];
    let mut pending = 0;
    assert_eq!(stage_write(&mut stage, &mut pending, b"abcd"), Some(3));
    assert_eq!(stage_write(&mut stage, &mut pending, b"ab"), None);
    assert_eq!(stage_write(&mut stage, &mut pending, b"aba"), None);
    assert_eq!(stage_write(&mut stage, &mut pending, b"abcd"), Some(3));
    assert_eq!(&stage, b"abc");
    pending = 0;
    assert_eq!(stage_write(&mut stage, &mut pending, b"d"), Some(1));
}

#[cfg(test)]
mod admission_tests {
    use super::*;
    use atomfast_core::pg::grant::Scope;
    use std::{cell::Cell, vec::Vec};
    struct Link<'a> {
        sent: Vec<u8>,
        reply: &'a [u8],
        ready: bool,
        block: bool,
        complete: &'a Cell<bool>,
    }
    impl Link<'_> {
        fn step(&mut self) -> io::Result<()> {
            assert!(self.ready);
            self.block = !self.block;
            if self.block {
                Err(io::ErrorKind::WouldBlock.into())
            } else {
                Ok(())
            }
        }
    }
    impl Duplex for Link<'_> {
        fn authority(&self) -> Option<&str> {
            Some("host.invalid:8443")
        }
        fn nonblocking(&mut self) -> io::Result<()> {
            self.ready = true;
            Ok(())
        }
    }
    impl Write for Link<'_> {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.step()?;
            let n = b.len().min(7);
            self.sent.extend_from_slice(&b[..n]);
            Ok(n)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    impl Read for Link<'_> {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            self.step()?;
            let n = self.reply.read(&mut b[..5])?;
            self.complete.set(self.reply.is_empty());
            Ok(n)
        }
    }
    #[test]
    fn service_round_trip() {
        let scope = Scope {
            worker: 1,
            target: [1; 24],
            generation: 5,
            revision: 6,
            instance: [9; 24],
        };
        let mut wire=b"POST /v1/grant HTTP/1.1\r\nHost: host.invalid:8443\r\nContent-Type: application/octet-stream\r\nContent-Length: 96\r\n\r\n".to_vec();
        let q = atomfast_core::pg::grant::Lookup::new(scope, [4; 24], 100).unwrap();
        wire.extend_from_slice(q.service_request());
        let mut answer=b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 152\r\n\r\n".to_vec();
        answer.extend_from_slice(q.service_request());
        answer.extend_from_slice(&[2; 24]);
        answer.extend_from_slice(&[3; 24]);
        answer.extend_from_slice(&50u64.to_le_bytes());
        for (last, cut) in [
            (Some(120), 0),
            (None, 0),
            (Some(130), 0),
            (Some(119), 0),
            (Some(120), 1),
        ] {
            let done = Cell::new(false);
            let io = Link {
                sent: Vec::new(),
                reply: &answer[..answer.len() - cut],
                ready: false,
                block: false,
                complete: &done,
            };
            let mut waits = 0;
            let mut first = true;
            let result = service_open(
                io,
                scope,
                [4; 24],
                130,
                || {
                    if first {
                        first = false;
                        Some(100)
                    } else if done.get() {
                        last
                    } else {
                        Some(120)
                    }
                },
                || {
                    waits += 1;
                    assert!(waits < 200)
                },
            );
            assert!(waits > 2);
            if cut == 0 && last == Some(120) {
                let (link, g) = result.unwrap();
                assert_eq!(link.sent, wire);
                assert_eq!(g.deadline(), 150);
            } else {
                assert!(result.is_err())
            }
        }
    }
}

/// Private provisioning selects the protocol before DNS or any wire I/O.
/// A second HTTPS worker, if provisioned, uses the same certified name.
#[cfg(any(test, target_os = "espidf"))]
#[derive(Clone, Copy)]
pub(crate) enum Pinned {
    Direct,
    Service(Option<u16>),
}
#[cfg(any(test, target_os = "espidf"))]
pub(crate) fn pinned_route(host: &str, port: u16, pin: &str) -> Option<Pinned> {
    let (peer, route) = if let Some(service) = pin.strip_prefix("https://") {
        match service.split_once(',') {
            None => (service, Pinned::Service(None)),
            Some((first, p)) => {
                if p.starts_with('0') || !p.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                let second = p.parse::<u16>().ok()?;
                if second == port {
                    return None;
                }
                (first, Pinned::Service(Some(second)))
            }
        }
    } else {
        (pin, Pinned::Direct)
    };
    (peer.contains(':') && matches_peer(host, peer, port)).then_some(route)
}
#[cfg(test)]
#[test]
fn pinned_protocol_and_lanes() {
    let parse = |pin| pinned_route("srv.invalid", 5432, pin);
    assert!(matches!(parse("srv.invalid:5432"), Some(Pinned::Direct)));
    assert!(matches!(
        parse("https://srv.invalid:5432"),
        Some(Pinned::Service(None))
    ));
    assert!(matches!(
        parse("https://srv.invalid:5432,8443"),
        Some(Pinned::Service(Some(8443)))
    ));
    for pin in [
        "",
        "srv.invalid",
        "srv.invalid:5432,8443",
        "http://srv.invalid:5432",
        "https://srv.invalid:5432/",
        "https://other.invalid:5432",
        "https://srv.invalid:5433",
        "https://srv.invalid:05432",
        "https://srv.invalid:5432,",
        "https://srv.invalid:5432,5432",
        "https://srv.invalid:5432,0",
        "https://srv.invalid:5432,65536",
        "https://srv.invalid:5432,+12",
        "https://srv.invalid:5432,012",
        "https://srv.invalid:5432,80,81",
        "https://srv.invalid:5432,other.invalid:80",
    ] {
        assert!(parse(pin).is_none(), "{pin}");
    }
    assert!(pinned_route("srv.invalid", 443, "https://srv.invalid").is_none());
    assert!(pinned_route("127.0.0.1", 443, "https://127.0.0.1:443").is_none());
}
