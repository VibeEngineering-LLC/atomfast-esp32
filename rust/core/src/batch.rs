//! Profile 2. One complete request for raw readings, with resolved revisions.
//! The caller owns the immutable catalog lease and the authenticated attempt.
use crate::{
    exchange::{Attempt, Kind, Operation, Position, HEADER, MAX_ROWS},
    raw,
};
pub const PREFIX: usize = 48;
pub const RAW: usize = 128;
pub const WIDTH: usize = PREFIX + RAW;
pub const LIMIT: usize = HEADER + MAX_ROWS * (PREFIX + 256);

#[derive(Clone, Copy)]
pub struct Raw<'a> {
    pub position: Position,
    pub dictionary_revision: u64,
    pub previous: u32,
    pub slot: &'a [u8; RAW],
}
fn u32le(b: &[u8]) -> u32 {
    u32::from_le_bytes(b[..4].try_into().unwrap())
}
fn u64le(b: &[u8]) -> u64 {
    u64::from_le_bytes(b[..8].try_into().unwrap())
}

impl<'a> Raw<'a> {
    /// The volume layer has already checked page ownership and CRC.
    pub fn local(
        b: &'a [u8; raw::SLOT_SIZE],
        dictionary_revision: u64,
        source_revision: u64,
        operation: Operation,
    ) -> Option<Self> {
        let m = raw::decode(b).ok()?.meta;
        let position = Position {
            instance: m.instance,
            stream: m.stream,
            seq: m.seq,
            version: m.version,
            source_revision,
            kind: Kind::Raw,
            operation,
        };
        let row = Self {
            position,
            dictionary_revision,
            previous: m.version.checked_sub(1)?,
            slot: b[32..160].try_into().ok()?,
        };
        row.valid().then_some(row)
    }
    /// CRC-32C and SHA-256 cover exactly the transmitted 128 bytes.
    pub fn fingerprint(slot: &[u8; RAW]) -> (u32, [u8; 32]) {
        use sha2::{Digest, Sha256};
        (crc32c(slot), Sha256::digest(slot).into())
    }
    fn valid(&self) -> bool {
        let p = self.position;
        let s = self.slot;
        self.dictionary_revision != 0
            && p.source_revision != 0
            && p.kind == Kind::Raw
            && p.stream == u32le(s)
            && p.version == u32le(&s[4..])
            && p.seq == u64le(&s[8..])
            && self.previous.checked_add(1) == Some(p.version)
            && match p.operation {
                Operation::Insert => p.version == 1,
                Operation::CorrectTime => p.version > 1,
                Operation::Verify => true,
            }
    }
    /// Semantic slot checks are per row, never grounds to discard good neighbours.
    pub fn body_valid(&self) -> bool {
        let s = self.slot;
        s[63] == 0
            && s[62] == 64
            && s[61] <= 1
            && s[77..80] == [0; 3]
            && s[112..] == [0; 16]
            && match (u32le(&s[56..]), s[60]) {
                (0, 0) => s[40..48] == [0; 8],
                (1, 1..=4) => true,
                _ => false,
            }
            && (s[61] == 0 || crate::decoder::decode_body(s[64..77].try_into().unwrap()).is_ok())
    }
    pub fn decode(b: &'a [u8]) -> Option<Self> {
        if b.len() != WIDTH || b[44] != 1 || b[46..48] != [128, 0] {
            return None;
        }
        let slot: &[u8; RAW] = b[PREFIX..].try_into().ok()?;
        let position = Position {
            instance: b[..24].try_into().ok()?,
            stream: u32le(slot),
            seq: u64le(&slot[8..]),
            version: u32le(&slot[4..]),
            source_revision: u64le(&b[32..]),
            kind: Kind::Raw,
            operation: match b[45] {
                1 => Operation::Insert,
                2 => Operation::CorrectTime,
                3 => Operation::Verify,
                _ => return None,
            },
        };
        Some(Self {
            position,
            dictionary_revision: u64le(&b[24..]),
            previous: u32le(&b[40..]),
            slot,
        })
    }
    pub fn valid_row(&self) -> bool {
        self.valid() && self.body_valid()
    }
}

pub fn request_header(a: &Attempt, count: usize, length: usize) -> Option<[u8; HEADER]> {
    if length > LIMIT
        || length
            < HEADER
                + count
                    .checked_mul(PREFIX + RAW)
                    .filter(|_| count <= MAX_ROWS)?
    {
        return None;
    }
    let mut h = a.response_header(count)?;
    h[121] = 0;
    h[124..].copy_from_slice(&(length as u32).to_le_bytes());
    Some(h)
}

pub fn encode(a: &Attempt, rows: &[Raw<'_>], out: &mut [u8]) -> Option<usize> {
    if rows.len() > MAX_ROWS {
        return None;
    }
    let n = HEADER + WIDTH * rows.len();
    let h = request_header(a, rows.len(), n)?;
    let out = out.get_mut(..n)?;
    if !rows.iter().all(Raw::valid_row) {
        return None;
    }
    out[..HEADER].copy_from_slice(&h);
    for (r, b) in rows.iter().zip(out[HEADER..].chunks_exact_mut(WIDTH)) {
        b[..24].copy_from_slice(&r.position.instance);
        b[24..32].copy_from_slice(&r.dictionary_revision.to_le_bytes());
        b[32..40].copy_from_slice(&r.position.source_revision.to_le_bytes());
        b[40..44].copy_from_slice(&r.previous.to_le_bytes());
        b[44..48].copy_from_slice(&[1, r.position.operation as u8, 128, 0]);
        b[PREFIX..].copy_from_slice(r.slot);
    }
    Some(n)
}

pub fn crc32c(slot: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for byte in slot {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0x82f6_3b78 & 0u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}
