//! M1 profile 2. Fixed-size envelope and ordinary measurement reply fields.
//! No credentials or authentication decisions are carried by these types.
pub const HEADER: usize = 128;
pub const ROW: usize = 64;
pub const MAX_ROWS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Attempt {
    pub target: [u8; 24],
    pub session: [u8; 24],
    pub grant: [u8; 24],
    pub attempt: [u8; 24],
    pub database_generation: u64,
    pub binding_revision: u64,
    pub batch_generation: u64,
    pub worker: u8,
}

impl Attempt {
    pub fn response_header(&self, count: usize) -> Option<[u8; HEADER]> {
        if self.worker > 1 || !(1..=MAX_ROWS).contains(&count) {
            return None;
        }
        let mut b = [0; HEADER];
        b[..24].copy_from_slice(&self.target);
        b[24..48].copy_from_slice(&self.session);
        b[48..72].copy_from_slice(&self.grant);
        b[72..96].copy_from_slice(&self.attempt);
        b[96..104].copy_from_slice(&self.database_generation.to_le_bytes());
        b[104..112].copy_from_slice(&self.binding_revision.to_le_bytes());
        b[112..120].copy_from_slice(&self.batch_generation.to_le_bytes());
        b[120..124].copy_from_slice(&[2, 1, self.worker, count as u8]);
        b[124..].copy_from_slice(&((HEADER + count * ROW) as u32).to_le_bytes());
        Some(b)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    Raw = 1,
    Aggregate = 2,
    Environment = 3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Operation {
    Insert = 1,
    CorrectTime = 2,
    Verify = 3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    pub instance: [u8; 24],
    pub stream: u32,
    pub seq: u64,
    pub version: u32,
    pub source_revision: u64,
    pub kind: Kind,
    pub operation: Operation,
}

impl Position {
    pub fn identity(&self) -> [u8; 58] {
        let mut b = [0; 58];
        b[..24].copy_from_slice(&self.instance);
        b[24..28].copy_from_slice(&self.stream.to_le_bytes());
        b[28..36].copy_from_slice(&self.seq.to_le_bytes());
        b[36..40].copy_from_slice(&self.version.to_le_bytes());
        b[40..48].copy_from_slice(&self.source_revision.to_le_bytes());
        // Ordinary records do not carry a continuation index.
        b[56] = self.kind as u8;
        b[57] = self.operation as u8;
        b
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Outcome {
    Stored = 1,
    Witnessed = 2,
    MissingDependency = 3,
    Conflict = 4,
    Retry = 5,
    Revoked = 6,
    Invalid = 7,
    NotFound = 8,
}
