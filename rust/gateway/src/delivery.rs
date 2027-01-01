//! Match a complete reply against an outstanding, authenticated attempt.
//! Results are provisional. Only the ledger can commit a witnessed version.
use atomfast_core::exchange::{Attempt, Operation, Outcome, Position, HEADER, MAX_ROWS, ROW};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    NoGrant,
    InvalidEnvelope,
    AmbiguousIndex,
}

pub fn match_reply(
    active: Option<&Attempt>,
    sent: &Attempt,
    expected: &[Position],
    response: &[u8],
) -> Result<[Option<Outcome>; MAX_ROWS], Error> {
    if active != Some(sent) {
        return Err(Error::NoGrant);
    }
    let header = sent
        .response_header(expected.len())
        .ok_or(Error::InvalidEnvelope)?;
    if response.len() != HEADER + ROW * expected.len() || !response.starts_with(&header) {
        return Err(Error::InvalidEnvelope);
    }
    let mut results = [None; MAX_ROWS];
    let mut seen = 0u64;
    let mut disputed = 0u64;
    for row in response[HEADER..].chunks_exact(ROW) {
        let i = u32::from_le_bytes([row[60], row[61], row[62], row[63]]) as usize;
        let pos = expected.get(i).ok_or(Error::AmbiguousIndex)?;
        let mask = 1u64 << i;
        if seen & mask != 0 {
            disputed |= mask;
        }
        seen |= mask;
        if row[..58] != pos.identity() {
            disputed |= mask;
            // An incorrect index can also implicate the actual row owner.
            for (j, candidate) in expected.iter().enumerate() {
                if row[..36] == candidate.identity()[..36] {
                    disputed |= 1u64 << j;
                }
            }
            continue;
        }
        use Outcome::*;
        results[i] = match (row[58], row[59]) {
            (1, 0) => Some(Stored),
            (2, 0) => Some(Witnessed),
            (3, 3) => Some(MissingDependency),
            (4, 4) => Some(Conflict),
            (5, 5) => Some(Retry),
            (6, 6) => return Err(Error::NoGrant),
            (7, 7) => Some(Invalid),
            (8, 8) if pos.operation == Operation::Verify => Some(NotFound),
            _ => None,
        };
    }
    for (i, item) in results.iter_mut().enumerate() {
        if disputed & (1u64 << i) != 0 {
            *item = None;
        }
    }
    Ok(results)
}

/// A row from CALL is provisional until the server is idle again.
pub fn direct(
    active: Option<&Attempt>,
    sent: &Attempt,
    expected: &[Position],
    data: &[u8],
) -> Result<Option<[Option<Outcome>; MAX_ROWS]>, Error> {
    use atomfast_core::pg;
    let body = pg::reply(active, sent, expected.len(), data).map_err(|e| {
        if e == pg::Error::Grant {
            Error::NoGrant
        } else {
            Error::InvalidEnvelope
        }
    })?;
    body.map(|v| match_reply(active, sent, expected, v))
        .transpose()
}
