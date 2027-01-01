//! Single-owner HTTP/1.1 subset for the local management API.
//! One request per connection. Poll between radio turns, never inside callbacks.
#[cfg(feature = "f1")]
#[path = "observe_http.rs"]
mod observation;
#[cfg(feature = "f1-local")]
#[path = "history_gzip.rs"]
mod history_gzip;
#[path = "web.rs"]
mod web;
#[path = "portal.rs"]
mod portal;
#[path = "survey.rs"]
mod survey;
use crate::{
    discovery::{Context, Scanner},
    http::{Access, Method, Response, System},
    media::Flash,
    radio_task::Driver,
    runtime::Running,
};
use std::net::Ipv4Addr;
use std::{
    io::{self, ErrorKind, Read, Write},
    net::{SocketAddr, SocketAddrV4, TcpListener, TcpStream},
};

const HEAD: usize = 2048;
const BODY: usize = 512;
const RESERVED: usize = 512;
const LEGACY_WARNING:&[u8]=b"X-AtomFast-CSV: aggregate-battery-missing=-1, rounded=nearest-away, full=Rust, kind-seconds=nearest-half-up-min1, ts=utc-floor-seconds\r\n";
use crate::afm_store::measure_store::history::INDEX_BYTES;
const HISTORY_TIMEOUT: u64 = 15_000_000;
// 4,665 pages / 8 and 97,965 rows / 16 require at least 6,707
// owner turns (10 ms sleep each), before flash, hashing and BLE work.
// Only local raw replay gets this absolute processing limit.
const REPLAY_TIMEOUT: u64 = 180_000_000;
const DEFER: Reply = (0, 0);
const TIMEOUT: u64 = 3_000_000;
// On device the owner reserves this buffer directly in external RAM.
// Host socket fixtures use a short buffer to exercise bounded responses.
#[cfg(target_os = "espidf")]
const TX: usize = 636 * 1024 - 256;
#[cfg(all(not(target_os = "espidf"), feature = "f1-local"))]
const TX: usize = 112 * 1024;
#[cfg(all(not(target_os = "espidf"), not(feature = "f1-local")))]
const TX: usize = 48 * 1024;
pub struct Buffers {
    rx: [u8; HEAD + BODY],
    tx: [u8; RESERVED + TX + INDEX_BYTES + 4096 + core::mem::size_of::<atomfast_core::afm::Page>()],
}
#[cfg(not(target_os = "espidf"))]
impl Buffers {
    pub const fn empty() -> Self {
        Self {
            rx: [0; HEAD + BODY],
            tx: [0; RESERVED
                + TX
                + INDEX_BYTES
                + 4096
                + core::mem::size_of::<atomfast_core::afm::Page>()],
        }
    }
}
/// Provision once per boot. Use the local authority (including any non-default
/// port), canonical base64 credentials and 16 fresh random bytes from the SDK.
pub struct Policy<'a> {
    host: &'a str,
    basic: &'a str,
    token: [u8; 32],
    #[cfg(feature = "f1")]
    wifi_rev: u64,
}
impl<'a> Policy<'a> {
    pub fn new(host: &'a str, basic: &'a str, nonce: [u8; 16]) -> Option<Self> {
        if host.is_empty()
            || host.len() > 63
            || !host
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b".-:".contains(&c))
            || basic.is_empty()
            || basic.len() > 256
            || !basic
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"+/=".contains(&c))
            || nonce == [0; 16]
        {
            return None;
        }
        let mut token = [0; 32];
        let hex = b"0123456789abcdef";
        for (pair, b) in token.chunks_exact_mut(2).zip(nonce) {
            pair[0] = hex[(b >> 4) as usize];
            pair[1] = hex[(b & 15) as usize];
        }
        Some(Self {
            host,
            basic,
            token,
            #[cfg(feature = "f1")]
            wifi_rev: 0,
        })
    }
}
fn matches_secret(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .fold(0u8, |d, (x, y)| d | core::hint::black_box(x ^ y))
            == 0
}
struct Request<'a> {
    method: Method,
    path: &'a str,
    body: &'a [u8],
    host: &'a str,
    origin: Option<&'a str>,
    basic: &'a str,
    token: &'a str,
    #[cfg(feature = "f1")]
    if_match: Option<u64>,
}
fn parse(bytes: &[u8]) -> Result<Option<Request<'_>>, u16> {
    let Some(i) = bytes.windows(4).position(|w| w == b"\r\n\r\n") else {
        return if bytes.len() >= HEAD {
            Err(431)
        } else {
            Ok(None)
        };
    };
    if i + 4 > HEAD {
        return Err(431);
    }
    let mut lines = core::str::from_utf8(&bytes[..i])
        .map_err(|_| 400u16)?
        .split("\r\n");
    let mut first = lines.next().ok_or(400u16)?.split(' ');
    let method = match first.next() {
        Some("GET") => Method::Get,
        Some("POST") => Method::Post,
        _ => return Err(405),
    };
    let path = first.next().ok_or(400u16)?;
    if !path.starts_with('/')
        || !path.bytes().all(|b| b.is_ascii_graphic())
        || first.next() != Some("HTTP/1.1")
        || first.next().is_some()
    {
        return Err(400);
    }
    let mut fields = [None; 5];
    #[cfg(feature = "f1-local")]
    let mut reader = None;
    #[cfg(feature = "f1")]
    let mut if_match = None;
    for line in lines {
        let (k, v) = line.split_once(':').ok_or(400u16)?;
        if k.is_empty()
            || !k.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
            || !v.bytes().all(|c| c == 9 || (32..=126).contains(&c))
        {
            return Err(400);
        }
        #[cfg(feature = "f1")]
        if k.eq_ignore_ascii_case("If-Match") {
            let number = v
                .trim()
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .ok_or(400u16)?;
            if if_match.is_some()
                || number.is_empty()
                || !number.bytes().all(|b| b.is_ascii_digit())
                || (number.len() > 1 && number.starts_with('0'))
            {
                return Err(400);
            }
            if_match = Some(number.parse::<u64>().map_err(|_| 400u16)?);
        }
        #[cfg(feature = "f1-local")]
        if k.eq_ignore_ascii_case("X-AtomFast-Reader") && reader.replace(v.trim()).is_some() {
            return Err(400);
        }
        if k.eq_ignore_ascii_case("Transfer-Encoding") || k.eq_ignore_ascii_case("Expect") {
            return Err(400);
        }
        if let Some(j) = [
            "Host",
            "Origin",
            "Authorization",
            "X-CSRF-Token",
            "Content-Length",
        ]
        .iter()
        .position(|key| k.eq_ignore_ascii_case(key))
        {
            if fields[j].replace(v.trim()).is_some() {
                return Err(400);
            }
        }
    }
    let [host, origin, auth, token, len] = fields;
    let host = host.filter(|s| !s.is_empty()).ok_or(400u16)?;
    let digits = len.unwrap_or("0");
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(400);
    }
    let len = digits.parse::<usize>().map_err(|_| 413u16)?;
    if len > BODY {
        return Err(413);
    }
    if method == Method::Get && len != 0 {
        return Err(400);
    }
    let body = &bytes[i + 4..];
    if body.len() < len {
        return Ok(None);
    }
    if body.len() != len {
        return Err(400);
    }
    // This GET carries no HTTP entity. Forward only its validated reader label
    // through the internal request payload after checking Content-Length.
    #[cfg(feature = "f1-local")]
    let body = if method == Method::Get && path.split('?').next() == Some("/api/v1/history/full") {
        let id = reader.ok_or(400u16)?;
        if id.len() != 32
            || !id
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err(400);
        }
        id.as_bytes()
    } else {
        body
    };
    Ok(Some(Request {
        method,
        path,
        body,
        host,
        origin,
        basic: auth.and_then(|s| s.strip_prefix("Basic ")).unwrap_or(""),
        token: token.unwrap_or(""),
        #[cfg(feature = "f1")]
        if_match,
    }))
}
type Reply = (u16, usize);
fn fail(dst: &mut [u8], code: u16) -> Reply {
    dst[..12].copy_from_slice(br#"{"ok":false}"#);
    (code, 12)
}
fn dispatch(
    req: Request<'_>,
    policy: &Policy<'_>,
    dst: &mut [u8],
    handle: impl FnOnce(Method, &str, &[u8], &mut [u8]) -> Reply,
) -> Reply {
    if !req.host.eq_ignore_ascii_case(policy.host)
        || req.origin.is_some_and(|o| {
            !o.strip_prefix("http://")
                .is_some_and(|h| h.eq_ignore_ascii_case(policy.host))
        })
    {
        return fail(dst, 403);
    }
    if !matches_secret(req.basic.as_bytes(), policy.basic.as_bytes()) {
        return fail(dst, 401);
    }
    authorized(req, policy, dst, handle)
}

// Both policies share CSRF and revision validation.
fn authorized(
    req: Request<'_>, policy:&Policy<'_>, dst:&mut [u8],
    handle: impl FnOnce(Method,&str,&[u8],&mut [u8])->Reply,
) -> Reply {
    if req.method == Method::Post && !matches_secret(req.token.as_bytes(), &policy.token) {
        return fail(dst, 403);
    }
    #[cfg(feature = "f1")]
    if req.method == Method::Post
        && req.path == "/api/connect"
        && req.if_match.is_some_and(|rev| rev != policy.wifi_rev)
    {
        return fail(dst, 412);
    }
    if req.method == Method::Get && req.path == "/api/csrf-token" {
        dst[..10].copy_from_slice(b"{\"token\":\"");
        dst[10..42].copy_from_slice(&policy.token);
        dst[42..44].copy_from_slice(b"\"}");
        return (200, 44);
    }
    handle(req.method, req.path, req.body, dst)
}

// Setup diagnostics only. Never forward request data to the UART.
#[cfg(feature = "f1")]
fn report_connect(req: &Request<'_>, peer: Option<std::net::IpAddr>, policy: &Policy<'_>) {
    crate::idf_f1_start::report(format_args!(
        "SETUP POST connect peer_ok={} host_ok={} origin_present={} origin_ok={} token_ok={} revision_present={}",
        peer.is_some_and(portal::client),
        req.host == "192.168.4.1",
        req.origin.is_some(),
        req.origin == Some("http://192.168.4.1"),
        matches_secret(req.token.as_bytes(), &policy.token),
        req.if_match.is_some(),
    ));
}

// This policy is scoped to the WPA2 setup-only AP. The caller supplies a
// peer only when the actual station is disconnected in an unconfigured boot.
fn dispatch_connected(
    req: Request<'_>,
    local: std::net::IpAddr,
    allowed: [Option<Ipv4Addr>; 2],
    peer: Option<std::net::IpAddr>,
    policy: &Policy<'_>,
    scan: &mut survey::Survey,
    dst: &mut [u8],
    handle: impl FnOnce(Method, &str, &[u8], &mut [u8]) -> Reply,
) -> Reply {
    if !cfg!(feature = "f1") || allowed != [None, Some(portal::AP)] || local != portal::AP || peer.is_none() {
        return dispatch_local(req,local,allowed,policy,dst,handle);
    }
    if !peer.is_some_and(portal::client) || req.host!="192.168.4.1"
        || req.origin.is_some_and(|o|o!="http://192.168.4.1") {
        return fail(dst,403)
    }
    let name=match (req.method,req.path) {
        (Method::Get,"/api/status"|"/api/csrf-token")=>None,
        (Method::Get,"/api/live")=>Some("live"),
        (Method::Get,"/api/meas")=>Some("meas"),
        (Method::Get,p) if p.starts_with("/api/meas/results?")=>Some("results"),
        (Method::Get,p) if p.starts_with("/api/v1/history?kind=1&")=>Some("history"),
        (Method::Get,"/api/scan")=>Some("scan"),
        (Method::Get,"/api/scan?refresh=1")=>{
            if !matches_secret(req.token.as_bytes(),&policy.token) {return fail(dst,403)}
            Some("refresh")
        }
        (Method::Post,"/api/connect")=>{
            if req.origin.is_none() {return fail(dst,403)}
            #[cfg(feature = "f1")]
            if req.if_match.is_none() {return fail(dst,412)}
            None
        }
        _=>return dispatch_local(req,local,allowed,policy,dst,handle),
    };
    let reply=authorized(req,policy,dst,|m,path,body,out|match path {
        "/api/connect" if !scan.compatible(body)=>fail(out,400),
        "/api/live"=>handle(m,"/api/status",body,out),
        "/api/status"=>setup_status(None,portal::AP,policy,out),
        "/api/scan"|"/api/scan?refresh=1"=>scan.reply(path!="/api/scan",out),
        _=>handle(m,path,body,out),
    });
    if let Some(tag)=name.filter(|_|reply!=DEFER) {
        crate::idf_f1_start::report(format_args!("HTTP {} status={} bytes={}",tag,reply.0,reply.1));
    }
    reply
}

fn setup_status(station:Option<Ipv4Addr>,ip:Ipv4Addr,policy:&Policy<'_>,out:&mut [u8])->Reply {
    // Wifi::poll warns on the first STA address while AP is up.
    // Don't direct users back to the setup page on an IP collision.
    let mut buf = &mut out[..];
    let result = match station.filter(|s| !s.is_unspecified()) {
        Some(s) if s == ip => {
            buf.write_all(br#"{"setup_closing":true,"station_ip":null}"#)
        }
        Some(s) => write!(buf, r#"{{"setup_closing":true,"station_ip":"{s}"}}"#),
        None => buf.write_all(br#"{"setup_closing":false,"station_ip":null}"#),
    };
    let remaining = buf.len();
    if result.is_err() {
        return fail(out, 503);
    }
    let n = out.len() - remaining;
    #[cfg(feature = "f1")]
    let n = {
        let mut tail = &mut out[n - 1..];
        if write!(tail, r#","wifi_rev":"{}"}}"#, policy.wifi_rev).is_err() {
            return fail(out, 503);
        }
        let remaining = tail.len();
        out.len() - remaining
    };
    (200, n)
}

// Only resources used by the embedded F1 station UI. All other requests
// keep the existing authenticated dispatcher, including observer traffic.
#[cfg(feature = "f1-local")]
fn station_ui(req: &Request<'_>) -> bool {
    match req.method {
        Method::Get => web::versioned(req.path).is_some() || matches!(req.path,
            "/" | "/setup" | "/system" | "/settings" | "/readings" | "/history"
            | "/measure" | "/series" | "/icon.svg" | "/ui-theme.css" | "/gateway.css"
            | "/measure.css" | "/gateway.js" | "/freshness.js" | "/stream.js"
            | "/full.js" | "/sha256.js" | "/measure.js" | "/measure_form.js"
            | "/api/status" | "/api/csrf-token" | "/api/ble/cands" | "/api/meas"
            | "/api/v1/losses")
            || matches!(req.path.split_once('?').map(|(path, _)| path),
                Some("/api/meas/results" | "/api/meas/results.csv" | "/api/meas/results.v1.csv"
                     | "/api/meas/journal" | "/api/v1/history" | "/api/v1/history/full"
                     | "/api/v1/losses" | "/api/v1/ble-gaps")),
        Method::Post => matches!(req.path,
            "/api/ble/manual" | "/api/ble/select" | "/api/ble/rescan" | "/api/ble/cancel"
            | "/api/ble/forget" | "/api/time" | "/api/connect" | "/api/v1/meas/start"
            | "/api/meas/pause" | "/api/meas/resume" | "/api/meas/stop" | "/api/meas/journal-save"),
    }
}

// Classify each accepted request by the socket address, including the
// interval when both interfaces are up. Never promote an ambiguous IP to STA.
fn dispatch_local(
    req: Request<'_>,
    local: std::net::IpAddr,
    [station, setup]: [Option<Ipv4Addr>; 2],
    policy: &Policy<'_>,
    dst: &mut [u8],
    handle: impl FnOnce(Method, &str, &[u8], &mut [u8]) -> Reply,
) -> Reply {
    let Ok(ip) = req.host.parse::<Ipv4Addr>() else {
        return fail(dst, 403);
    };
    if ip.is_unspecified() || local != ip || ![station, setup].contains(&Some(ip)) {
        return fail(dst, 403);
    }
    #[cfg(feature = "f1-local")]
    if station == Some(ip) && setup != Some(ip) && station_ui(&req) {
        #[cfg(not(feature = "f1"))]
        if req.method == Method::Post && req.path == "/api/connect" { return fail(dst, 412); }
        // The UI requires an explicit local Origin for writes. Preserve the
        // existing authenticated non-browser client path without Origin.
        if req.origin.is_some_and(|o| o.strip_prefix("http://") != Some(req.host))
            || (req.method == Method::Post && req.origin.is_none()
                && !matches_secret(req.basic.as_bytes(), policy.basic.as_bytes()))
        {
            return fail(dst, 403);
        }
        #[cfg(feature = "f1")]
        if req.method == Method::Post && req.path == "/api/connect" && req.if_match.is_none() {
            return fail(dst, 412);
        }
        return authorized(req, policy, dst, |m, path, body, out| {
            let route = if m == Method::Get && path == "/setup" { "/system" } else { path };
            handle(m, route, body, out)
        });
    }
    let scoped = Policy {
        host: req.host,
        basic: policy.basic,
        token: policy.token,
        #[cfg(feature = "f1")]
        wifi_rev: policy.wifi_rev,
    };
    dispatch(req, &scoped, dst, |m, path, body, out| {
        if setup != Some(ip) {
            // Preserve the existing station alias for system settings.
            return handle(
                m,
                if m == Method::Get && path == "/setup" {
                    "/system"
                } else {
                    path
                },
                body,
                out,
            );
        }
        match (m, path) {
            (Method::Get, "/") => handle(m, "/setup", body, out),
            (
                Method::Get,
                "/setup" | "/setup.js" | "/ui-theme.css" | "/gateway.css" | "/icon.svg",
            )
            | (Method::Post, "/api/connect") => handle(m, path, body, out),
            (Method::Get, "/api/status") => setup_status(station,ip,policy,out),
            _ => fail(out, 403),
        }
    })
}

fn asset_type(head: &mut &mut [u8], kind: &str) -> io::Result<()> {
    write!(head,"{kind}; charset=utf-8\r\nX-Content-Type-Options: nosniff\r\nContent-Security-Policy: default-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'\r\n")
}

// Match the original STA request, before /setup is rewritten to /system.
// Only immutable HTML skeletons qualify. All live values arrive via APIs.
fn station_shell(req: &Request<'_>, local: std::net::IpAddr, [sta, ap]: [Option<Ipv4Addr>; 2]) -> bool {
    cfg!(feature = "f1-local") && req.method == Method::Get
        && sta != ap && sta.map(std::net::IpAddr::V4) == Some(local)
        && matches!(req.path, "/" | "/readings" | "/measure" | "/system")
}

fn asset_cache(public_page: bool, versioned: bool, shell: bool) -> &'static str {
    if public_page { "no-cache, no-store" }
    else if versioned { "private, max-age=31536000, immutable" }
    else if shell { "private, max-age=60, must-revalidate" }
    else { "no-store" }
}

struct Client {
    socket: TcpStream,
    start: u64,
    deferred: bool,
    #[cfg(feature = "f1-local")]
    zipping: bool,
    replay_turn: Option<u64>,
    asset_progress: Option<u64>,
    received: usize,
    remaining: usize,
    sent: usize,
    end: usize,
}
// Only successful STA asset writes renew the idle deadline. Keep the
// original start for a hard cap, even when a peer accepts one byte per turn.
const ASSET_TIMEOUT: u64 = 15_000_000;
impl Client {
    fn incoming(socket: TcpStream, start: u64) -> Self {
        Self {
            socket,
            start,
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
    }

    fn expired(&self, now: u64, limit: u64) -> bool {
        if let Some(last) = self.asset_progress {
            return now < self.start || now - self.start >= ASSET_TIMEOUT
                || now < last || now - last >= TIMEOUT;
        }
        now < self.start || now - self.start >= limit
    }

    fn wrote(&mut self, now: u64) {
        if self.asset_progress.is_some() {
            self.asset_progress = Some(now);
        }
    }
}
// Only the owner replaces the listening socket, never a pending request.
// A successful bind alone is not evidence that accept works.
struct Listener {
    socket: Option<TcpListener>,
    addr: SocketAddr,
    failed_since: Option<u64>,
    rebuilds: u32,
}
impl Listener {
    fn open(addr: SocketAddr) -> io::Result<TcpListener> {
        let socket = TcpListener::bind(addr)?;
        socket.set_nonblocking(true)?;
        Ok(socket)
    }
    fn bind(addr: SocketAddrV4) -> io::Result<Self> {
        let socket = Self::open(addr.into())?;
        let addr = if addr.port() == 0 {
            socket.local_addr()?
        } else {
            addr.into()
        };
        Ok(Self {
            socket: Some(socket),
            addr,
            failed_since: None,
            rebuilds: 0,
        })
    }
    #[cfg(test)]
    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.socket
            .as_ref()
            .ok_or(ErrorKind::NotConnected)?
            .local_addr()
    }
    fn ready(&self) -> bool {
        self.failed_since.is_none() && self.socket.is_some()
    }
    fn attempt(
        &mut self,
        now: u64,
        accept: impl FnOnce(&TcpListener) -> io::Result<(TcpStream, SocketAddr)>,
    ) -> io::Result<(TcpStream, SocketAddr)> {
        // First bind belongs to the normal service loop. A transient failure
        // must leave Wi-Fi and the other network services under their owner.
        if self.socket.is_none() && self.failed_since.is_none() {
            let SocketAddr::V4(addr) = self.addr else {
                return Err(ErrorKind::InvalidInput.into());
            };
            match Self::bind(addr) {
                Ok(bound) => *self = bound,
                Err(e) => {
                    self.failed_since = Some(now);
                    return Err(e);
                }
            }
        }
        let result = match self.socket.as_ref() {
            Some(socket) => accept(socket),
            None => Err(ErrorKind::NotConnected.into()),
        };
        if result
            .as_ref()
            .err()
            .is_none_or(|e| e.kind() == ErrorKind::WouldBlock)
        {
            self.failed_since = None;
        } else {
            let since = self.failed_since.get_or_insert(now);
            if now.saturating_sub(*since) >= crate::supervisor::LOCAL {
                *since = now;
                self.rebuilds = self.rebuilds.saturating_add(1);
                self.socket = None;
                self.socket = Some(Self::open(self.addr)?);
            }
        }
        result
    }
}
#[cfg(all(feature = "f1", any(test, target_os = "espidf")))]
fn ap_response(
    [station, setup]: [Option<Ipv4Addr>; 2],
    local: std::net::IpAddr,
    status: u16,
) -> bool {
    (200..300).contains(&status)
        && station != setup
        && setup.is_some_and(|ip| !ip.is_unspecified() && local == ip)
}
#[cfg(all(test, feature = "f1"))]
#[test]
fn ap_response_only_on_unambiguous_success() {
    let a = Ipv4Addr::new(192, 0, 2, 1);
    let s = Ipv4Addr::new(192, 0, 2, 2);
    let pair = [Some(s), Some(a)];
    assert!(ap_response(pair, a.into(), 200));
    assert!(!ap_response(pair, s.into(), 200));
    assert!(!ap_response([Some(a); 2], a.into(), 200));
    for status in [0, 302, 403, 503] {
        assert!(!ap_response(pair, a.into(), status));
    }
}
#[cfg(all(feature = "f1-local", any(test, target_os = "espidf")))]
#[derive(Default, Clone, Copy)]
struct ScanStats {
    start: u64,
    active: u32,
    scan: u32,
    defers: u16,
}
#[cfg(all(feature = "f1-local", any(test, target_os = "espidf")))]
impl ScanStats {
    fn record(&mut self, start: u64, end: u64, read: bool, deferred: bool) {
        let us = end.saturating_sub(start).min(u32::MAX as u64) as u32;
        self.active = self.active.saturating_add(us);
        if read { self.scan = self.scan.saturating_add(us); }
        if deferred { self.defers = self.defers.saturating_add(1); }
    }
}
pub struct Server<'a> {
    portal:portal::Portal,
    #[cfg(feature = "f1")]
    observation: Option<observation::Lane<'a>>,
    listener: Listener,
    restart: Option<u64>,
    interfaces: Option<[Option<Ipv4Addr>; 2]>,
    client: Option<Client>,
    // STA-only budget: listener, two active, four queued, SNTP, two idle.
    // Store no request bytes. A socket's original deadline always travels with it.
    #[cfg(feature = "f1-local")]
    idle: [Option<(TcpStream,u64)>;2],
    readings: Option<crate::cold::readings::Readings>,
    #[cfg(feature = "f1-local")]
    history: crate::cold::history::History,
    #[cfg(feature = "f1-local")]
    progressed: bool,
    #[cfg(all(feature = "f1-local", target_os = "espidf"))]
    stats: ScanStats,
    #[cfg(all(feature = "f1", target_os = "espidf"))]
    trigger_ap: bool,
    preview: Option<crate::cold::preview::Job>,
    job: Option<crate::runtime::results::Results>,
    buffers: &'a mut Buffers,
    policy: Policy<'a>,
}
fn pending(e: &io::Error) -> bool {
    matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted)
}
impl<'a> Server<'a> {
    pub fn bind(
        addr: SocketAddrV4,
        buffers: &'a mut Buffers,
        policy: Policy<'a>,
    ) -> io::Result<Self> {
        Ok(Self::with_listener(Listener::bind(addr)?, buffers, policy))
    }
    fn with_listener(listener: Listener, buffers: &'a mut Buffers, policy: Policy<'a>) -> Self {
        Self {
            listener,
            restart: None,
            interfaces: None,
            portal:Default::default(),
            #[cfg(feature = "f1")]
            observation: None,
            client: None,
            #[cfg(feature = "f1-local")]
            idle: [None,None],
            readings: None,
            #[cfg(feature = "f1-local")]
            history: Default::default(),
            #[cfg(feature = "f1-local")]
            progressed: false,
            #[cfg(all(feature = "f1-local", target_os = "espidf"))]
            stats: ScanStats::default(),
            #[cfg(all(feature = "f1", target_os = "espidf"))]
            trigger_ap: false,
            preview: None,
            job: None,
            buffers,
            policy,
        }
    }
    #[cfg(any(test, target_os = "espidf"))]
    fn deferred(
        addr: SocketAddrV4,
        buffers: &'a mut Buffers,
        basic: &'a str,
        nonce: [u8; 16],
    ) -> io::Result<Self> {
        let policy = Policy::new("localhost", basic, nonce).ok_or(ErrorKind::InvalidInput)?;
        let listener = Listener {
            socket: None,
            addr: addr.into(),
            failed_since: None,
            rebuilds: 0,
        };
        let mut server = Self::with_listener(listener, buffers, policy);
        server.interfaces = Some([None, None]);
        Ok(server)
    }
    #[cfg(target_os = "espidf")]
    pub(crate) fn board(
        buffers: &'a mut Buffers,
        basic: &'a str,
        nonce: [u8; 16],
    ) -> io::Result<Self> {
        Self::deferred(
            SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 80),
            buffers,
            basic,
            nonce,
        )
    }
    /// HTTP on port 80. Verify the destination address of the accepted
    /// socket, even when station and setup interfaces are both present.
    pub fn local(buffers: &'a mut Buffers, basic: &'a str, nonce: [u8; 16]) -> io::Result<Self> {
        let policy = Policy::new("localhost", basic, nonce).ok_or(ErrorKind::InvalidInput)?;
        let mut server = Self::bind(
            SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 80),
            buffers,
            policy,
        )?;
        server.interfaces = Some([None, None]);
        Ok(server)
    }
    #[cfg(feature = "f1")]
    pub(crate) fn attach_observer(
        &mut self,
        tx: &'a mut [u8; crate::f1_observer::TX_BYTES],
        protected_station: bool,
    ) {
        self.observation = protected_station.then(|| observation::Lane::new(tx));
    }
    pub(crate) fn portal_mode(&mut self, isolated:bool){
        self.portal.configure(isolated,self.interfaces);
    }
    pub fn update_interfaces(&mut self, station: Option<Ipv4Addr>, setup: Option<Ipv4Addr>) {
        let next = Some([station, setup]);
        if self.interfaces != next {
            self.client = None;
            self.readings = None;
            #[cfg(feature = "f1-local")]
            { self.history.abandon(); self.progressed = false; self.idle = [None,None]; }
            self.preview = None;
            self.job = None;
            self.buffers.rx.fill(0);
            self.buffers.tx.fill(0);
            #[cfg(feature = "f1")]
            if let Some(lane) = &mut self.observation {
                lane.reset();
            }
            self.portal_mode(false);
            self.interfaces = next;
        }
    }
    #[cfg(test)]
    fn poll(
        &mut self,
        now: u64,
        handle: impl FnOnce(Method, &str, &[u8], &mut [u8]) -> Reply,
    ) -> io::Result<()> {
        self.poll_response(now, |m, p, b, d, _| handle(m, p, b, d))
    }
    #[cfg(feature = "f1-local")]
    fn resume_idle(&mut self, now: u64) {
        for slot in &mut self.idle {
            let Some((socket,start)) = slot.as_ref() else {continue};
            if now < *start || now - *start >= TIMEOUT {
                *slot = None;
            } else if self.client.is_none() {
                // Nonblocking peek in acceptance order. An empty first socket
                // must not prevent a later one with bytes from making progress.
                match socket.peek(&mut [0;1]) {
                    Ok(0) => *slot = None,
                    Err(e) if pending(&e) => (),
                    Err(_) => *slot = None,
                    Ok(_) => {
                        if let Some((socket,start)) = slot.take() {
                            self.client = Some(Client::incoming(socket,start));
                            #[cfg(target_os = "espidf")]
                            { self.trigger_ap = false; }
                        }
                    }
                }
            }
        }
        if self.idle[0].is_none() {
            self.idle.swap(0,1);
        }
    }

    fn poll_response(
        &mut self,
        now: u64,
        handler: impl FnOnce(Method, &str, &[u8], &mut [u8], &mut Option<(u64, usize, usize)>) -> Reply,
    ) -> io::Result<()> {
        #[cfg(feature = "f1-local")]
        { self.progressed = false; }
        self.portal.tick(now,self.listener.ready());
        #[cfg(feature = "f1-local")]
        if self.client.as_ref().is_some_and(|c| c.deferred) {
            if let Some(lane) = &mut self.observation {
                lane.park_read(self.interfaces);
            }
        }
        // Reuse the original socket, start time and parsed request bytes.
        // The normal dispatcher still validates the interface and policy.
        #[cfg(feature = "f1")]
        let handed_off = if self.client.is_none() {
            self.client = self.observation.as_mut()
                .and_then(|lane| lane.take_request(now, &mut self.buffers.rx));
            #[cfg(target_os = "espidf")]
            if self.client.is_some() {
                self.trigger_ap = false;
            }
            self.client.is_some()
        } else {
            false
        };
        #[cfg(not(feature = "f1"))]
        let handed_off = false;
        #[cfg(feature = "f1-local")]
        self.resume_idle(now);
        let Some(mut c) = self.client.take() else {
            match self.listener.attempt(now, TcpListener::accept) {
                Ok((socket, _)) => {
                    socket.set_nonblocking(true)?;
                    #[cfg(all(feature = "f1", target_os = "espidf"))]
                    {
                        self.trigger_ap = false;
                    }
                    #[cfg(feature = "f1-local")]
                    { self.progressed = true; }
                    self.client = Some(Client::incoming(socket, now));
                }
                Err(e) if pending(&e) => (),
                Err(e) => return Err(e),
            }
            return Ok(());
        };
        let limit = match c.replay_turn {
            Some(t) if now < t || now - t >= HISTORY_TIMEOUT => return Ok(()),
            Some(_) => REPLAY_TIMEOUT,
            None if c.deferred => HISTORY_TIMEOUT,
            None => TIMEOUT,
        };
        if c.expired(now, limit) {
            return Ok(());
        }
        let Buffers { rx, tx } = self.buffers;
        #[cfg(feature = "f1-local")]
        if c.zipping {
            if c.socket.take_error()?.is_some() { return Ok(()); }
            history_gzip::step(&mut c, tx, now)?;
            self.progressed = true;
            self.client = Some(c);
            return Ok(());
        }
        if c.end != 0 {
            match c.socket.write(&tx[c.sent..c.end]) {
                Ok(0) => return Ok(()),
                Ok(n) => {
                    #[cfg(feature = "f1-local")]
                    { self.progressed = true; }
                    c.sent += n;
                    c.wrote(now);
                    if c.replay_turn.is_some() {
                        c.replay_turn = Some(now)
                    }
                    if c.sent == c.end {
                        if c.remaining == 0 {
                            #[cfg(all(feature = "f1", target_os = "espidf"))]
                            if self.trigger_ap && crate::f1_ap::live::active() {
                                if let Some(at) = crate::idf_f1_start::now() {
                                    let _ = crate::f1_ap::live::trigger(at);
                                }
                            }
                            return Ok(());
                        }
                        c.sent = 0;
                        c.end = 0;
                    }
                }
                Err(e) if pending(&e) => (),
                Err(e) => return Err(e),
            }
        } else {
            if !c.deferred && !handed_off {
                match c.socket.read(&mut rx[c.received..]) {
                    Ok(0) => return Ok(()),
                    Ok(n) => {
                        c.received += n;
                        #[cfg(feature = "f1-local")]
                        { self.progressed = true; }
                    }
                    Err(e) if pending(&e) => {
                        #[cfg(feature = "f1-local")]
                        if c.received == 0 && e.kind() == ErrorKind::WouldBlock
                            && matches!(self.interfaces,Some([Some(ip),None])
                                if c.socket.local_addr().is_ok_and(|a|a.ip()==ip)) {
                            if let Some(slot) = self.idle.iter_mut().find(|slot|slot.is_none()) {
                                *slot = Some((c.socket,c.start));
                                return Ok(());
                            }
                        }
                        self.client = Some(c);
                        return Ok(());
                    }
                    Err(e) => return Err(e),
                }
            }
            let dst = &mut tx[RESERVED..];
            let mut attachment = None;
            let mut public_page=false;
            let mut versioned_asset=false;
            let mut shell=false;
            let mut mime = None;
            #[cfg(feature = "f1-local")]
            let mut encoding = "";
            #[cfg(not(feature = "f1-local"))]
            let encoding = "";
            #[cfg(feature = "f1-local")]
            let mut json_history = false;
            let mut binary_history = false;
            let mut full = false;
            let mut replay = false;
            let handle = |m, p: &str, b: &[u8], d: &mut [u8]| {
                if m == Method::Get {
                    if let Some((kind, bytes)) = web::asset(p) {
                        #[cfg(feature = "f1-local")]
                        let bytes = if self.interfaces.is_some_and(|[station, ap]| {
                            station.is_some() && station != ap && station.map(std::net::IpAddr::V4)
                                == c.socket.local_addr().ok().map(|addr| addr.ip())
                        }) {
                            let (selected, headers) = web::representation(p, bytes, &rx[..c.received]);
                            encoding = headers;
                            selected
                        } else { bytes };
                        let Some(out) = d.get_mut(..TX).and_then(|v| v.get_mut(..bytes.len()))
                        else {
                            return fail(d, 503);
                        };
                        out.copy_from_slice(bytes);
                        mime = Some(kind);
                        versioned_asset = web::versioned(p).is_some();
                        return (200, bytes.len());
                    }
                }
                #[cfg(feature = "f1-local")]
                { json_history = m == Method::Get && p.split('?').next() == Some("/api/v1/history"); }
                binary_history = cfg!(feature = "f1-local")
                    && m == Method::Get
                    && p.split('?').next() == Some("/api/v1/history/full");
                full = p.split('?').next() == Some("/api/meas/results.v1.csv");
                replay = matches!(
                    (m, p.split('?').next()),
                    (
                        Method::Get,
                        Some(
                            "/api/v1/readings"
                                | "/api/meas/journal"
                                | "/api/meas/results.csv"
                                | "/api/meas/results.v1.csv"
                        )
                    ) | (Method::Post, Some("/api/meas/journal-save"))
                ) || (cfg!(feature = "f1-local")
                    && m == Method::Get
                    && matches!(
                        p.split('?').next(),
                        Some("/api/v1/history" | "/api/v1/history/versions")
                    ));
                handler(m, p, b, d, &mut attachment)
            };
            let (status, len) = match parse(&rx[..c.received]) {
                Ok(None) => {
                    self.client = Some(c);
                    return Ok(());
                }
                Err(code) => fail(dst, code),
                #[cfg(feature = "f1")]
                Ok(Some(req)) if observation::route(req.path) => {
                    let cursor = observation::authorize(
                        req,
                        c.socket.local_addr()?.ip(),
                        self.interfaces,
                        &self.policy,
                    );
                    rx[..c.received].fill(0);
                    if let Some(lane) = self
                        .observation
                        .as_mut()
                        .filter(|lane| lane.client.is_none())
                    {
                        return lane.answer(c, cursor);
                    }
                    let fallback = if self.observation.is_some() { 503 } else { 403 };
                    fail(dst, cursor.err().unwrap_or(fallback))
                }
                Ok(Some(req)) => {
                    if let Some(allowed) = self.interfaces {
                        let local = c.socket.local_addr()?.ip();
                        shell=station_shell(&req, local, allowed);
                        let isolated=cfg!(feature = "f1") && self.portal.isolated() && allowed[0].is_none() && allowed[1].is_some_and(|ap|local==ap);
                        let peer=if isolated {c.socket.peer_addr().ok().map(|x|x.ip())} else {None};
                        let kind=if isolated {
                            match (req.method,req.path) {
                                (Method::Get,"/"|"/setup")=>Some("GET setup"),
                                (Method::Get,"/login.js")=>Some("GET script"),
                                (Method::Get,"/api/status")=>Some("GET status"),
                                (Method::Get,"/api/csrf-token")=>Some("GET csrf"),
                                (Method::Post,"/api/connect")=>Some("POST connect"),
                                _=>None
                            }
                        } else {None};
                        #[cfg(feature = "f1")]
                        if kind == Some("POST connect") {
                            report_connect(&req, peer, &self.policy);
                        }
                        let response=if let Some((ty,data))=peer.and_then(|ip|self.portal.login(&req,local,ip)){
                            if let Some(out)=dst.get_mut(..data.len()) {
                                out.copy_from_slice(data);
                                mime=Some(ty);
                                public_page=true;
                                (200,data.len())
                            } else {fail(dst,503)}
                        } else if let Some(n)=peer.and_then(|ip|self.portal.page(&req,local,ip,dst)) {
                            mime=Some("text/html");
                            public_page=true;
                            (200,n)
                        } else {
                            let reply=dispatch_connected(req,local,allowed,peer,&self.policy,&mut self.portal.survey,dst,handle);
                            #[cfg(all(feature = "f1", target_os = "espidf"))]
                            {
                                self.trigger_ap=ap_response(allowed,local,reply.0);
                            }
                            reply
                        };
                        if let Some(name)=kind {
                            crate::idf_f1_start::report(format_args!("SETUP {} status={}",name,response.0));
                        }
                        response
                    } else {
                        dispatch(req, &self.policy, dst, handle)
                    }
                }
            };
            if (status, len) == DEFER {
                c.replay_turn = replay.then_some(now);
                c.deferred = true;
                self.client = Some(c);
                return Ok(());
            }
            #[cfg(feature = "f1-local")]
            if json_history && status == 200 && attachment.is_none() && len <= TX
                && matches!(self.interfaces, Some([Some(ip),None]) if c.socket.local_addr()?.ip()==ip) {
                // Keep the original absolute replay budget through the final send.
                c.deferred = false;
                c.replay_turn = Some(now);
                let compress = history_gzip::accepts(&rx[..c.received]) && history_gzip::fits(len);
                rx[..c.received].fill(0);
                if compress {
                    history_gzip::begin(&mut c, tx, len);
                    self.progressed = true;
                } else {
                    history_gzip::frame(&mut c, tx, len, false)?;
                }
                self.client = Some(c);
                return Ok(());
            }
            // After the first header, a failed continuation must close
            // short of Content-Length, never append an HTTP error body.
            if c.remaining != 0 {
                if status != 200
                    || !full
                    || attachment.is_none()
                    || len == 0
                    || len > c.remaining
                    || len > TX
                {
                    return Ok(());
                }
                c.remaining -= len;
                c.sent = RESERVED;
                c.end = RESERVED + len;
                c.replay_turn = Some(now);
                self.client = Some(c);
                return Ok(());
            }
            let total = attachment.filter(|_| status == 200).map_or(len, |a| a.1);
            if total < len || (total > len && (!full || len == 0 || len > TX)) {
                return Ok(());
            }
            c.remaining = total - len;
            if c.remaining != 0 {
                c.deferred = true;
                c.replay_turn = Some(now);
            } else if c.deferred {
                c.start = now;
                c.replay_turn = None;
                c.deferred = false;
            }
            if c.remaining == 0 {
                rx[..c.received].fill(0);
            }
            let reason = match status {
                200 => "OK",
                202 => "Accepted",
                500 => "Internal Server Error",
                400 => "Bad Request",
                401 => "Unauthorized",
                403 => "Forbidden",
                404 => "Not Found",
                405 => "Method Not Allowed",
                409 => "Conflict",
                412 => "Precondition Failed",
                413 => "Content Too Large",
                422 => "Unprocessable Content",
                431 => "Request Header Fields Too Large",
                503 => "Service Unavailable",
                504 => "Gateway Timeout",
                _ => "Result",
            };
            let auth = if !cfg!(feature = "f1-local") && status == 401 {
                "WWW-Authenticate: Basic realm=\"AtomFast\"\r\n"
            } else {
                ""
            };
            let mut head = &mut tx[..RESERVED];
            write!(head, "HTTP/1.1 {status} {reason}\r\nContent-Type: ")?;
            if binary_history && status == 200 {
                head.write_all(b"application/octet-stream\r\nX-Content-Type-Options: nosniff\r\n")?;
            } else if let Some(kind) = mime {
                asset_type(&mut head, kind)?;
                head.write_all(encoding.as_bytes())?;
            } else if let Some((id, _, omitted)) = attachment.filter(|_| status == 200) {
                let suffix = if full { ".v1" } else { "" };
                write!(head,"text/csv; charset=utf-8\r\nContent-Disposition: attachment; filename=\"measure-{id}{suffix}.csv\"\r\n")?;
                if !full {
                    head.write_all(LEGACY_WARNING)?
                }
                if omitted != 0 {
                    write!(head, "X-AtomFast-UTC-Unknown: {omitted}\r\n")?;
                }
            } else {
                head.write_all(b"application/json\r\n")?;
            }
            let cache = asset_cache(public_page, versioned_asset && status == 200,
                shell && status == 200 && mime == Some("text/html"));
            write!(head,"Content-Length: {total}\r\nConnection: close\r\nCache-Control: {cache}\r\n{auth}\r\n")?;
            let n = RESERVED - head.len();
            c.sent = RESERVED - n;
            tx.copy_within(..n, c.sent);
            c.end = RESERVED + len;
            #[cfg(feature = "f1-local")]
            if handed_off { self.progressed = true; }
            if cfg!(feature = "f1-local") && status == 200 && mime.is_some() && !public_page {
                c.asset_progress = Some(c.start);
            }
        }
        self.client = Some(c);
        Ok(())
    }
    #[cfg(feature = "f1-local")]
    pub(crate) fn history_pending(&self) -> bool {
        self.history.pending() && self.client.as_ref().is_some_and(|c| c.deferred && c.end == 0)
    }
    #[cfg(feature = "f1-local")]
    pub(crate) fn short_turn(&self) -> bool {
        // Keep W27 history pacing. Only a completed socket operation or
        // a newly framed request or bounded compression step earns a shorter STA-only pause.
        self.history_pending() || (!self.restarting()
            && matches!(self.interfaces, Some([Some(_), None]))
            && (self.progressed || self.observation.as_ref().is_some_and(|lane| lane.progressed)))
    }
    pub fn control_ready(&self) -> bool {
        self.listener.ready()
    }
    pub fn listener_rebuilds(&self) -> u32 {
        self.listener.rebuilds
    }
    pub fn restarting(&self) -> bool {
        self.restart.is_some()
    }
    /// A disconnected client cannot retract an already committed change.
    pub fn restart_due(&self, now: u64) -> bool {
        self.restart
            .is_some_and(|t| self.client.is_none() && now.saturating_sub(t) >= 1_000_000)
    }
    /// The owner supplies the current measurement state and record count.
    pub fn turn<D: Driver, S: Scanner, F: Flash>(
        &mut self,
        now: u64,
        owner: &mut Running<'_, D, S, F>,
        system: System,
        descriptor: &mut crate::afm_store::Descriptor,
        statuses: &mut atomfast_core::afm::Page,
        records: u32,
        scratch: &mut [u8],
        page: &mut atomfast_core::afm::Page,
    ) -> io::Result<()> {
        if self.restart.is_some() && self.client.is_none() {
            return Ok(());
        }
        #[cfg(feature = "f1")]
        if let Some(lane) = &mut self.observation {
            lane.generation = owner.journal.generation();
            let parallel = self.listener.socket.as_ref().filter(|_| {
                self.client
                    .as_ref()
                    .is_some_and(|c| c.end != 0 || c.deferred)
            });
            // A failed, short observation response must not cancel regular work.
            if lane
                .poll(now, parallel, self.interfaces, &self.policy)
                .is_err()
            {
                lane.reset_active();
            }
        }
        // Single owner. No settings mutation between this snapshot and dispatch.
        #[cfg(feature = "f1")]
        {
            self.policy.wifi_rev = owner.active().map_or(0, |a| a.generation);
        }
        let mut changed = false;
        let mut readings = self.readings.take();
        #[cfg(feature = "f1-local")]
        let mut history = core::mem::take(&mut self.history);
        #[cfg(all(feature = "f1-local", target_os = "espidf"))]
        let mut stats = self.stats;
        let mut preview = self.preview.take();
        let mut job = self.job.take();
        let result = self.poll_response(now, |method, path, body, dst, attachment| {
            let access = Access {
                authorized: true,
                command: Context {
                    csrf_verified: method == Method::Post,
                    measuring: owner.measuring(),
                    records,
                },
            };
            #[cfg(feature = "f1-local")]
            if method == Method::Get && path.split('?').next() == Some("/api/v1/history/full") {
                let Ok(reader) = body.try_into() else {
                    return fail(dst, 400);
                };
                return match owner.journal.history_full(
                    path,
                    reader,
                    now,
                    descriptor,
                    statuses,
                    page,
                    &mut dst[..TX],
                ) {
                    Ok(n) => (200, n),
                    Err(code) => fail(dst, code),
                };
            }
            if method == Method::Post && matches!(path, "/api/connect" | "/api/wifi/reset") {
                #[cfg(feature = "f1")]
                let before = owner.active();
                let response = owner.station_post(path, body, access, scratch, page);
                changed = response.status == 200;
                #[cfg(feature = "f1")]
                {
                    changed &= before != owner.active();
                }
                dst[..response.json.len()].copy_from_slice(response.json);
                return (response.status, response.json.len());
            }
            #[cfg(feature = "f1-local")]
            if method == Method::Get
                && matches!(
                    path.split('?').next(),
                    Some("/api/v1/history" | "/api/v1/history/versions")
                )
            {
                #[cfg(target_os = "espidf")]
                let (at, previous) = {
                    let at = crate::idf_f1_start::now().unwrap_or(now);
                    if !history.pending() { stats = ScanStats { start: at, ..Default::default() }; }
                    (at, if history.pending() { history.pages_read() } else { 0 })
                };
                let step = owner.history_step(
                    &mut history,
                    path,
                    access,
                    page,
                    &mut dst[..TX],
                    now,
                );
                #[cfg(target_os = "espidf")]
                if let Some(end) = crate::idf_f1_start::now() {
                    let pages = history.pages_read();
                    stats.record(at, end, pages > previous, matches!(step, Ok(None)));
                    if matches!(step, Ok(Some(_))) {
                        crate::idf_f1_start::try_report(format_args!(
                            "HIST pages={} defer={} scan={} active={} wall={}",
                            pages, stats.defers, stats.scan, stats.active, end.saturating_sub(stats.start)));
                    }
                }
                return match step {
                    Ok(Some(n)) => (200, n),
                    Ok(None) => DEFER,
                    Err(code) => fail(dst, code),
                };
            }
            if method == Method::Get && path.split('?').next() == Some("/api/v1/readings") {
                return match owner.readings_step(&mut readings, path, access, page, &mut dst[..TX])
                {
                    Ok(Some(n)) => (200, n),
                    Ok(None) => DEFER,
                    Err(code) => fail(dst, code),
                };
            }
            if method == Method::Post && path == "/api/meas/journal-save" {
                return owner
                    .journal_save_step(
                        now,
                        &mut preview,
                        body,
                        access,
                        descriptor,
                        statuses,
                        page,
                        &mut dst[..TX],
                    )
                    .unwrap_or(DEFER);
            }
            if method == Method::Get && path.split('?').next() == Some("/api/meas/journal") {
                return owner
                    .journal_step(
                        now,
                        &mut preview,
                        path,
                        body,
                        access,
                        descriptor,
                        page,
                        &mut dst[..TX],
                    )
                    .unwrap_or(DEFER);
            }
            let ptr = dst.as_ptr();
            let Response { status, json } = match path {
                #[cfg(not(feature = "f1-local"))]
                "/api/pg/status" | "/api/pg/test" | "/api/pg/flush" | "/api/pg/connect"
                | "/api/pg/conflict" | "/api/pg/cancel" | "/api/pg/confirm" => {
                    owner.pg_command(method, path, body, access, scratch, page, dst)
                }
                #[cfg(not(feature = "f1-local"))]
                "/api/pg/config" => owner.pg_config(method, body, access, scratch, page, dst),
                _ => {
                    if method == Method::Get
                        && body.is_empty()
                        && path.starts_with("/api/v1/ble-gaps?end=")
                    {
                        owner.journal.gap_report(
                            &path["/api/v1/ble-gaps?end=".len()..],
                            access,
                            descriptor,
                            statuses,
                            page,
                            dst,
                        )
                    } else if method == Method::Get
                        && body.is_empty()
                        && path.starts_with("/api/v1/losses?page=")
                    {
                        owner.loss_details(
                            &path["/api/v1/losses?page=".len()..],
                            access,
                            descriptor,
                            page,
                            dst,
                        )
                    } else if method == Method::Get && path == "/api/v1/losses" && body.is_empty() {
                        owner.loss_summary(access, descriptor, page, dst)
                    } else if method == Method::Post && path == "/api/time" {
                        owner.time_post(now, body, access, descriptor, page, dst)
                    } else if method == Method::Get
                        && path == "/api/time/history"
                        && body.is_empty()
                    {
                        owner.time_log(access, descriptor, page, dst)
                    } else if method == Method::Get
                        && matches!(
                            path.split('?').next(),
                            Some(
                                "/api/meas"
                                    | "/api/meas/results"
                                    | "/api/meas/results.csv"
                                    | "/api/meas/results.v1.csv"
                            )
                        )
                    {
                        let (output, index) = dst.split_at_mut(TX);
                        match owner.results_part(
                            now, &mut job, path, body, access, descriptor, statuses, page, index,
                            output, true,
                        ) {
                            Ok(None) => return DEFER,
                            Ok(Some(n)) => {
                                *attachment = job.as_ref().and_then(|j| j.file_info(n));
                                return (200, n);
                            }
                            Err(reply) if reply.status == 422 => {
                                if let Some(n) = job.as_ref().and_then(|j| j.refused(output)) {
                                    return (422, n);
                                }
                                reply
                            }
                            Err(reply) => reply,
                        }
                    } else if method == Method::Post
                        && matches!(
                            path,
                            "/api/meas/start"
                                | "/api/v1/meas/start"
                                | "/api/meas/pause"
                                | "/api/meas/resume"
                                | "/api/meas/stop"
                        )
                    {
                        owner.measurement_post(
                            now, path, body, access, descriptor, statuses, page, dst,
                        )
                    } else {
                        owner.http(now, method, path, body, access, system, dst)
                    }
                }
            };
            let n = json.len();
            if ptr != json.as_ptr() {
                let mut tmp = [0; 64];
                if n > tmp.len() {
                    return fail(dst, 503);
                }
                tmp[..n].copy_from_slice(json);
                dst[..n].copy_from_slice(&tmp[..n]);
            }
            (status, n)
        });
        if self.client.as_ref().is_some_and(|c| c.deferred) {
            self.readings = readings;
            self.preview = preview;
            self.job = job;
        }
        #[cfg(feature = "f1-local")]
        {
            if !self.client.as_ref().is_some_and(|c| c.deferred) {
                history.abandon();
            }
            self.history = history;
            #[cfg(target_os = "espidf")]
            { self.stats = stats; }
        }
        if changed {
            self.restart = Some(now)
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{net::Ipv4Addr, string::String, time::Duration};
    const TEST_NONCE: [u8; 16] = [
        0x00, 0x01, 0x09, 0x0a, 0x0f, 0x10, 0x24, 0x56,
        0x78, 0x90, 0xab, 0xbc, 0xcd, 0xde, 0xef, 0xff,
    ];
    fn expected_csrf_hex() -> String {
        TEST_NONCE.iter().map(|byte| std::format!("{byte:02x}")).collect()
    }
    fn expected_csrf_json() -> String {
        std::format!(r#"{{"token":"{}"}}"#, expected_csrf_hex())
    }
    fn policy() -> Policy<'static> {
        Policy::new("localhost", "dTpw", TEST_NONCE).unwrap()
    }
    #[cfg(feature = "f1-local")]
    #[test]
    fn full_history_wire() {
        let req = |extra: &str| {
            std::format!("GET /api/v1/history/full?cut=0&part=0 HTTP/1.1\r\nHost: localhost\r\nAuthorization: Basic dTpw\r\n{extra}\r\n")
        };
        let id = "0123456789abcdef0123456789abcdef";
        let header = std::format!("X-AtomFast-Reader: {id}\r\n");
        for value in ["", "X-AtomFast-Reader: ab\r\n", &header.repeat(2)] {
            assert!(matches!(parse(req(value).as_bytes()), Err(400)));
        }
        let wire = req(&header);
        let request = parse(wire.as_bytes()).unwrap().unwrap();
        let result = dispatch(request, &policy(), &mut [0; 128], |m, path, tag, _| {
            assert!(m == Method::Get);
            assert_eq!(path, "/api/v1/history/full?cut=0&part=0");
            assert_eq!(tag, id.as_bytes());
            (200, 0)
        });
        assert_eq!(result, (200, 0));
    }
    #[test]
    fn setup_page_does_not_start_station_controls() {
        let (_, bytes) = web::asset("/setup").unwrap();
        let html = core::str::from_utf8(bytes).unwrap();
        assert!(html.contains("id=\"station\""));
        assert!(!html.contains("id=\"instrument\""));
        assert!(!html.contains("gateway.js"));
        assert!(html.contains("src=\"/setup.js\""));
        for path in [
            "/setup",
            "/setup.js",
            "/ui-theme.css",
            "/gateway.css",
            "/icon.svg",
            "/",
            "/system",
            "/gateway.js",
            "/stream.js",
            "/freshness.js",
        ] {
            assert!(web::asset(path).unwrap().1.len() <= TX, "{path}");
        }
    }
    #[cfg(feature = "f1")]
    #[test]
    fn stale_wifi_revision_never_calls_the_writer() {
        let ip = Ipv4Addr::new(192, 0, 2, 1);
        let wire=std::format!("POST /api/connect HTTP/1.1\r\nHost: {ip}\r\nAuthorization: Basic dTpw\r\nX-CSRF-Token: {}\r\nIf-Match: \"1\"\r\nContent-Length: 22\r\n\r\n{{\"ssid\":\"x\",\"pass\":\"\"}}",expected_csrf_hex());
        let req = parse(wire.as_bytes()).unwrap().unwrap();
        let mut wrote = false;
        let (code, _) = dispatch_local(
            req,
            ip.into(),
            [None, Some(ip)],
            &policy(),
            &mut [0; 128],
            |_, _, _, _| {
                wrote = true;
                (200, 0)
            },
        );
        assert_eq!((code, wrote), (412, false));
        for bad in [
            "1",
            "*",
            "W/\"1\"",
            "\"01\"",
            "\"+1\"",
            "\"1\",\"2\"",
            "\"1\"\r\nif-match: \"1\"",
            "\"18446744073709551616\"",
        ] {
            let bad_wire = wire.replace("\"1\"", bad);
            assert!(matches!(parse(bad_wire.as_bytes()), Err(400)), "{bad}");
        }
        let mut policy = policy();
        policy.wifi_rev = u64::MAX;
        let current = wire.replace("\"1\"", "\"18446744073709551615\"");
        for (iface, header, expected) in [
            ([None, Some(ip)], current.as_str(), 200),
            ([Some(ip), None], current.as_str(), 200),
            ([Some(ip), None], wire.as_str(), 412),
        ] {
            let req = parse(header.as_bytes()).unwrap().unwrap();
            let (code, _) = dispatch_local(
                req,
                ip.into(),
                iface,
                &policy,
                &mut [0; 128],
                |_, _, _, _| (200, 0),
            );
            assert_eq!(code, expected);
        }
        for path in ["/setup.js", "/gateway.js"] {
            let source = core::str::from_utf8(web::asset(path).unwrap().1).unwrap();
            assert!(source.contains("If-Match") && source.contains("wifi_rev"));
        }
    }
    #[test]
    fn setup_and_station_routes_follow_the_local_address() {
        let ap = Ipv4Addr::new(192, 0, 2, 1);
        let sta = Ipv4Addr::new(198, 51, 100, 2);
        let both = [Some(sta), Some(ap)];
        let fresh = [None, Some(ap)];
        let joined = [Some(sta), None];
        let route = |interfaces, local: Ipv4Addr, verb: &str, path: &str, body: &str| {
            let wire = std::format!("{verb} {path} HTTP/1.1\r\nHost: {local}\r\nOrigin: http://{local}\r\nAuthorization: Basic dTpw\r\nX-CSRF-Token: {}\r\nContent-Length: {}\r\n\r\n{body}", expected_csrf_hex(), body.len());
            let req = parse(wire.as_bytes()).unwrap().unwrap();
            let mut dst = [0; 128];
            let (code, n) = dispatch_local(
                req,
                local.into(),
                interfaces,
                &policy(),
                &mut dst,
                |_, p, b, out| {
                    if p == "/api/connect" {
                        assert_eq!(
                            crate::wifi_request::parse(b).unwrap().credentials().ssid(),
                            b"x"
                        );
                    }
                    out[..p.len()].copy_from_slice(p.as_bytes());
                    (200, p.len())
                },
            );
            (code, String::from(core::str::from_utf8(&dst[..n]).unwrap()))
        };
        for config in [fresh, both] {
            for path in [
                "/",
                "/setup",
                "/setup.js",
                "/gateway.css",
                "/ui-theme.css",
                "/icon.svg",
            ] {
                let expected = if path == "/" { "/setup" } else { path };
                assert_eq!(route(config, ap, "GET", path, ""), (200, expected.into()));
            }
            assert_eq!(
                route(config, ap, "GET", "/api/csrf-token", "").1,
                expected_csrf_json()
            );
            assert_eq!(
                route(
                    config,
                    ap,
                    "POST",
                    "/api/connect",
                    r#"{"ssid":"x","pass":""}"#
                ),
                (200, "/api/connect".into())
            );
        }
        assert_eq!(
            route(fresh, ap, "GET", "/api/status", "").1,
            if cfg!(feature = "f1") {
                r#"{"setup_closing":false,"station_ip":null,"wifi_rev":"0"}"#
            } else {
                r#"{"setup_closing":false,"station_ip":null}"#
            }
        );
        assert_eq!(
            route(both, ap, "GET", "/api/status", "").1,
            if cfg!(feature = "f1") {
                r#"{"setup_closing":true,"station_ip":"198.51.100.2","wifi_rev":"0"}"#
            } else {
                r#"{"setup_closing":true,"station_ip":"198.51.100.2"}"#
            }
        );
        for (method, path) in [
            ("GET", "/system"),
            ("GET", "/gateway.js"),
            ("GET", "/api/ble/cands"),
            ("POST", "/api/ble/rescan"),
            ("POST", "/api/ble/select"),
            ("POST", "/api/pg/config"),
            ("POST", "/api/wifi/reset"),
            ("GET", "/api/v1/readings"),
        ] {
            for config in [fresh, both, joined, [Some(ap), Some(ap)]] {
                assert_eq!(route(config, ap, method, path, "").0, 403, "{path}");
            }
            for config in [both, joined] {
                assert_eq!(route(config, sta, method, path, ""), (200, path.into()));
            }
        }
        assert_eq!(route(joined, sta, "GET", "/", ""), (200, "/".into()));
        assert_eq!(
            route(joined, sta, "GET", "/setup", ""),
            (200, "/system".into())
        );
        assert_eq!(route(joined, ap, "GET", "/", "").0, 403);
        assert_eq!(
            route([Some(ap), Some(ap)], ap, "GET", "/api/status", "").1,
            if cfg!(feature = "f1") {
                r#"{"setup_closing":true,"station_ip":null,"wifi_rev":"0"}"#
            } else {
                r#"{"setup_closing":true,"station_ip":null}"#
            }
        );
        for (wire, status) in [
            ("GET / HTTP/1.1\r\nHost: 192.0.2.1\r\n\r\n", 401),
            (
                "GET /system HTTP/1.1\r\nHost: 198.51.100.2\r\nAuthorization: Basic dTpw\r\n\r\n",
                403,
            ),
        ] {
            let req = parse(wire.as_bytes()).unwrap().unwrap();
            assert_eq!(
                dispatch_local(
                    req,
                    ap.into(),
                    both,
                    &policy(),
                    &mut [0; 128],
                    |_, _, _, _| panic!()
                )
                .0,
                status
            );
        }
        let wire =
            b"POST /api/connect HTTP/1.1\r\nHost: 192.0.2.1\r\nAuthorization: Basic dTpw\r\n\r\n";
        let req = parse(wire).unwrap().unwrap();
        assert_eq!(
            dispatch_local(
                req,
                ap.into(),
                fresh,
                &policy(),
                &mut [0; 128],
                |_, _, _, _| panic!()
            )
            .0,
            403
        );
    }
    #[test]
    fn framing() {
        let wire =
            b"POST /api/ble/select HTTP/1.1\r\nHost: localhost\r\nContent-Length: 2\r\n\r\n{}";
        for i in 0..wire.len() {
            assert!(parse(&wire[..i]).unwrap().is_none())
        }
        assert_eq!(parse(wire).unwrap().unwrap().body, b"{}");
        for h in [
            "Content-Length: 0\r\ncontent-length: 0",
            "Transfer-Encoding: chunked",
            "Content-Length: 513",
            "Host: localhost",
            "Origin: x\r\nOrigin: y",
            " folded: 1",
            "Content-Length: +0",
        ] {
            let s = std::format!("POST / HTTP/1.1\r\nHost: localhost\r\n{h}\r\n\r\n");
            assert!(parse(s.as_bytes()).is_err())
        }
        assert!(matches!(parse(&[b'x'; HEAD]), Err(431)));
    }
    #[test]
    fn policy_before_dispatch() {
        let mut dst = [0; 64];
        for (host, auth, origin, expected) in [
            ("localhost", "", "", 401),
            ("other", "dTpw", "", 403),
            ("localhost", "dTpw", "Origin: http://other\r\n", 403),
            ("localhost", "dTpw", "Origin: http://localhost\r\n", 200),
        ] {
            let s=std::format!("GET /api/csrf-token HTTP/1.1\r\nHost: {host}\r\nAuthorization: Basic {auth}\r\n{origin}\r\n");
            let req = parse(s.as_bytes()).unwrap().unwrap();
            let (status, n) = dispatch(req, &policy(), &mut dst, |_, _, _, _| panic!());
            assert_eq!(status, expected);
            if status == 200 {
                assert_eq!(
                    &dst[..n],
                    expected_csrf_json().as_bytes()
                )
            }
        }
        let req=parse(b"POST /api/ble/rescan HTTP/1.1\r\nHost: localhost\r\nAuthorization: Basic dTpw\r\n\r\n").unwrap().unwrap();
        assert_eq!(
            dispatch(req, &policy(), &mut dst, |_, _, _, _| panic!()).0,
            403
        );
    }

    #[test]
    fn startup_bind_fault_keeps_access_policy_and_recovers_without_reboot() {
        let occupied = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let SocketAddr::V4(addr) = occupied.local_addr().unwrap() else {
            panic!()
        };
        let mut buf = Buffers::empty();
        let mut server = Server::deferred(addr, &mut buf, "dTpw", TEST_NONCE).unwrap();
        assert!(!server.control_ready());
        assert_eq!(server.interfaces, Some([None, None]));
        assert!(server.poll(123, |_, _, _, _| panic!()).is_err());
        assert!(!server.control_ready());
        assert!(server.listener.socket.is_none());
        drop(occupied);
        server.update_interfaces(Some(Ipv4Addr::LOCALHOST), None);
        assert!(server.poll(10_000_122, |_, _, _, _| panic!()).is_err());
        assert!(server.listener.socket.is_none());
        let _ = server.poll(10_000_123, |_, _, _, _| panic!());
        assert_eq!(server.listener.local_addr().unwrap(), SocketAddr::V4(addr));
        assert_eq!(server.listener_rebuilds(), 1);
        server.poll(10_000_124, |_, _, _, _| panic!()).unwrap();
        assert!(server.control_ready());
        assert_eq!(server.interfaces, Some([Some(Ipv4Addr::LOCALHOST), None]));
        assert_eq!(server.policy.basic, "dTpw");
        assert_eq!(server.policy.token, policy().token);
    }

    #[test]
    fn deferred_boot_rejects_invalid_policy_and_accepts_healthy_listener_immediately() {
        let mut buf = Buffers::empty();
        let addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0);
        assert!(Server::deferred(addr, &mut buf, "", TEST_NONCE).is_err());
        let mut server = Server::deferred(addr, &mut buf, "dTpw", TEST_NONCE).unwrap();
        assert!(!server.control_ready());
        server.poll(7, |_, _, _, _| panic!()).unwrap();
        assert!(server.control_ready());
        assert_eq!(server.listener_rebuilds(), 0);
        assert_eq!(server.listener.addr, server.listener.local_addr().unwrap());
        assert_eq!(server.interfaces, Some([None, None]));
    }
    #[test]
    fn listener_recovers_on_original_address_after_ten_seconds_of_accept_faults() {
        let mut buf = Buffers::empty();
        let mut server = Server::bind(
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0),
            &mut buf,
            policy(),
        )
        .unwrap();
        let addr = server.listener.local_addr().unwrap();
        server.update_interfaces(Some(Ipv4Addr::LOCALHOST), None);
        for now in [5, 10_000_004] {
            assert!(server
                .listener
                .attempt(now, |_| Err(ErrorKind::ConnectionAborted.into()))
                .is_err());
            assert!(!server.control_ready());
            assert_eq!(server.listener.rebuilds, 0);
        }
        assert!(server
            .listener
            .attempt(10_000_005, |_| Err(ErrorKind::ConnectionAborted.into()))
            .is_err());
        assert_eq!(server.listener.rebuilds, 1);
        assert!(!server.control_ready());
        assert_eq!(server.listener.local_addr().unwrap(), addr);
        let mut peer = TcpStream::connect(addr).unwrap();
        peer.write_all(b"GET /api/csrf-token HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .unwrap();
        for t in 0..100 {
            server.poll(10_000_006 + t, |_, _, _, _| panic!()).unwrap();
            if t > 1 && server.client.is_none() {
                break;
            }
        }
        assert!(server.control_ready());
        assert_eq!(server.interfaces, Some([Some(Ipv4Addr::LOCALHOST), None]));
        peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut header = [0; 12];
        peer.read_exact(&mut header).unwrap();
        if cfg!(feature = "f1-local") {
            assert_eq!(&header, b"HTTP/1.1 200");
            let mut response = std::vec::Vec::new();
            peer.read_to_end(&mut response).unwrap();
            let response = std::str::from_utf8(&response).unwrap();
            assert!(!response.to_ascii_lowercase().contains("www-authenticate:"));
            assert!(response.contains("Cache-Control: no-store"));
            assert!(response.ends_with(expected_csrf_json().as_str()));
        } else {
            assert_eq!(&header, b"HTTP/1.1 401");
        }
    }
    #[test]
    fn healthy_idle_clears_failure_and_failed_rebind_is_rate_limited() {
        let mut l = Listener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
        assert!(l.attempt(0, |_| Err(ErrorKind::Other.into())).is_err());
        assert_eq!(
            l.attempt(9_999_999, |_| Err(ErrorKind::WouldBlock.into()))
                .unwrap_err()
                .kind(),
            ErrorKind::WouldBlock
        );
        assert!(l.ready());
        assert!(l
            .attempt(10_000_000, |_| Err(ErrorKind::Other.into()))
            .is_err());
        assert_eq!(l.rebuilds, 0);
        let occupied = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        l.addr = occupied.local_addr().unwrap();
        assert!(l
            .attempt(20_000_000, |_| Err(ErrorKind::Other.into()))
            .is_err());
        assert!(l.socket.is_none());
        drop(occupied);
        assert!(l.attempt(29_999_999, |_| panic!()).is_err());
        assert_eq!(l.rebuilds, 1);
        assert!(!l.ready());
        assert!(l.attempt(30_000_000, |_| panic!()).is_err());
        assert_eq!(l.rebuilds, 2);
        assert!(!l.ready());
        assert_eq!(
            l.attempt(30_000_001, TcpListener::accept)
                .unwrap_err()
                .kind(),
            ErrorKind::WouldBlock
        );
        assert!(l.ready());
    }
    #[test]
    fn interface_change_invalidates_partial_commands() {
        let mut buf = Buffers::empty();
        let mut server = Server::bind(
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0),
            &mut buf,
            policy(),
        )
        .unwrap();
        server.update_interfaces(Some(Ipv4Addr::LOCALHOST), None);
        let peer = TcpStream::connect(server.listener.local_addr().unwrap()).unwrap();
        server.poll(0, |_, _, _, _| panic!()).unwrap();
        assert!(server.client.is_some());
        server.update_interfaces(None, None);
        assert!(server.client.is_none());
        drop(peer);
    }
    #[test]
    fn history_waits_for_completion_before_sending() {
        deferred_download(None, 200);
    }
    #[test]
    fn csv_attachment_only_after_success() {
        deferred_download(Some(47), 200);
        deferred_download(Some(47), 503);
    }
    #[test]
    fn replay_deadline_is_bounded_and_scoped() {
        for (uri, closing) in [
            ("/api/meas/journal?from=1&to=3", 180),
            ("/api/meas/results", 15),
        ] {
            let mut buf = Buffers::empty();
            let mut server = Server::bind(
                SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0),
                &mut buf,
                policy(),
            )
            .unwrap();
            let mut peer = TcpStream::connect(server.listener.local_addr().unwrap()).unwrap();
            write!(
                peer,
                "GET {uri} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Basic dTpw\r\n\r\n"
            )
            .unwrap();
            server.poll(0, |_, _, _, _| panic!()).unwrap();
            for _ in 0..50 {
                server.poll(10_000, |_, _, _, _| DEFER).unwrap();
                if server.client.as_ref().unwrap().deferred {
                    break;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            for i in 1..closing {
                server.poll(i * 1_000_000, |_, _, _, _| DEFER).unwrap();
                assert!(server.client.as_ref().is_some_and(|v| v.deferred));
            }
            server
                .poll(closing * 1_000_000, |_, _, _, _| panic!())
                .unwrap();
            assert!(server.client.is_none());
        }
    }
    #[test]
    fn one_header_for_multiple_fragments_and_no_error_tail() {
        for fail_last in [false, true] {
            let mut buf = Buffers::empty();
            let mut server = Server::bind(
                SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0),
                &mut buf,
                policy(),
            )
            .unwrap();
            let mut peer = TcpStream::connect(server.listener.local_addr().unwrap()).unwrap();
            peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            peer.write_all(b"GET /api/meas/results.v1.csv?id=1 HTTP/1.1\r\nHost: localhost\r\nAuthorization: Basic dTpw\r\n\r\n").unwrap();
            server.poll(0, |_, _, _, _| panic!()).unwrap();
            let mut calls = 0;
            for i in 1..50 {
                server
                    .poll_response(i * 10_000, |_, path, _, dst, file| {
                        assert_eq!(path, "/api/meas/results.v1.csv?id=1");
                        calls += 1;
                        if calls == 2 {
                            return DEFER;
                        }
                        if calls == 4 && fail_last {
                            return fail(dst, 503);
                        }
                        *file = Some((1, 6, 2));
                        dst[..2].copy_from_slice(match calls {
                            1 => b"aa",
                            3 => b"bb",
                            4 => b"cc",
                            _ => panic!(),
                        });
                        (200, 2)
                    })
                    .unwrap();
                if server.client.is_none() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(1))
            }
            assert!(server.client.is_none());
            assert_eq!(calls, 4);
            let mut text = String::new();
            peer.read_to_string(&mut text).unwrap();
            let (head, body) = text.split_once("\r\n\r\n").unwrap();
            assert!(head.contains("measure-1.v1.csv"));
            assert!(head.contains("X-AtomFast-UTC-Unknown: 2\r\n"));
            assert!(head.contains("Content-Length: 6\r\n"));
            assert!(!head.contains("X-AtomFast-CSV:"));
            assert_eq!(body, if fail_last { "aabb" } else { "aabbcc" });
        }
    }
    fn deferred_download(id: Option<u64>, status: u16) {
        let mut buf = Buffers::empty();
        let mut server = Server::bind(
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0),
            &mut buf,
            policy(),
        )
        .unwrap();
        let mut peer = TcpStream::connect(server.listener.local_addr().unwrap()).unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        peer.write_all(b"GET /api/meas/results.csv?id=0 HTTP/1.1\r\nHost: localhost\r\nAuthorization: Basic dTpw\r\n\r\n").unwrap();
        server.poll(0, |_, _, _, _| panic!()).unwrap();
        let mut calls = 0;
        for i in 1..50 {
            server
                .poll_response(i * 10_000, |_, path, _, dst, file| {
                    assert_eq!(path, "/api/meas/results.csv?id=0");
                    calls += 1;
                    if calls < 3 {
                        dst[0] = calls;
                        return DEFER;
                    }
                    assert_eq!(dst[0], 2);
                    *file = id.map(|id| (id, 2, 0));
                    dst[..2].copy_from_slice(b"i\n");
                    (status, 2)
                })
                .unwrap();
            if server.client.is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(calls, 3);
        assert!(server.client.is_none());
        let mut text = String::new();
        peer.read_to_string(&mut text).unwrap();
        if id.is_none() || status != 200 {
            assert!(text.contains("Content-Type: application/json\r\n"));
            assert!(!text.contains("Content-Disposition"));
            return;
        }
        assert!(text.starts_with("HTTP/1.1 200 OK"));
        assert!(text.contains("Content-Type: text/csv; charset=utf-8\r\nContent-Disposition: attachment; filename=\"measure-47.csv\"\r\nX-AtomFast-CSV: aggregate-battery-missing=-1, rounded=nearest-away, full=Rust, kind-seconds=nearest-half-up-min1, ts=utc-floor-seconds\r\nContent-Length: 2\r\n"));
        assert!(text.ends_with("\r\n\r\ni\n"));
    }
    #[test]
    fn authenticated_assets_are_separate_from_api() {
        for (path, auth) in [
            ("/", false),
            ("/", true),
            ("/system", true),
            ("/icon.svg", false),
            ("/icon.svg", true),
            ("/setup", true),
            ("/readings", true),
            ("/gateway.js", true),
            ("/stream.js", false),
            ("/stream.js", true),
            ("/freshness.js", true),
            ("/gateway.css", true),
            ("/measure", false),
            ("/measure", true),
            ("/series", true),
            ("/measure.js", true),
            ("/measure_form.js", true),
            ("/ui-theme.css", true),
            ("/measure.css", true),
        ] {
            let mut buf = Buffers::empty();
            let mut server = Server::bind(
                SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0),
                &mut buf,
                policy(),
            )
            .unwrap();
            let mut peer = TcpStream::connect(server.listener.local_addr().unwrap()).unwrap();
            peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let credentials = if auth {
                "Authorization: Basic dTpw\r\n"
            } else {
                ""
            };
            write!(
                peer,
                "GET {path} HTTP/1.1\r\nHost: localhost\r\n{credentials}\r\n"
            )
            .unwrap();
            for i in 0..100 {
                server.poll(i * 10000, |_, _, _, _| panic!()).unwrap();
                if server.client.is_none() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(server.client.is_none());
            let mut response = String::new();
            peer.read_to_string(&mut response).unwrap();
            let (headers, body) = response.split_once("\r\n\r\n").unwrap();
            if auth {
                let (mime, bytes) = web::asset(path).unwrap();
                assert!(headers.contains(&std::format!("Content-Type: {mime}; charset=utf-8")));
                assert!(headers.contains("frame-ancestors 'none'"));
                assert_eq!(bytes, body.as_bytes());
            } else {
                assert!(headers.contains("401 Unauthorized"));
                assert!(!body.contains("<html"));
            }
        }
    }
    #[test]
    fn local_fragmented_post_once() {
        let mut buf = Buffers::empty();
        let mut server = Server::bind(
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0),
            &mut buf,
            policy(),
        )
        .unwrap();
        server.update_interfaces(Some(Ipv4Addr::LOCALHOST), None);
        let addr = server.listener.local_addr().unwrap();
        let idle = TcpStream::connect(addr).unwrap();
        server.poll(0, |_, _, _, _| panic!()).unwrap();
        assert!(server.client.is_some());
        server.poll(1, |_, _, _, _| panic!()).unwrap();
        server.poll(TIMEOUT, |_, _, _, _| panic!()).unwrap();
        assert!(server.client.is_none());
        drop(idle);
        let mut peer = TcpStream::connect(addr).unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        peer.write_all(std::format!("POST /api/ble/select HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Basic dTpw\r\nX-CSRF-Token: {}\r\nContent-Length: 2\r\n\r\n{{", expected_csrf_hex()).as_bytes()).unwrap();
        for _ in 0..3 {
            server.poll(TIMEOUT, |_, _, _, _| panic!()).unwrap();
        }
        peer.write_all(b"}").unwrap();
        let mut calls = 0;
        for _ in 0..500 {
            server
                .poll(TIMEOUT + 1, |m, p, b, d| {
                    assert!(m == Method::Post);
                    assert_eq!(p, "/api/ble/select");
                    assert_eq!(b, b"{}");
                    calls += 1;
                    d[..2].copy_from_slice(b"{}");
                    (200, 2)
                })
                .unwrap();
            if server.client.is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(calls, 1);
        let mut response = String::new();
        peer.read_to_string(&mut response).unwrap();
        assert!(
            response.starts_with("HTTP/1.1 200 OK\r\n")
                && response.contains("Content-Length: 2\r\n")
                && response.ends_with("\r\n\r\n{}")
        );
    }
}
