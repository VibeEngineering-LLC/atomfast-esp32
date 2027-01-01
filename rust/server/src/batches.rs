//! One binary service endpoint. The HTTP listener supplies the authenticated
//! attempt, a single decoded content type and the entire bounded request body.
//! No caller-supplied attempt or transport success can substitute for a grant.
use atomfast_core::{
    batch::{request_header, Raw, WIDTH},
    exchange::{Attempt, Outcome, HEADER},
};

pub const PATH: &str = "/v1/batches";
pub const MIME: &str = "application/octet-stream";
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    Denied,
    Unavailable,
    BadRequest,
}
impl Failure {
    pub fn status(self) -> u16 {
        match self {
            Self::Denied => 403,
            Self::Unavailable => 503,
            Self::BadRequest => 400,
        }
    }
}

/// Production adapters must issue one top-level CALL, never a transaction
/// around the entire batch. The adapter rechecks the grant per commit and at
/// final readback. Only a matching independent receipt permits Witnessed.
pub trait Accept {
    fn manifest(&mut self, _a: &Attempt, _body: &[u8]) -> Result<Vec<u8>, Failure> {
        Err(Failure::Unavailable)
    }
    fn call(
        &mut self,
        active: &Attempt,
        body: &[u8],
        rows: &[Raw<'_>],
    ) -> Result<Vec<Outcome>, Failure>;
}

pub fn post(
    db: &mut impl Accept,
    active: Option<&Attempt>,
    method: &str,
    path: &str,
    content_type: &str,
    body: &[u8],
) -> Result<Vec<u8>, Failure> {
    use Failure::*;
    let a = active.ok_or(Denied)?;
    if method != "POST" || path != PATH || !content_type.eq_ignore_ascii_case(MIME) {
        return Err(BadRequest);
    }
    let count = usize::from(*body.get(123).ok_or(BadRequest)?);
    if body.len() == HEADER + count * atomfast_core::fragment::WIDTH && count != 0 {
        if body[..120] != a.response_header(count).ok_or(BadRequest)?[..120] {
            return Err(Denied);
        }
        let parts = atomfast_core::fragment::request(a, body).ok_or(BadRequest)?;
        let answer = db.manifest(a, body)?;
        validate_manifest(a, parts, &answer)?;
        return Ok(answer);
    }
    if body.len() != HEADER + count * WIDTH {
        return Err(BadRequest);
    }
    let header = request_header(a, count, body.len()).ok_or(BadRequest)?;
    if body[120..HEADER] != header[120..] {
        return Err(BadRequest);
    }
    if body[..120] != header[..120] {
        return Err(Denied);
    }
    let rows: Vec<_> = body[HEADER..]
        .chunks_exact(WIDTH)
        .map(|b| Raw::decode(b).ok_or(BadRequest))
        .collect::<Result<_, _>>()?;
    let results = db.call(a, body, &rows)?;
    if results.len() != count {
        return Err(Unavailable);
    }
    let mut decisions = Vec::with_capacity(count);
    for (row, result) in rows.iter().zip(results) {
        if result == Outcome::Revoked {
            return Err(Denied);
        }
        if !row.valid_row() && result != Outcome::Invalid {
            return Err(Unavailable);
        }
        decisions.push((row.position, result));
    }
    crate::ingest::response(a, &decisions).ok_or(Unavailable)
}

use std::io::{self, BufRead, Read, Write};
const HEAD_LIMIT: usize = 512;
fn fields(head: &[u8], authority: &str) -> Option<(bool, usize)> {
    let mut lines = std::str::from_utf8(head)
        .ok()?
        .strip_suffix("\r\n\r\n")?
        .split("\r\n");
    let lookup = match lines.next()? {
        "POST /v1/batches HTTP/1.1" => false,
        "POST /v1/grant HTTP/1.1" => true,
        _ => return None,
    };
    let (mut host, mut length, mut mime) = (false, None, false);
    for line in lines {
        let (k, v) = line.split_once(':')?;
        if k.is_empty()
            || !k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || !v.bytes().all(|b| (32..127).contains(&b) || b == 9)
        {
            return None;
        }
        let v = v.trim_matches([' ', '\t']);
        if k.eq_ignore_ascii_case("host") {
            if host || v.is_empty() || !v.eq_ignore_ascii_case(authority) {
                return None;
            }
            host = true
        } else if k.eq_ignore_ascii_case("content-type") {
            if mime || !v.eq_ignore_ascii_case(MIME) {
                return None;
            }
            mime = true
        } else if k.eq_ignore_ascii_case("content-length") {
            if length.is_some() || !v.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            length = Some(v.parse::<usize>().ok()?);
        } else if ["transfer-encoding", "content-encoding", "expect", "upgrade"]
            .iter()
            .any(|s| k.eq_ignore_ascii_case(s))
        {
            return None;
        }
    }
    length
        .filter(|n| {
            host && mime
                && if lookup {
                    *n == pg::grant::REQUEST
                } else {
                    (HEADER..=atomfast_core::batch::LIMIT).contains(n)
                }
        })
        .map(|n| (lookup, n))
}

/// Caller sets deadlines on the protected stream, retains the buffered reader
/// and supplies fresh authorization for each request. Drop on false or I/O error.
pub fn serve_one(
    input: &mut impl BufRead,
    output: &mut impl Write,
    authority: &str,
    active: Option<&Attempt>,
    db: &mut impl Accept,
) -> io::Result<bool> {
    frame(input, output, authority, |lookup, body| {
        if lookup {
            return Err(Failure::BadRequest);
        }
        post(db, active, "POST", PATH, MIME, body)
    })
}

fn frame(
    input: &mut impl BufRead,
    output: &mut impl Write,
    authority: &str,
    handle: impl FnOnce(bool, &[u8]) -> Result<Vec<u8>, Failure>,
) -> io::Result<bool> {
    let mut head = Vec::with_capacity(HEAD_LIMIT);
    let mut bounded = input.take(HEAD_LIMIT as u64);
    while head.len() < HEAD_LIMIT && !head.ends_with(b"\r\n\r\n") {
        if bounded.read_until(b'\n', &mut head)? == 0 {
            return Ok(false);
        }
    }
    let result = if let Some((lookup, n)) = fields(&head, authority) {
        let mut body = vec![0; n];
        input.read_exact(&mut body)?;
        handle(lookup, &body)
    } else {
        Err(Failure::BadRequest)
    };
    let keep = result.is_ok();
    match result {
        Ok(body) => {
            write!(output,"HTTP/1.1 200 OK\r\nContent-Type: {MIME}\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\r\n",body.len())?;
            output.write_all(&body)?;
        }
        Err(e) => write!(
            output,
            "HTTP/1.1 {} Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            e.status()
        )?,
    }
    output.flush()?;
    Ok(keep)
}

/// Adapter for a dedicated connection with the M1 CALL already prepared.
/// Its owner authenticates, prepares once, enforces deadlines and drops a
/// failed connection. One call consumes exactly one response through Sync.
pub struct PgConnection<S> {
    stream: S,
    usable: bool,
}
impl<S> PgConnection<S> {
    pub fn prepared(stream: S) -> Self {
        Self {
            stream,
            usable: true,
        }
    }
    pub fn usable(&self) -> bool {
        self.usable
    }
}

fn validate_manifest(a: &Attempt, parts: &[u8], answer: &[u8]) -> Result<(), Failure> {
    use atomfast_core::{
        exchange::{Operation, ROW},
        fragment::{Fragment, WIDTH},
    };
    let n = parts.len() / WIDTH;
    if answer.len() != HEADER + ROW * n
        || answer[..HEADER] != a.response_header(n).ok_or(Failure::Unavailable)?
    {
        return Err(Failure::Unavailable);
    }
    let mut seen = 0u64;
    for r in answer[HEADER..].chunks_exact(ROW) {
        let i = u32::from_le_bytes(r[60..64].try_into().unwrap()) as usize;
        if i >= n || seen & (1 << i) != 0 {
            return Err(Failure::Unavailable);
        }
        seen |= 1 << i;
        let f = Fragment::decode(&parts[i * WIDTH..(i + 1) * WIDTH]).ok_or(Failure::BadRequest)?;
        if f.identity() != r[..58] {
            return Err(Failure::Unavailable);
        }
        match (r[58], r[59]) {
            (1 | 2, 0) | (3, 3) | (4, 4) | (5, 5) | (7, 7) => (),
            (8, 8) if f.operation() == Operation::Verify => (),
            (6, 6) => return Err(Failure::Denied),
            _ => return Err(Failure::Unavailable),
        }
    }
    Ok(())
}
impl<S: Read + Write> PgConnection<S> {
    fn exchange(&mut self, a: &Attempt, body: &[u8], count: usize) -> Result<Vec<u8>, Failure> {
        use atomfast_core::pg;
        if !self.usable {
            return Err(Failure::Unavailable);
        }
        self.usable = false;
        let mut head = [0; 19];
        for part in pg::bind(a, body, &mut head).ok_or(Failure::BadRequest)? {
            self.stream
                .write_all(part)
                .map_err(|_| Failure::Unavailable)?;
        }
        self.stream.flush().map_err(|_| Failure::Unavailable)?;
        let mut rx = [0; pg::RX];
        let mut used = 0;
        let bytes = loop {
            let n = self
                .stream
                .read(&mut rx[used..])
                .map_err(|_| Failure::Unavailable)?;
            if n == 0 {
                return Err(Failure::Unavailable);
            }
            used += n;
            if let Some(r) = pg::reply(Some(a), a, count, &rx[..used]).map_err(|e| {
                if e == pg::Error::Grant {
                    Failure::Denied
                } else {
                    Failure::Unavailable
                }
            })? {
                break r;
            }
        };

        Ok(bytes.to_vec())
    }
}
impl<S: Read + Write> Accept for PgConnection<S> {
    fn manifest(&mut self, a: &Attempt, body: &[u8]) -> Result<Vec<u8>, Failure> {
        let parts = atomfast_core::fragment::request(a, body).ok_or(Failure::BadRequest)?;
        let answer = self.exchange(a, body, parts.len() / atomfast_core::fragment::WIDTH)?;
        validate_manifest(a, parts, &answer)?;
        self.usable = true;
        Ok(answer)
    }
    fn call(
        &mut self,
        a: &Attempt,
        body: &[u8],
        rows: &[Raw<'_>],
    ) -> Result<Vec<Outcome>, Failure> {
        use atomfast_core::exchange::ROW;
        use Outcome::*;
        let bytes = self.exchange(a, body, rows.len())?;
        let mut decisions = vec![None; rows.len()];
        for r in bytes[HEADER..].chunks_exact(ROW) {
            let index = u32::from_le_bytes(r[60..64].try_into().unwrap()) as usize;
            let row = rows.get(index).ok_or(Failure::Unavailable)?;
            if decisions[index].is_some() || row.position.identity() != r[..58] {
                return Err(Failure::Unavailable);
            }
            decisions[index] = Some(match (r[58], r[59]) {
                (1, 0) => Stored,
                (2, 0) => Witnessed,
                (3, 3) => MissingDependency,
                (4, 4) => Conflict,
                (5, 5) => Retry,
                (6, 6) => return Err(Failure::Denied),
                (7, 7) => Invalid,
                (8, 8) if row.position.operation == atomfast_core::exchange::Operation::Verify => {
                    NotFound
                }
                _ => return Err(Failure::Unavailable),
            });
        }
        let result = decisions
            .into_iter()
            .collect::<Option<Vec<_>>>()
            .ok_or(Failure::Unavailable)?;
        self.usable = true;
        Ok(result)
    }
}

use atomfast_core::pg::{
    self,
    grant::{Grant, Lookup, Scope},
};

/// One protected HTTP connection, one authenticated device, one dedicated
/// prepared database stream. No authority is inferred from HTTP headers.
pub struct Session<S, C> {
    db: PgConnection<S>,
    grant: Grant,
    area: Option<[u8; 24]>,
    lease: C,
    last: u64,
}

fn backend(e: pg::Error) -> Failure {
    if e == pg::Error::Grant {
        Failure::Denied
    } else {
        Failure::Unavailable
    }
}

impl<S: Read + Write, C: FnMut() -> Option<u64>> Session<S, C> {
    /// Supply the peer's trusted site configuration and a fresh challenge.
    /// The lease returns monotonic microseconds only while access is live.
    pub fn open(
        mut db: PgConnection<S>,
        scope: Scope,
        area: Option<[u8; 24]>,
        challenge: [u8; 24],
        mut lease: C,
    ) -> Result<Self, Failure> {
        if !db.usable() {
            return Err(Failure::Unavailable);
        }
        if scope.target == [0; 24]
            || scope.instance == [0; 24]
            || scope.generation == 0
            || scope.revision == 0
            || area.is_some_and(|id| id == [0; 24] || id == scope.instance || id == scope.target)
        {
            return Err(Failure::Denied);
        }
        let mut last = lease().ok_or(Failure::Denied)?;
        let lookup = Lookup::new(scope, challenge, last).ok_or(Failure::Denied)?;
        let mut buf = [0; pg::EXTRA];
        let query = lookup.encode(&mut buf).ok_or(Failure::Unavailable)?;
        db.stream
            .write_all(query)
            .and_then(|_| db.stream.flush())
            .map_err(|_| Failure::Unavailable)?;
        let mut used = 0;
        let grant = loop {
            let n = db
                .stream
                .read(&mut buf[used..])
                .map_err(|_| Failure::Unavailable)?;
            if n == 0 {
                return Err(Failure::Unavailable);
            }
            used += n;
            last = lease().filter(|t| *t >= last).ok_or(Failure::Denied)?;
            if let Some(g) = lookup.reply(last, &buf[..used]).map_err(backend)? {
                break g;
            }
        };
        Ok(Self {
            db,
            grant,
            area,
            lease,
            last,
        })
    }

    fn live(&mut self) -> Result<Scope, Failure> {
        let now = (self.lease)()
            .filter(|v| *v >= self.last)
            .ok_or(Failure::Denied)?;
        self.last = now;
        self.grant.live_scope(now).ok_or(Failure::Denied)
    }

    fn accept(&mut self, body: &[u8]) -> Result<Vec<u8>, Failure> {
        let scope = self.live()?;
        // Framing guarantees HEADER bytes. Only the nonce and batch number
        // are request data. post compares all remaining fields to the grant.
        let a = self
            .grant
            .attempt(
                scope.instance,
                self.last,
                u64::from_le_bytes(body[112..120].try_into().unwrap()),
                body[72..96].try_into().unwrap(),
            )
            .ok_or(Failure::BadRequest)?;
        check_sources(body, scope.instance, self.area)?;
        let response = post(&mut self.db, Some(&a), "POST", PATH, MIME, body)?;
        self.live()?;
        Ok(response)
    }

    /// Caller authenticates the peer and sets absolute I/O deadlines.
    /// On return close both halves, including any buffered pipeline.
    pub fn serve(
        mut self,
        input: &mut impl BufRead,
        output: &mut impl Write,
        authority: &str,
    ) -> io::Result<()> {
        let mut first = true;
        while frame(input, output, authority, |lookup, body| {
            let initial = std::mem::take(&mut first);
            if !lookup {
                return self.accept(body);
            }
            if !initial {
                return Err(Failure::BadRequest);
            }
            self.live()?;
            self.grant
                .service_reply(self.last, body)
                .map(|v| v.to_vec())
                .ok_or(Failure::Denied)
        })? {}
        Ok(())
    }
}

fn check_sources(body: &[u8], instance: [u8; 24], area: Option<[u8; 24]>) -> Result<(), Failure> {
    let count = usize::from(body[123]);
    let data = &body[HEADER..];
    let fragment = atomfast_core::fragment::WIDTH;
    let width = if data.len() == count * WIDTH {
        WIDTH
    } else if data.len() == count * fragment {
        fragment
    } else {
        return Err(Failure::BadRequest);
    };
    for row in data.chunks_exact(width) {
        let owner = if width == fragment && matches!(row[44], 15..=17) {
            area.ok_or(Failure::Denied)?
        } else {
            instance
        };
        if row[..24] != owner {
            return Err(Failure::Denied);
        }
    }
    Ok(())
}

#[cfg(test)]
mod session_tests {
    use super::*;
    #[test]
    fn every_row_must_belong_to_the_authenticated_source_or_its_loss_area() {
        let instance = [9; 24];
        let area = [21; 24];
        for width in [WIDTH, atomfast_core::fragment::WIDTH] {
            let mut body = vec![0; HEADER + 2 * width];
            body[123] = 2;
            let second = HEADER + width;
            for start in [HEADER, second] {
                body[start..start + 24].copy_from_slice(&instance);
                body[start + 44] = if width == WIDTH { 1 } else { 7 };
            }
            assert_eq!(check_sources(&body, instance, None), Ok(()));
            body[second..second + 24].copy_from_slice(&area);
            assert_eq!(
                check_sources(&body, instance, Some(area)),
                Err(Failure::Denied)
            );
            for kind in 15..=17 {
                body[second + 44] = kind;
                assert_eq!(check_sources(&body, instance, None), Err(Failure::Denied));
                assert_eq!(
                    check_sources(&body, instance, Some(area)),
                    if width == WIDTH {
                        Err(Failure::Denied)
                    } else {
                        Ok(())
                    }
                );
                assert_eq!(
                    check_sources(&body, instance, Some([22; 24])),
                    Err(Failure::Denied)
                );
            }
            body.pop();
            assert_eq!(
                check_sources(&body, instance, Some(area)),
                Err(Failure::BadRequest)
            );
        }
    }
}
