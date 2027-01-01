//! Append-only M1 receiver journal. The trusted head and the data directory
//! must be outside the database recovery boundary. No repair or auto-create.
use atomfast_core::{
    batch::{Raw, WIDTH},
    exchange::Operation,
};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    path::Path,
};

pub type Id = [u8; 24];
pub type Head = [u8; 32];
const BLOCK: u64 = 256;
type Payload = [u8; 224];

#[derive(Clone, Copy, Debug)]
pub enum Event {
    Accounting(control::Accounting),
    Eviction(Decision),
    Register {
        generation: u64,
        instance: Id,
    },
    Restore {
        expected: u64,
        operation: Id,
    },
    Manifest {
        generation: u64,
        evidence: [u8; 192],
    },
    RawVersion {
        generation: u64,
        record: [u8; WIDTH],
        clock: [u8; 16],
    },
}
#[derive(Clone, Copy, Hash, Eq, PartialEq)]
enum Key {
    Accounting(Id, u64, u32),
    Review(Id, u64, u64),
    Registration(Id),
    Restore(Id),
    Manifest(Id, u8, u64, u64),
    Raw(Id, u32, u64, u32),
}
#[derive(Default)]
struct Index {
    target: Id,
    seals: HashMap<(Id, u64), Head>,
    reviews: eviction::History,
    generation: u64,
    decisions: HashMap<Key, (Head, u64)>,
    original: HashMap<(Id, u32, u64), Head>,
    latest: HashMap<(Id, u32), u64>,
}
pub struct Journal {
    file: File,
    index: Index,
    count: u64,
    head: Head,
    fault: bool,
}
fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "journal mismatch")
}
fn header(target: Id, id: Id, g: u64) -> Payload {
    let mut p = [0; 224];
    p[..8].copy_from_slice(b"AFW1RAW1");
    p[8..16].copy_from_slice(&g.to_le_bytes());
    p[16..40].copy_from_slice(&target);
    p[40..64].copy_from_slice(&id);
    p
}
fn hash(prev: Head, p: &Payload) -> Head {
    Sha256::new()
        .chain_update(prev)
        .chain_update(p)
        .finalize()
        .into()
}
fn store(f: &mut File, p: &Payload, head: Head) -> io::Result<()> {
    let mut b = [0; 256];
    b[..224].copy_from_slice(p);
    b[224..].copy_from_slice(&head);
    f.write_all(&b)?;
    f.sync_all()
}
fn get(f: &mut impl Read, prev: Head) -> io::Result<(Payload, Head)> {
    let mut p = [0; 224];
    let mut h = [0; 32];
    f.read_exact(&mut p)?;
    f.read_exact(&mut h)?;
    if hash(prev, &p) != h {
        return Err(invalid());
    }
    Ok((p, h))
}
impl Event {
    fn encode(self) -> Payload {
        let mut p = [0; 224];
        let g = match self {
            Self::Accounting(part) => part.encode(&mut p),
            Self::Eviction(d) => d.encode(&mut p),
            Self::Register {
                generation,
                instance,
            } => {
                p[0] = 1;
                p[16..40].copy_from_slice(&instance);
                generation
            }
            Self::Restore {
                expected,
                operation,
            } => {
                p[0] = 2;
                p[16..40].copy_from_slice(&operation);
                expected
            }
            Self::Manifest {
                generation,
                evidence,
            } => {
                p[0] = 4;
                p[16..208].copy_from_slice(&evidence);
                generation
            }
            Self::RawVersion {
                generation,
                record,
                clock,
            } => {
                p[0] = 3;
                p[16..192].copy_from_slice(&record);
                p[192..208].copy_from_slice(&clock);
                generation
            }
        };
        p[8..16].copy_from_slice(&g.to_le_bytes());
        p
    }
    fn decode(p: &Payload) -> io::Result<Self> {
        let g = u64::from_le_bytes(p[8..16].try_into().unwrap());
        let id = p[16..40].try_into().unwrap();
        let e = match p[0] {
            6 => Self::Accounting(control::Accounting::decode(p, g, id)),
            5 => Self::Eviction(Decision::decode(p)?),
            1 => Self::Register {
                generation: g,
                instance: id,
            },
            2 => Self::Restore {
                expected: g,
                operation: id,
            },
            4 => Self::Manifest {
                generation: g,
                evidence: p[16..208].try_into().unwrap(),
            },
            3 => Self::RawVersion {
                generation: g,
                record: p[16..192].try_into().unwrap(),
                clock: p[192..208].try_into().unwrap(),
            },
            _ => return Err(invalid()),
        };
        if e.encode() != *p {
            return Err(invalid());
        }
        Ok(e)
    }
}
fn immutable(record: &[u8; WIDTH]) -> Head {
    let mut h = Sha256::new();
    // Source revision, registration order, boot, monotonic time, settings,
    // validity and measurement body cannot change under a time correction.
    for bytes in [
        &record[32..40],
        &record[64..88],
        &record[96..104],
        &record[109..],
    ] {
        h.update(bytes)
    }
    h.finalize().into()
}
impl Index {
    fn check(&self, event: Event, digest: Head) -> io::Result<(Key, Option<u64>)> {
        let key = match event {
            Event::Accounting(part) => part.check(self)?,
            Event::Eviction(d) => self.review_key(&d)?,

            Event::Register {
                generation,
                instance,
            } if generation == self.generation => Key::Registration(instance),
            Event::Restore {
                expected,
                operation,
            } if operation != [0; 24]
                && expected < u64::MAX
                && (expected == self.generation
                    || self.decisions.contains_key(&Key::Restore(operation))) =>
            {
                Key::Restore(operation)
            }
            Event::Manifest {
                generation,
                evidence: b,
            } if generation == self.generation => {
                let instance = b[..24].try_into().unwrap();
                let kind = b[44];
                let id = u64::from_le_bytes(b[48..56].try_into().unwrap());
                let revision = u64::from_le_bytes(b[56..64].try_into().unwrap());
                let size = u32::from_le_bytes(b[64..68].try_into().unwrap());
                if !self.decisions.contains_key(&Key::Registration(instance))
                    || b[24..32] == [0; 8]
                    || b[32..40] != 1u64.to_le_bytes()
                    || b[40..44] != [0; 4]
                    || !matches!(kind, 7 | 8 | 10)
                    || b[45..48] != [1, 0, 1]
                    || id == 0
                    || (kind == 7 && !matches!(id, 1 | 8))
                    || (kind == 7 && id == 8 && b[24..32] != 2u64.to_le_bytes())
                    || (kind == 8 && id != 1)
                    || revision == 0
                    || (kind == 7 && revision != 1)
                    || (kind != 7
                        && !self
                            .decisions
                            .contains_key(&Key::Manifest(instance, 7, 1, 1)))
                    || !(1..=65536).contains(&size)
                    || b[100..] != [0; 92]
                {
                    return Err(invalid());
                }
                Key::Manifest(instance, kind, id, revision)
            }
            Event::RawVersion {
                generation,
                record,
                clock,
            } if generation == self.generation => {
                let r = Raw::decode(&record)
                    .filter(Raw::valid_row)
                    .ok_or_else(invalid)?;
                let p = r.position;
                if (p.version > 1
                    && self.original.get(&(p.instance, p.stream, p.seq))
                        != Some(&immutable(&record)))
                    || p.seq == 0
                    || p.stream == 0
                    || !self.decisions.contains_key(&Key::Registration(p.instance))
                    || p.operation == Operation::Verify
                    || (p.version == 1 && clock != [0; 16])
                    || (p.version > 1
                        && (r.slot[60] != 4
                            || clock[..8] == [0; 8]
                            || clock[8..] == [0; 8]
                            || !self.decisions.contains_key(&Key::Raw(
                                p.instance,
                                p.stream,
                                p.seq,
                                p.version - 1,
                            ))))
                {
                    return Err(invalid());
                }
                Key::Raw(p.instance, p.stream, p.seq, p.version)
            }
            _ => return Err(invalid()),
        };
        match self.decisions.get(&key) {
            Some((d, n)) if d == &digest => Ok((key, Some(*n))),
            Some(_) if matches!(key, Key::Review(..)) => Ok((key, None)),
            Some(_) => Err(invalid()),
            None => Ok((key, None)),
        }
    }
    fn apply(&mut self, key: Key, digest: Head, n: u64, event: Event) {
        match key {
            Key::Restore(_) => {
                self.generation += 1;
                self.reviews = eviction::History::default();
                self.latest.clear();
                self.original.clear();
                self.decisions.retain(|k, _| matches!(k, Key::Restore(_)))
            }
            Key::Raw(ins, st, q, _) => {
                if let Event::RawVersion { record, .. } = event {
                    self.original
                        .entry((ins, st, q))
                        .or_insert_with(|| immutable(&record));
                }
                let last = self.latest.entry((ins, st)).or_default();
                *last = (*last).max(q)
            }
            _ => (),
        }
        if let Event::Accounting(part) = event {
            part.apply(self);
        }
        if let Event::Eviction(d) = event {
            self.reviews.apply(d);
        }
        self.decisions.insert(key, (digest, n));
    }
}
impl Journal {
    pub fn create(path: &Path, target: Id, id: Id, g: u64) -> io::Result<Self> {
        let mut f = OpenOptions::new()
            .create_new(true)
            .read(true)
            .append(true)
            .open(path)?;
        f.try_lock()?;
        let p = header(target, id, g);
        let h = hash([0; 32], &p);
        store(&mut f, &p, h)?;
        Ok(Self {
            file: f,
            index: Index {
                target,
                generation: g,
                ..Index::default()
            },
            count: 0,
            head: h,
            fault: false,
        })
    }
    pub fn open(path: &Path, target: Id, id: Id, expected: Head) -> io::Result<Self> {
        let j = Self::load(path, target, id, expected)?;
        if j.head != expected {
            return Err(invalid());
        }
        Ok(j)
    }
    /// Recovery inspection only. Never authorize a new head from a database
    /// snapshot. The controller must reconcile the suffix with its own intent.
    pub fn inspect(path: &Path, target: Id, id: Id, pin: Head) -> io::Result<(Head, u64, u64)> {
        let j = Self::load(path, target, id, pin)?;
        Ok((j.head, j.count, j.generation()))
    }
    fn load(path: &Path, target: Id, id: Id, pin: Head) -> io::Result<Self> {
        Self::load_pinned(path, target, id, pin, None)
    }
    fn load_pinned(
        path: &Path,
        target: Id,
        id: Id,
        pin: Head,
        anchor: Option<Head>,
    ) -> io::Result<Self> {
        let mut f = OpenOptions::new().read(true).append(true).open(path)?;
        f.try_lock()?;
        let len = f.metadata()?.len();
        if len < BLOCK || len % BLOCK != 0 {
            return Err(invalid());
        }
        let (h, mut head) = get(&mut f, [0; 32])?;
        let g = u64::from_le_bytes(h[8..16].try_into().unwrap());
        if h != header(target, id, g) {
            return Err(invalid());
        }
        let mut found = head == pin;
        let mut anchored = anchor.is_none() || anchor == Some(head);
        let mut index = Index {
            target,
            generation: g,
            ..Index::default()
        };
        for n in 1..len / BLOCK {
            let (p, next) = get(&mut f, head)?;
            let d = hash([0; 32], &p);
            let event = Event::decode(&p)?;
            let (key, existing) = index.check(event, d)?;
            if existing.is_some() {
                return Err(invalid());
            }
            index.apply(key, d, n, event);
            head = next;
            found |= head == pin;
            anchored |= anchor == Some(head);
        }
        if !found || !anchored {
            return Err(invalid());
        }
        f.sync_all()?;
        Ok(Self {
            file: f,
            index,
            count: len / BLOCK - 1,
            head,
            fault: false,
        })
    }
    pub fn head(&self) -> Head {
        self.head
    }
    pub fn generation(&self) -> u64 {
        self.index.generation
    }
    pub fn latest(&self, instance: Id, stream: u32) -> Option<u64> {
        self.index.latest.get(&(instance, stream)).copied()
    }
    pub fn append(&mut self, event: Event) -> io::Result<u64> {
        if self.fault || self.file.metadata()?.len() != (self.count + 1) * BLOCK {
            return Err(invalid());
        }
        let p = event.encode();
        let digest = hash([0; 32], &p);
        let (key, existing) = self.index.check(event, digest)?;
        if let Some(n) = existing {
            return Ok(n);
        }
        let h = hash(self.head, &p);
        self.fault = true;
        store(&mut self.file, &p, h)?;
        self.count += 1;
        self.head = h;
        self.index.apply(key, digest, self.count, event);
        self.fault = false;
        Ok(self.count)
    }
}

#[path = "control.rs"]
mod control;
pub use control::Controlled;

#[path = "reconciliation.rs"]
mod reconciliation;
pub use reconciliation::{Difference, Review, VersionKey};

#[path = "registry.rs"]
pub mod registry;

#[path = "eviction.rs"]
mod eviction;
pub use eviction::{Decision, Eviction};
