//! Sealed AFQ1 snapshots in the existing independent journal. Block zero
//! commits a complete canonical body. A prefix alone is never evidence.
use super::super::{get, Index, Key, Payload, BLOCK};
use super::{invalid, Controlled, Event, Id};
use crate::afq::{Replay, Snapshot, Source};
use atomfast_core::{
    exchange::Operation,
    fragment::{Key as WireKey, Object},
    loss::CAPACITY,
};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::{self, Seek, SeekFrom},
};

const SIZE: usize = 168;
const MAX: usize = 16 + 2944 + 64 * 30 + CAPACITY * 64 + 16 * 72;

#[derive(Clone, Copy, Debug)]
pub struct Accounting {
    generation: u64,
    area: Id,
    revision: u64,
    part: u32,
    length: u32,
    data: [u8; SIZE],
}
impl Accounting {
    pub(in crate::witness) fn encode(self, p: &mut Payload) -> u64 {
        p[0] = 6;
        p[16..40].copy_from_slice(&self.area);
        p[40..48].copy_from_slice(&self.revision.to_le_bytes());
        p[48..52].copy_from_slice(&self.part.to_le_bytes());
        p[52..56].copy_from_slice(&self.length.to_le_bytes());
        p[56..].copy_from_slice(&self.data);
        self.generation
    }
    pub(in crate::witness) fn decode(p: &Payload, generation: u64, area: Id) -> Self {
        Self {
            generation,
            area,
            revision: u64::from_le_bytes(p[40..48].try_into().unwrap()),
            part: u32::from_le_bytes(p[48..52].try_into().unwrap()),
            length: u32::from_le_bytes(p[52..56].try_into().unwrap()),
            data: p[56..].try_into().unwrap(),
        }
    }
    pub(in crate::witness) fn check(&self, index: &Index) -> io::Result<Key> {
        let size = self.length as usize;
        let count = size.div_ceil(SIZE) as u32;
        let key = |n| Key::Accounting(self.area, self.revision, n);
        if self.generation != index.generation
            || self.area == [0; 24]
            || self.revision == 0
            || !(2990..=MAX).contains(&size)
            || self.part > count
        {
            return Err(invalid());
        }
        if self.part == 0 {
            if !index.decisions.contains_key(&key(count))
                || self.data[32..] != [0; SIZE - 32]
                || index
                    .seals
                    .get(&(self.area, self.revision))
                    .is_some_and(|h| *h != self.data[..32])
            {
                return Err(invalid());
            }
        } else if (self.part > 1 && !index.decisions.contains_key(&key(self.part - 1)))
            || (self.part == count && self.data[(size - 1) % SIZE + 1..].iter().any(|&v| v != 0))
        {
            return Err(invalid());
        }
        Ok(key(self.part))
    }
    pub(in crate::witness) fn apply(&self, index: &mut Index) {
        if self.part == 0 {
            index.seals.insert(
                (self.area, self.revision),
                self.data[..32].try_into().unwrap(),
            );
        }
    }
}
fn body(s: &Snapshot) -> io::Result<Vec<u8>> {
    let mut b = Vec::new();
    b.extend(s.key.dictionary.to_le_bytes());
    b.extend(s.key.source.to_le_bytes());
    b.extend(s.bytes());
    for src in &s.sources {
        b.push(src.index);
        b.extend(src.instance);
        b.extend(src.stream.to_le_bytes());
        b.push(u8::from(src.event));
    }
    for v in s.intervals() {
        b.extend(v.encode().ok_or_else(invalid)?);
    }
    for ctx in s.contexts().ok_or_else(invalid)? {
        b.extend(ctx);
    }
    Ok(b)
}

fn recover(area: Id, revision: u64, b: &[u8]) -> Option<Snapshot> {
    let num = |at: usize| u64::from_le_bytes(b[at..at + 8].try_into().unwrap());
    let key = WireKey {
        instance: area,
        revision,
        kind: 15,
        id: 1,
        dictionary: num(0),
        source: num(8),
    };
    let obj = Object::new(key, &b[16..2960])?;
    let parts = (0..obj.count())
        .map(|i| obj.part(i as u32, Operation::Insert))
        .collect::<Option<Vec<_>>>()?;
    let count = u32::from_le_bytes(b[148..152].try_into().ok()?) as usize;
    if !(1..=64).contains(&count) {
        return None;
    }
    let end = 2960 + count * 30;
    let mut sources = Vec::new();
    for row in b.get(2960..end)?.chunks_exact(30) {
        let index = row[0];
        if !(1..=64).contains(&index) || row[29] > 1 {
            return None;
        }
        sources.push(Source {
            index,
            instance: row[1..25].try_into().ok()?,
            stream: u32::from_le_bytes(row[25..29].try_into().ok()?),
            event: row[29] == 1,
            dependencies: num(2448 + 8 * usize::from(index - 1)),
        });
    }
    let mut details = Vec::new();
    let count = usize::try_from(num(16 + 192)).ok()?;
    if count > CAPACITY {
        return None;
    }
    let split = end + count * 64;
    for (i, row) in b.get(end..split)?.chunks_exact(64).enumerate() {
        details.push(
            Object::new(
                WireKey {
                    kind: 16,
                    id: i as u64 + 1,
                    ..key
                },
                row,
            )?
            .part(0, Operation::Insert)?,
        );
    }
    if split == b.len() {
        return Snapshot::verify(&parts, &details, &sources);
    }
    let mut contexts = Vec::new();
    for row in b[split..].chunks(72) {
        let id = u64::from_le_bytes(row.get(64..72)?.try_into().ok()?).checked_add(1)?;
        contexts.push(
            Object::new(
                WireKey {
                    kind: 17,
                    id,
                    ..key
                },
                row,
            )?
            .part(0, Operation::Insert)?,
        );
    }
    let s = Snapshot::verify_with_contexts(&parts, &details, &contexts, &sources)?;
    (body(&s).ok()? == b).then_some(s)
}
impl Controlled {
    /// Caller has verified the receiver catalogue and target generation.
    pub fn record_snapshot(&mut self, s: &Snapshot) -> io::Result<u64> {
        let b = body(s)?;
        let digest = Sha256::digest(&b);
        if self
            .journal
            .index
            .seals
            .get(&(s.area(), s.revision()))
            .is_some_and(|h| h[..] != digest[..])
        {
            return Err(invalid());
        }
        let history = self.snapshots(s.area())?;
        Replay::restore(s.area(), history.iter().chain([s])).ok_or_else(invalid)?;
        let mut block = Accounting {
            generation: self.generation(),
            area: s.area(),
            revision: s.revision(),
            length: b.len() as u32,
            part: 0,
            data: [0; SIZE],
        };
        for chunk in b.chunks(SIZE) {
            block.part += 1;
            block.data.fill(0);
            block.data[..chunk.len()].copy_from_slice(chunk);
            self.append(Event::Accounting(block))?;
        }
        block.part = 0;
        block.data.fill(0);
        block.data[..32].copy_from_slice(&digest);
        self.append(Event::Accounting(block))
    }
    /// Always scan through the pinned head, including earlier generations.
    pub fn snapshots(&self, area: Id) -> io::Result<Vec<Snapshot>> {
        let j = &self.journal;
        if self.fault || j.fault || j.file.metadata()?.len() != BLOCK * (j.count + 1) {
            return Err(invalid());
        }
        let mut f = &j.file;
        f.seek(SeekFrom::Start(0))?;
        let (_, mut head) = get(&mut f, [0; 32])?;
        let mut pending = BTreeMap::new();
        let mut history = BTreeMap::new();
        for _ in 0..j.count {
            let (p, next) = get(&mut f, head)?;
            head = next;
            let Event::Accounting(a) = Event::decode(&p)? else {
                continue;
            };
            if a.area != area {
                continue;
            }
            let k = (a.generation, a.revision);
            let size = a.length as usize;
            if a.part != 0 {
                let (length, b) = pending.entry(k).or_insert((size, Vec::<u8>::new()));
                if *length != size || b.len() != (a.part as usize - 1) * SIZE {
                    return Err(invalid());
                }
                b.extend(&a.data[..SIZE.min(size - b.len())]);
            } else {
                let (length, b) = pending.remove(&k).ok_or_else(invalid)?;
                if length != size || b.len() != size || Sha256::digest(&b)[..] != a.data[..32] {
                    return Err(invalid());
                }
                history.insert(
                    a.revision,
                    recover(area, a.revision, &b).ok_or_else(invalid)?,
                );
            }
        }
        if head != j.head() {
            return Err(invalid());
        }
        let result: Vec<_> = history.into_values().collect();
        Replay::restore(area, &result).ok_or_else(invalid)?;
        Ok(result)
    }
}
