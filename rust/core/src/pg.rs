//! PostgreSQL 17 extended-query cycle, on a dedicated authenticated idle
//! connection. One named statement, one unnamed portal. No implicit retries.
//! PG integers are network order. M1 bytea payloads remain little-endian.
use crate::{
    batch::LIMIT,
    exchange::{Attempt, HEADER, MAX_ROWS, ROW},
};
pub const EXTRA: usize = 512;
pub const RX: usize = HEADER + MAX_ROWS * ROW + EXTRA;
pub const CALL: &[u8] = b"CALL atomfast.accept_batch($1::bytea,NULL)\0";
const SYNC: &[u8] = b"S\0\0\0\x04";
pub const END: &[u8] = b"\0\x01\0\x01E\0\0\0\x09\0\0\0\0\0S\0\0\0\x04";

pub fn prepare(buf: &mut [u8]) -> Option<usize> {
    // Parse includes one explicit parameter OID (bytea).
    let n = 4 + 3 + CALL.len() + 6;
    let out = buf.get_mut(..n + 6)?;
    out[0] = b'P';
    out[1..5].copy_from_slice(&(n as u32).to_be_bytes());
    out[5..8].copy_from_slice(b"m1\0");
    out[8..8 + CALL.len()].copy_from_slice(CALL);
    out[n - 5..n + 1].copy_from_slice(&[0, 1, 0, 0, 0, 17]);
    out[n + 1..].copy_from_slice(SYNC);
    Some(out.len())
}

/// Send the three slices in order before waiting for any reply.
pub fn bind<'a>(a: &Attempt, body: &'a [u8], head: &'a mut [u8; 19]) -> Option<[&'a [u8]; 3]> {
    let n = body.len();
    if n > LIMIT
        || !body.starts_with(&crate::batch::request_header(
            a,
            usize::from(*body.get(123)?),
            n,
        )?)
    {
        return None;
    }
    head[0] = b'B';
    head[1..5].copy_from_slice(&((n + 22) as u32).to_be_bytes());
    head[5..15].copy_from_slice(b"\0m1\0\0\x01\0\x01\0\x01");
    head[15..].copy_from_slice(&(n as u32).to_be_bytes());
    Some([head, body, END])
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Protocol,
    Backend,
    Budget,
    Grant,
    /// Complete authenticated discovery returned a different scope.
    Destination,
}
fn number(s: &[u8]) -> usize {
    u32::from_be_bytes([s[0], s[1], s[2], s[3]]) as usize
}

/// Parse a cumulative buffer. None means incomplete, including when a row
/// has arrived but Sync has not completed. On error discard the connection.
fn parse(mut b: &[u8], expected: Option<usize>) -> Result<Option<&[u8]>, Error> {
    use Error::*;
    let payload = expected.unwrap_or(0);
    if b.len() > EXTRA + payload {
        return Err(Budget);
    }
    let mut phase = if expected.is_some() { 1 } else { 0 };
    let mut result = &b[..0];
    while b.len() >= 5 {
        let n = number(&b[1..5]);
        if n < 4 {
            return Err(Protocol);
        }
        if n > payload + EXTRA - 1 {
            return Err(Budget);
        }
        if b.len() <= n {
            return Ok(None);
        }
        let (kind, v) = (b[0], &b[5..=n]);
        b = &b[n + 1..];
        match (phase, kind) {
            (_, b'E') => {
                // SQLSTATE is a separate zero-terminated field, never
                // infer the grant decision from localized message text.
                let mut fields = v
                    .split(|&b| b == 0)
                    .filter(|field| field.first() == Some(&b'C'));
                if v.ends_with(&[0, 0])
                    && fields.next() == Some(b"C42501".as_slice())
                    && fields.next().is_none()
                {
                    return Err(Grant);
                }
                return Err(Backend);
            }
            (_, b'N') if v.last() == Some(&0) => continue,
            (0, b'1') if v.is_empty() => phase = 4,
            (1, b'2') if v.is_empty() => phase = 2,
            (2, b'D')
                if v.len() == 6 + payload && v[..2] == [0, 1] && number(&v[2..]) == payload =>
            {
                result = &v[6..];
                phase = 3
            }
            (3, b'C') if v == b"CALL\0" => phase = 4,
            (4, b'Z') if v == b"I" && b.is_empty() => return Ok(Some(result)),
            _ => return Err(Protocol),
        }
    }
    Ok(None)
}
pub fn prepared(b: &[u8]) -> Result<bool, Error> {
    Ok(parse(b, None)?.is_some())
}
pub fn reply<'a>(
    active: Option<&Attempt>,
    sent: &Attempt,
    count: usize,
    b: &'a [u8],
) -> Result<Option<&'a [u8]>, Error> {
    if active != Some(sent) {
        return Err(Error::Grant);
    }
    let h = sent.response_header(count).ok_or(Error::Protocol)?;
    let result = parse(b, Some(HEADER + count * ROW))?;
    if result.is_some_and(|r| !r.starts_with(&h)) {
        return Err(Error::Protocol);
    }
    Ok(result)
}

pub mod probe;
pub mod grant;
