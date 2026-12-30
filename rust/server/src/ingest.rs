//! Response formatter for ordinary rows after transaction processing.
//! This module does not create or verify a database or witness receipt.
use atomfast_core::exchange::{Attempt, Operation, Outcome, Position, HEADER, ROW};

pub fn response(attempt: &Attempt, decisions: &[(Position, Outcome)]) -> Option<Vec<u8>> {
    let header = attempt.response_header(decisions.len())?;
    let mut result = Vec::with_capacity(HEADER + ROW * decisions.len());
    result.extend_from_slice(&header);
    for (i, (position, outcome)) in decisions.iter().enumerate() {
        if *outcome == Outcome::NotFound && position.operation != Operation::Verify {
            return None;
        }
        result.extend_from_slice(&position.identity());
        let code = *outcome as u8;
        result.extend_from_slice(&[code, if code <= 2 { 0 } else { code }]);
        result.extend_from_slice(&(i as u32).to_le_bytes());
    }
    Some(result)
}
