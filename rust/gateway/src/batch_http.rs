//! Fixed-length HTTP/1.1 profile on an already authenticated connection.
//! Never follow redirects or expose decisions from an incomplete message.
use crate::delivery::{match_reply, Error};
use atomfast_core::exchange::{Attempt, Outcome, Position, HEADER, MAX_ROWS, ROW};
use atomfast_core::pg::grant::{Grant, Lookup, ANSWER, REQUEST};
use core::fmt::Write;

pub const OVERHEAD: usize = 512;
pub const RESPONSE: usize = OVERHEAD + HEADER + MAX_ROWS * ROW;

pub fn post_header<'a>(host: &str, len: usize, buf: &'a mut [u8]) -> Option<&'a [u8]> {
    if !(HEADER..=atomfast_core::batch::LIMIT).contains(&len) {
        return None;
    }
    header("batches", host, len, buf)
}

pub fn grant_header<'a>(host: &str, buf: &'a mut [u8]) -> Option<&'a [u8]> {
    header("grant", host, REQUEST, buf)
}

fn header<'a>(path: &str, host: &str, len: usize, buf: &'a mut [u8]) -> Option<&'a [u8]> {
    if host.is_empty()
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-:[]".contains(&b))
    {
        return None;
    }
    let mut w = crate::http::Writer { dst: buf, used: 0 };
    write!(w,"POST /v1/{path} HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/octet-stream\r\nContent-Length: {len}\r\n\r\n").ok()?;
    let n = w.used;
    if n > OVERHEAD {
        return None;
    }
    Some(&buf[..n])
}
#[derive(Debug, PartialEq, Eq)]
pub enum Fault {
    Protocol,
    Denied,
    Unavailable,
    BadRequest,
    Reply(Error),
}

pub fn receive(
    active: Option<&Attempt>,
    sent: &Attempt,
    rows: &[Position],
    data: &[u8],
) -> Result<Option<[Option<Outcome>; MAX_ROWS]>, Fault> {
    let Some(body) = payload(active, sent, rows.len(), data)? else {
        return Ok(None);
    };
    match_reply(active, sent, rows, body)
        .map(Some)
        .map_err(Fault::Reply)
}

/// Validate the envelope before interpreting raw or manifest positions.
pub(crate) fn payload<'a>(
    active: Option<&Attempt>,
    sent: &Attempt,
    count: usize,
    data: &'a [u8],
) -> Result<Option<&'a [u8]>, Fault> {
    use Fault::*;
    if active != Some(sent) {
        return Err(Denied);
    }
    if count == 0 || count > MAX_ROWS || data.len() > RESPONSE {
        return Err(Protocol);
    }
    let Some(body) = binary(data, HEADER + ROW * count)? else {
        return Ok(None);
    };
    if !body.starts_with(&sent.response_header(count).ok_or(Protocol)?) {
        return Err(Protocol);
    }
    Ok(Some(body))
}

pub fn receive_grant(q: &Lookup, now: u64, data: &[u8]) -> Result<Option<Grant>, Fault> {
    let Some(body) = binary(data, ANSWER)? else {
        return Ok(None);
    };
    q.service_grant(now, body)
        .map(Some)
        .map_err(|_| Fault::Denied)
}

fn binary(data: &[u8], expected: usize) -> Result<Option<&[u8]>, Fault> {
    use Fault::*;
    if data.len() > OVERHEAD + expected {
        return Err(Protocol);
    }
    let Some(off) = data.windows(4).position(|v| v == b"\r\n\r\n") else {
        return if data.len() >= OVERHEAD {
            Err(Protocol)
        } else {
            Ok(None)
        };
    };
    if off + 4 > OVERHEAD {
        return Err(Protocol);
    }
    let header = core::str::from_utf8(&data[..off]).map_err(|_| Protocol)?;
    let mut lines = header.split("\r\n");
    let status = lines
        .next()
        .and_then(|v| v.strip_prefix("HTTP/1.1 "))
        .ok_or(Protocol)?;
    if !status.bytes().all(|c| (32..127).contains(&c)) {
        return Err(Protocol);
    }
    match status.split_once(' ').ok_or(Protocol)?.0 {
        "200" => (),
        "403" => return Err(Denied),
        "400" => return Err(BadRequest),
        "503" => return Err(Unavailable),
        _ => return Err(Protocol),
    }
    let mut length = None;
    let mut binary = false;
    for line in lines {
        let (name, value) = line.split_once(':').ok_or(Protocol)?;
        if name.is_empty()
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || !value.bytes().all(|b| (32..127).contains(&b) || b == 9)
        {
            return Err(Protocol);
        }
        let v = value.trim_matches([' ', '\t']);
        if name.eq_ignore_ascii_case("content-length") {
            if length.is_some() || !v.bytes().all(|c| c.is_ascii_digit()) {
                return Err(Protocol);
            }
            length = Some(v.parse::<usize>().map_err(|_| Protocol)?)
        } else if name.eq_ignore_ascii_case("content-type") {
            if binary || !v.eq_ignore_ascii_case("application/octet-stream") {
                return Err(Protocol);
            }
            binary = true;
        } else if ["transfer-encoding", "content-encoding", "location"]
            .iter()
            .any(|k| name.eq_ignore_ascii_case(k))
        {
            return Err(Protocol);
        }
    }
    if !binary || length != Some(expected) {
        return Err(Protocol);
    }
    let body = &data[off + 4..];
    if body.len() < expected {
        return Ok(None);
    }
    if body.len() != expected {
        return Err(Protocol);
    }
    Ok(Some(body))
}

#[cfg(test)]
mod grant_tests {
    use super::*;
    use atomfast_core::pg::grant::{Lookup, Scope};
    #[test]
    fn service_grant_checks_scope_challenge_and_elapsed_time() {
        let scope = Scope {
            worker: 1,
            target: [1; 24],
            generation: 5,
            revision: 6,
            instance: [9; 24],
        };
        let q = Lookup::new(scope, [4; 24], 100).unwrap();
        let mut answer = [0u8; 152];
        answer[..96].copy_from_slice(q.service_request());
        answer[96..120].fill(2);
        answer[120..144].fill(3);
        answer[144..].copy_from_slice(&50u64.to_le_bytes());
        let head=b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 152\r\n\r\n";
        let mut buf = [0; OVERHEAD + 152];
        buf[..head.len()].copy_from_slice(head);
        let n = head.len() + 152;
        buf[head.len()..n].copy_from_slice(&answer);
        for end in 0..n {
            assert!(receive_grant(&q, 120, &buf[..end]).unwrap().is_none());
        }
        let grant = receive_grant(&q, 120, &buf[..n]).unwrap().unwrap();
        assert_eq!(grant.deadline(), 150);
        assert_eq!(
            grant.service_reply(140, q.service_request()).unwrap()[144..],
            10u64.to_le_bytes()
        );
        assert!(grant.service_reply(150, q.service_request()).is_none());
        for t in [99, 150, 151] {
            assert!(receive_grant(&q, t, &buf[..n]).is_err());
        }
        assert!(receive_grant(&q, 120, &buf[..=n]).is_err());
        for off in 0..96 {
            let mut wrong = *q.service_request();
            wrong[off] ^= 1;
            if off < 72 {
                assert!(grant.service_reply(120, &wrong).is_none());
            }
            buf[head.len() + off] ^= 1;
            assert!(receive_grant(&q, 120, &buf[..n]).is_err());
            buf[head.len() + off] ^= 1;
        }
    }
}
