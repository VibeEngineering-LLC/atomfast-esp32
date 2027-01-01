use super::*;
use crate::f1_observer::{Error, TX_BYTES};

type Cursor = Result<(u64, u64), u16>;
pub(super) fn route(path: &str) -> bool {
    matches!(
        path.split('?').next(),
        Some("/api/v1/observe" | "/api/v1/observe-ap")
    )
}
fn decimal(v: &str) -> Option<u64> {
    if v.is_empty() || (v.len() > 1 && v.starts_with('0')) || !v.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    v.parse().ok()
}
pub(super) fn authorize(
    req: Request<'_>,
    local: std::net::IpAddr,
    interfaces: Option<[Option<Ipv4Addr>; 2]>,
    policy: &Policy<'_>,
) -> Cursor {
    if !route(req.path) {
        return Err(503);
    }
    let mut query = None;
    // Use the same authority and socket checks as every local management
    // request. Neither an unscoped listener nor the setup AP can read AFO1.
    let mut error = [0; 64];
    let (code, _) = dispatch_local(
        req,
        local,
        interfaces.ok_or(403u16)?,
        policy,
        &mut error,
        |method, path, body, _| {
            if method != Method::Get {
                return (405, 0);
            }
            if !body.is_empty() {
                return (400, 0);
            }
            let Some((api, args)) = path.split_once('?') else {
                return (400, 0);
            };
            let Some((b, a)) = args
                .strip_prefix("boot=")
                .and_then(|v| v.split_once("&after="))
            else {
                return (400, 0);
            };
            let (Some(b), Some(a)) = (decimal(b), decimal(a)) else {
                return (400, 0);
            };
            if (api == "/api/v1/observe-ap") != crate::f1_ap::live::active() {
                return (409, 0);
            }
            query = Some((b, a));
            (200, 0)
        },
    );
    query.ok_or(code)
}

const PREFIX: usize = TX_BYTES - (128 + 63 * 512);
fn render(
    tx: &mut [u8],
    cursor: Cursor,
    read: impl FnOnce(u64, u64, &mut [u8]) -> Result<usize, Error>,
) -> io::Result<(usize, usize)> {
    if tx.len() != TX_BYTES {
        return Err(ErrorKind::InvalidInput.into());
    }
    let result = cursor.and_then(|(boot, after)| {
        read(boot, after, tx).map_err(|e| match e {
            Error::Busy => 503,
            Error::Conflict => 409,
        })
    });
    let (status, len) = match result {
        Ok(n) if (128..=TX_BYTES - PREFIX).contains(&n) && (n - 128) % 512 == 0 => (200, n),
        Ok(_) => fail(tx, 503),
        Err(code) => fail(tx, code),
    };
    tx.copy_within(..len, PREFIX);
    let mut head = &mut tx[..PREFIX];
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        405 => "Method Not Allowed",
        409 => "Conflict",
        503 => "Service Unavailable",
        _ => "Result",
    };
    let kind = if status == 200 {
        "application/octet-stream"
    } else {
        "application/json"
    };
    let auth = if !cfg!(feature = "f1-local") && status == 401 {
        "WWW-Authenticate: Basic realm=\"AtomFast\"\r\n"
    } else {
        ""
    };
    write!(head,"HTTP/1.1 {status} {reason}\r\nContent-Type: {kind}\r\nContent-Length: {len}\r\nConnection: close\r\nCache-Control: no-store\r\n{auth}\r\n")?;
    let start = head.len();
    tx.copy_within(..PREFIX - start, start);
    Ok((start, PREFIX + len))
}

// Only complete STA UI reads may wait here during a deferred operation.
// Bodies, commands and observation snapshots never enter this FIFO.
const MAX_READS: usize = 4;
const ASSET_CHUNK: usize = 8192;
const _: () = assert!(RESERVED <= ASSET_CHUNK && ASSET_CHUNK <= TX_BYTES);
const READ_BYTES: usize = 4096;
struct ReadBytes(std::vec::Vec<u8>);
impl Drop for ReadBytes {
    fn drop(&mut self) { self.0.fill(0); }
}

// One active socket, no queued snapshots. While the normal connection is occupied,
// the same listening socket may admit an independent observation request.
// RX, snapshot and framed response reuse the same exclusive PSRAM allocation.
pub(super) struct Lane<'a> {
    pub(super) client: Option<Client>,
    // A complete ordinary request shares this slot until the owner is free.
    waiting: bool,
    reads: std::collections::VecDeque<(Client, ReadBytes)>,
    backpressure: bool,
    // Remaining immutable bytes in the firmware, not a second response buffer.
    asset: &'static [u8],
    tx: &'a mut [u8; TX_BYTES],
    pub(super) generation: u64,
    #[cfg(feature = "f1-local")]
    pub(super) progressed: bool,
}
impl<'a> Lane<'a> {
    pub(super) fn new(tx: &'a mut [u8; TX_BYTES]) -> Self {
        Self {
            client: None,
            waiting: false,
            reads: std::collections::VecDeque::new(),
            backpressure: false,
            asset: &[],
            tx,
            generation: 0,
            #[cfg(feature = "f1-local")]
            progressed: false,
        }
    }
    pub(super) fn reset(&mut self) {
        self.reads.clear();
        self.reset_active();
    }
    pub(super) fn reset_active(&mut self) {
        #[cfg(feature = "f1-local")]
        { self.progressed = false; }
        self.client = None;
        self.backpressure = false;
        self.waiting = false;
        self.asset = &[];
        self.tx.fill(0);
    }
    #[cfg(feature = "f1-local")]
    pub(super) fn park_read(&mut self, interfaces: Option<[Option<Ipv4Addr>; 2]>) {
        if !self.waiting || self.backpressure { return; }
        let Some([Some(sta), ap]) = interfaces else { return };
        let Some(c) = self.client.as_ref() else { return };
        if ap == Some(sta) || !c.socket.local_addr().is_ok_and(|a| a.ip() == sta) { return; }
        let bytes = &self.tx[..c.received];
        let Ok(Some(req)) = parse(bytes) else { return };
        if req.method != Method::Get || !req.body.is_empty() || !station_ui(&req) { return; }
        // On saturation keep the original slot and pause accept. Do not
        // evict an earlier request or retry heap allocation every radio turn.
        self.backpressure = true;
        let used = self.reads.iter().map(|(_,b)| b.0.capacity()).sum::<usize>();
        let mut data = std::vec::Vec::new();
        if self.reads.len() >= MAX_READS || used + bytes.len() > READ_BYTES
            || self.reads.try_reserve_exact(1).is_err()
            || data.try_reserve_exact(bytes.len()).is_err()
            || used + data.capacity() > READ_BYTES { return; }
        data.extend_from_slice(bytes);
        if let Some(c) = self.client.take() {
            self.tx[..c.received].fill(0);
            self.reads.push_back((c, ReadBytes(data)));
            self.waiting = false;
            self.backpressure = false;
        }
    }

    pub(super) fn take_request(&mut self, now: u64, rx: &mut [u8; HEAD + BODY]) -> Option<Client> {
        if let Some((mut c, bytes)) = self.reads.pop_front() {
            rx[..c.received].copy_from_slice(&bytes.0);
            c.start = now;
            return Some(c);
        }
        if !self.waiting {
            return None;
        }
        self.waiting = false;
        let mut c = self.client.take()?;
        if self.backpressure { c.start = now; }
        self.backpressure = false;
        rx[..c.received].copy_from_slice(&self.tx[..c.received]);
        self.tx[..c.received].fill(0);
        Some(c)
    }

    pub(super) fn answer(&mut self, mut c: Client, cursor: Cursor) -> io::Result<()> {
        // The parallel path received credentials in this allocation.
        self.tx[..c.received].fill(0);
        let generation = self.generation;
        let (start, end) = render(self.tx, cursor, |boot, after, tx| {
            #[cfg(target_os = "espidf")]
            use crate::idf_f1_start::now as time;
            #[cfg(not(target_os = "espidf"))]
            let time = || Some(c.start);
            if crate::f1_ap::live::active() {
                return crate::f1_ap::live::page(boot, after, tx);
            }
            let start = time().ok_or(Error::Busy)?;
            let mut finish = None;
            let page = crate::f1_observer::live::page(boot, after, start, tx, || {
                finish = time();
                (finish.unwrap_or(0), generation)
            })?;
            finish.ok_or(Error::Busy)?;
            Ok(page)
        })?;
        c.sent = start;
        c.end = end;
        self.client = Some(c);
        Ok(())
    }
    pub(super) fn poll(
        &mut self,
        now: u64,
        parallel: Option<&TcpListener>,
        interfaces: Option<[Option<Ipv4Addr>; 2]>,
        policy: &Policy<'_>,
    ) -> io::Result<()> {
        #[cfg(feature = "f1-local")]
        { self.progressed = false; }
        while self.reads.front().is_some_and(|(c,_)|
            now < c.start || now - c.start >= HISTORY_TIMEOUT) {
            self.reads.pop_front();
        }
        let mut c = if let Some(c) = self.client.take() {
            c
        } else {
            let Some(listener) = parallel else {
                return Ok(());
            };
            let socket = match listener.accept() {
                Ok((s, _)) => s,
                Err(e) if pending(&e) => return Ok(()),
                Err(e) => return Err(e),
            };
            socket.set_nonblocking(true)?;
            Client {
                socket,
                start: now,
                deferred: false,
                #[cfg(feature = "f1-local")]
                zipping: false,
                replay_turn: None,
                asset_progress: None,
                received: 0,
                remaining: 0,
                sent: 0,
                end: 0,
            }
        };
        let limit = if self.backpressure { HISTORY_TIMEOUT } else { TIMEOUT };
        if c.expired(now, limit) {
            self.backpressure = false;
            self.tx[..c.received].fill(0);
            self.waiting = false;
            self.asset = &[];
            return Ok(());
        }
        if self.waiting {
            self.client = Some(c);
            return Ok(());
        }
        if c.end != 0 {
            // One nonblocking write per turn. Drain the staged prefix
            // completely before sending any direct slice of an asset.
            let mut asset = core::mem::take(&mut self.asset);
            let staged = c.sent < c.end;
            let chunk = if staged { &self.tx[c.sent..c.end] }
                else { &asset[..asset.len().min(ASSET_CHUNK)] };
            match c.socket.write(chunk) {
                Ok(0) => return Ok(()),
                Ok(n) => {
                    #[cfg(feature = "f1-local")]
                    { self.progressed = true; }
                    c.wrote(now);
                    if staged { c.sent += n; } else { asset = &asset[n..]; }
                }
                Err(e) if pending(&e) => (),
                Err(e) => return Err(e),
            }
            if c.sent < c.end || !asset.is_empty() {
                self.asset = asset;
                self.client = Some(c)
            }
            return Ok(());
        }
        match c.socket.read(&mut self.tx[c.received..HEAD + BODY]) {
            Ok(0) => return Ok(()),
            Ok(n) => {
                c.received += n;
                #[cfg(feature = "f1-local")]
                { self.progressed = true; }
            }
            Err(e) if pending(&e) => {
                self.client = Some(c);
                return Ok(());
            }
            Err(e) => return Err(e),
        }
        let cursor = match parse(&self.tx[..c.received]) {
            Ok(None) => {
                self.client = Some(c);
                return Ok(());
            }
            #[cfg(feature = "f1-local")]
            Ok(Some(req)) if req.method == Method::Get && station_ui(&req)
                && web::asset(req.path).is_some()
                && interfaces.is_some_and(|[sta,ap]| sta.is_some() && sta != ap)
                && interfaces.and_then(|pair| pair[0]).map(std::net::IpAddr::V4)
                    == Some(c.socket.local_addr()?.ip()) => {
                // Static STA resources only. Keep the normal Host, Origin,
                // interface and alias checks. No API or application callback.
                let mut resource = None;
                let mut error = [0; 64];
                let local = c.socket.local_addr()?.ip();
                let allowed = interfaces.ok_or(ErrorKind::InvalidInput)?;
                let shell = station_shell(&req, local, allowed);
                let (status, _) = dispatch_local(req, local, allowed, policy, &mut error,
                    |_, path, _, _| {
                        resource = web::asset(path).map(|(ty,data)| {
                            let (selected, encoding) = web::representation(path, data, &self.tx[..c.received]);
                            (ty,selected,web::versioned(path).is_some(),encoding)
                        });
                        (200,0)
                    });
                if let Some((kind, data, versioned, encoding)) = resource.filter(|_| status == 200) {
                    self.tx[..c.received].fill(0);
                    let mut head = &mut self.tx[..RESERVED];
                    head.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: ")?;
                    asset_type(&mut head, kind)?;
                    head.write_all(encoding.as_bytes())?;
                    write!(head, "Content-Length: {}\r\nConnection: close\r\nCache-Control: {}\r\n\r\n",
                        data.len(), asset_cache(false, versioned, shell && kind == "text/html"))?;
                    c.end = RESERVED - head.len();
                    c.asset_progress = Some(c.start);
                    // Fill only the unused part of the first chunk. c.sent
                    // tracks short writes across the header/body boundary.
                    let prefix = data.len().min(ASSET_CHUNK - c.end);
                    self.tx[c.end..c.end + prefix].copy_from_slice(&data[..prefix]);
                    c.end += prefix;
                    self.asset = &data[prefix..];
                    self.client = Some(c);
                    return Ok(());
                }
                Err(if status == 200 { 403 } else { status })
            }
            Ok(Some(req)) if !route(req.path) => {
                // Never dispatch application work on the observer lane.
                self.waiting = true;
                self.client = Some(c);
                return Ok(());
            }
            Ok(Some(req)) => authorize(req, c.socket.local_addr()?.ip(), interfaces, policy),
            Err(status) => Err(status),
        };
        self.answer(c, cursor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::f1_observer::{Observer, RING_BYTES};
    use std::{format, vec};

    fn request(
        verb: &str,
        path: &str,
        auth: &str,
        host: &str,
        origin: &str,
        local: &str,
        ap: &str,
    ) -> Result<(u64, u64), u16> {
        let wire=format!("{verb} {path} HTTP/1.1\r\nHost: {host}\r\nOrigin: http://{origin}\r\nAuthorization: Basic {auth}\r\nX-CSRF-Token: {}\r\n\r\n","ab".repeat(16));
        let p = Policy::new("localhost", "dTpw", [0xab; 16]).unwrap();
        authorize(
            parse(wire.as_bytes()).unwrap().unwrap(),
            local.parse().unwrap(),
            Some([
                Some("192.0.2.1".parse().unwrap()),
                Some(ap.parse().unwrap()),
            ]),
            &p,
        )
    }
    #[test]
    fn f1_route_interface_change_clears_the_private_buffer() {
        let mut buffers = Buffers::empty();
        let mut tx = vec![0; TX_BYTES];
        let mut server = Server::deferred(
            SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 80),
            &mut buffers,
            "dTpw",
            [1; 16],
        )
        .unwrap();
        let mut other = vec![0; TX_BYTES];
        server.attach_observer(other.as_mut_slice().try_into().unwrap(), false);
        assert!(server.observation.is_none());
        server.attach_observer(tx.as_mut_slice().try_into().unwrap(), true);
        let sta = Some(Ipv4Addr::new(192, 0, 2, 1));
        server.update_interfaces(sta, None);
        server.observation.as_mut().unwrap().tx.fill(55);
        server.update_interfaces(sta, None);
        assert_eq!(server.observation.as_ref().unwrap().tx[0], 55);
        server.update_interfaces(sta, sta);
        assert!(server
            .observation
            .as_ref()
            .unwrap()
            .tx
            .iter()
            .all(|&b| b == 0));
        let req=parse(b"GET /api/v1/observe?boot=0&after=0 HTTP/1.1\r\nHost: 192.0.2.1\r\nAuthorization: Basic dTpw\r\n\r\n").unwrap().unwrap();
        assert_eq!(
            authorize(req, sta.unwrap().into(), None, &server.policy),
            Err(403)
        );
    }

    #[test]
    fn f1_route_checks_station_before_query() {
        let sta = "192.0.2.1";
        let ap = "192.0.2.2";
        let path = "/api/v1/observe?boot=0&after=0";
        assert_eq!(request("GET", path, "dTpw", sta, sta, sta, ap), Ok((0, 0)));
        assert_eq!(request("GET", path, "", sta, sta, sta, ap), Err(401));
        assert_eq!(request("GET", path, "dTpw", sta, ap, sta, ap), Err(403));
        assert_eq!(request("GET", path, "dTpw", sta, sta, ap, ap), Err(403));
        assert_eq!(request("GET", path, "dTpw", ap, ap, ap, ap), Err(403));
        assert_eq!(request("GET", path, "dTpw", sta, sta, sta, sta), Err(403));
        assert_eq!(request("POST", path, "dTpw", sta, sta, sta, ap), Err(405));
        assert_eq!(
            request(
                "GET",
                "/api/v1/observe-ap?boot=0&after=0",
                "dTpw",
                sta,
                sta,
                sta,
                ap
            ),
            Err(409)
        );
        for q in [
            "",
            "?",
            "?boot=1",
            "?boot=01&after=0",
            "?after=1&boot=1",
            "?boot=1&after=0&after=0",
            "?boot=1&after=+1",
            "?boot=1&after=18446744073709551616",
            "?boot=1&after=%31",
        ] {
            let p = format!("/api/v1/observe{q}");
            assert_eq!(request("GET", &p, "dTpw", sta, sta, sta, ap), Err(400));
            assert_eq!(request("GET", &p, "", sta, sta, sta, ap), Err(401));
        }
        assert!(matches!(parse(b"GET /api/v1/observe?boot=0&after=0 HTTP/1.1\r\nHost: station\r\nContent-Length: 1\r\n\r\nx"),Err(400)));
    }
    #[test]
    fn f1_route_pages_fit_and_fail_closed() {
        let mut ring = vec![0; RING_BYTES];
        let mut out = vec![0; TX_BYTES];
        let mut o = Observer::new(&mut ring, [1; 24], 7, 1).unwrap();
        assert!(o.enable(2));
        for n in 1..=64 {
            assert!(o.capture(n, 1, 1, 1, 1, 1, 0, 1, &[7; 14]).is_some());
        }
        for (cursor, code, n) in [
            (Ok((0, 0)), 200, 32384),
            (Ok((7, 63)), 200, 640),
            (Ok((7, 64)), 200, 128),
            (Ok((7, 65)), 409, 12),
            (Ok((6, 0)), 409, 12),
            (Err(403), 403, 12),
            (Err(503), 503, 12),
        ] {
            let (start, end) = render(&mut out, cursor, |b, a, tx| {
                assert!(cursor.is_ok());
                o.page(b, a, 100, tx, || (101, 2))
            })
            .unwrap();
            let h = core::str::from_utf8(&out[start..end - n]).unwrap();
            assert!(h.starts_with(&format!("HTTP/1.1 {code} ")));
            assert!(h.contains(&format!("Content-Length: {n}\r\n")));
            assert!(h.contains("Cache-Control: no-store\r\n"));
            if code == 200 {
                assert!(h.contains("Content-Type: application/octet-stream\r\n"));
                assert_eq!(&out[end - n..end - n + 4], b"AFO1");
            } else {
                assert_eq!(&out[end - n..end], br#"{"ok":false}"#);
            }
        }
        let (s, e) = render(&mut out, Ok((0, 0)), |_, _, _| Err(Error::Busy)).unwrap();
        assert!(out[s..e].starts_with(b"HTTP/1.1 503 "));
    }
}
