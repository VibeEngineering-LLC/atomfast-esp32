//! M1 profile 2 manifest fragments (af08-exchange 104–108, 138).
//! This codec checks the wire form. The publisher must also check the
//! assembled bytes against the authoritative schema and dependency graph.
use crate::exchange::{Attempt, Operation, HEADER, MAX_ROWS};
use sha2::{Digest, Sha256};
pub const WIDTH: usize = 304;
pub const DATA: usize = 200;
pub const MAX: usize = 65536;
pub const PARTS: usize = MAX.div_ceil(DATA);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
    pub instance: [u8; 24],
    pub kind: u8,
    pub id: u64,
    pub revision: u64,
    pub dictionary: u64,
    pub source: u64,
}
impl Key {
    fn valid(self, total: usize) -> bool {
        let shape = match self.kind {
            7..=13 => (1..=MAX).contains(&total),
            15 => self.instance != [0; 24] && self.id == 1 && total == 2944,
            17 => self.instance != [0; 24] && self.id <= 16 && total == 72,
            16 => {
                self.instance != [0; 24] && self.id <= crate::loss::CAPACITY as u64 && total == 64
            }
            _ => false,
        };
        shape
            && self.id != 0
            && self.revision != 0
            && (self.kind != 7 || self.revision == 1)
            && (!matches!(self.kind, 7 | 8 | 12) || self.id <= u64::from(u32::MAX))
    }
}

#[derive(Clone, Copy)]
pub struct Object<'a> {
    key: Key,
    bytes: &'a [u8],
    digest: [u8; 32],
}
impl<'a> Object<'a> {
    pub fn new(key: Key, bytes: &'a [u8]) -> Option<Self> {
        if !key.valid(bytes.len()) {
            return None;
        }
        Some(Self {
            key,
            bytes,
            digest: Sha256::digest(bytes).into(),
        })
    }
    pub fn count(&self) -> usize {
        self.bytes.len().div_ceil(DATA)
    }
    pub fn key(&self) -> Key {
        self.key
    }
    pub fn digest(&self) -> [u8; 32] {
        self.digest
    }
    pub fn part(&self, index: u32, op: Operation) -> Option<Fragment> {
        if index as usize >= self.count() || op == Operation::CorrectTime {
            return None;
        }
        let mut b = [0; WIDTH];
        let key = self.key;
        b[..24].copy_from_slice(&key.instance);
        b[24..32].copy_from_slice(&key.dictionary.to_le_bytes());
        b[32..40].copy_from_slice(&key.source.to_le_bytes());
        b[44..48].copy_from_slice(&[key.kind, op as u8, 0, 1]);
        b[48..56].copy_from_slice(&key.id.to_le_bytes());
        b[56..64].copy_from_slice(&key.revision.to_le_bytes());
        b[64..68].copy_from_slice(&(self.bytes.len() as u32).to_le_bytes());
        b[68..72].copy_from_slice(&index.to_le_bytes());
        b[72..104].copy_from_slice(&self.digest);
        let tail = &self.bytes[index as usize * DATA..];
        let n = tail.len().min(DATA);
        b[104..104 + n].copy_from_slice(&tail[..n]);
        Some(Fragment(b))
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fragment([u8; WIDTH]);
impl Fragment {
    pub fn new(key: Key, bytes: &[u8], index: u32, op: Operation) -> Option<Self> {
        Object::new(key, bytes)?.part(index, op)
    }
    pub fn encode(&self) -> [u8; WIDTH] {
        self.0
    }
    pub fn key(&self) -> Key {
        let b = &self.0;
        let wide = |i: usize| u64::from_le_bytes(b[i..i + 8].try_into().unwrap());
        Key {
            instance: b[..24].try_into().unwrap(),
            kind: b[44],
            id: wide(48),
            revision: wide(56),
            dictionary: wide(24),
            source: wide(32),
        }
    }
    pub fn total(&self) -> usize {
        u32::from_le_bytes(self.0[64..68].try_into().unwrap()) as usize
    }
    pub fn index(&self) -> usize {
        u32::from_le_bytes(self.0[68..72].try_into().unwrap()) as usize
    }
    pub fn digest(&self) -> [u8; 32] {
        self.0[72..104].try_into().unwrap()
    }
    pub fn operation(&self) -> Operation {
        if self.0[45] == 1 {
            Operation::Insert
        } else {
            Operation::Verify
        }
    }
    pub fn payload(&self) -> &[u8] {
        &self.0[104..104 + (self.total() - self.index() * DATA).min(DATA)]
    }
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let part = Self(bytes.try_into().ok()?);
        if !part.key().valid(part.total())
            || bytes[40..44] != [0; 4]
            || !matches!(bytes[45], 1 | 3)
            || bytes[46..48] != [0, 1]
            || part.index() >= part.total().div_ceil(DATA)
            || bytes[104 + part.payload().len()..].iter().any(|&v| v != 0)
        {
            return None;
        }
        Some(part)
    }
    pub fn identity(&self) -> [u8; 58] {
        let mut out = [0; 58];
        out[..24].copy_from_slice(&self.0[..24]);
        out[28..36].copy_from_slice(&self.0[48..56]);
        out[40..48].copy_from_slice(&self.0[56..64]);
        out[48..52].copy_from_slice(&self.0[68..72]);
        out[56..].copy_from_slice(&self.0[44..46]);
        out
    }
}
/// Verify framing and the authenticated attempt before accepting any row.
pub fn request<'a>(a: &Attempt, bytes: &'a [u8]) -> Option<&'a [u8]> {
    let count = *bytes.get(123)? as usize;
    if !(1..=MAX_ROWS).contains(&count)
        || bytes.len() != HEADER + count * WIDTH
        || bytes[..HEADER] != crate::batch::request_header(a, count, bytes.len())?
    {
        return None;
    }
    let body = &bytes[HEADER..];
    for b in body.chunks_exact(WIDTH) {
        Fragment::decode(b)?;
    }
    Some(body)
}
