//! AFQ1 §§150,172,192. The original interval and dictionary entry stay
//! immutable within a snapshot. Later observations append to the same chain.
use super::{invalid, Id, Index, Key, Payload, Review};
use atomfast_core::loss::{Interval, Role};
use std::{collections::HashMap, io};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Eviction {
    pub instance: Id,
    pub snapshot: u64,
    pub context: [u8; 72],
    pub encoded: [u8; 64],
}

#[derive(Clone, Copy, Debug)]
pub struct Decision {
    pub(super) source: Eviction,
    pub(super) result: Review,
}

impl Decision {
    pub(super) fn encode(self, p: &mut Payload) -> u64 {
        let e = self.source;
        p[0] = 5;
        p[1] = match self.result {
            Review::Confirmed => 1,
            Review::Conflict => 2,
            Review::JournalOnly => 3,
            Review::CatalogOnly => 4,
            Review::Unproven => 5,
        };
        p[16..40].copy_from_slice(&e.instance);
        p[40..48].copy_from_slice(&e.snapshot.to_le_bytes());
        p[48..120].copy_from_slice(&e.context);
        p[120..184].copy_from_slice(&e.encoded);
        u64::from_le_bytes(e.context[48..56].try_into().unwrap())
    }
    pub(super) fn decode(p: &Payload) -> io::Result<Self> {
        let result = match p[1] {
            1 => Review::Confirmed,
            2 => Review::Conflict,
            3 => Review::JournalOnly,
            4 => Review::CatalogOnly,
            5 => Review::Unproven,
            _ => return Err(invalid()),
        };
        Ok(Self {
            source: Eviction {
                instance: p[16..40].try_into().unwrap(),
                snapshot: u64::from_le_bytes(p[40..48].try_into().unwrap()),
                context: p[48..120].try_into().unwrap(),
                encoded: p[120..184].try_into().unwrap(),
            },
            result,
        })
    }
}

#[derive(Default)]
pub(super) struct History {
    contexts: HashMap<(Id, u64, u8), [u8; 72]>,
    versions: HashMap<(Id, u64, u64, u32), u64>,
    entries: HashMap<(Id, u64, u64), Decision>,
}
impl History {
    pub(super) fn apply(&mut self, d: Decision) {
        let e = d.source;
        let v = Interval::decode(&e.encoded).expect("checked before apply");
        self.contexts
            .insert((e.instance, e.snapshot, v.context()), e.context);
        self.versions
            .insert((e.instance, e.snapshot, v.first, v.version), v.id());
        self.entries.insert((e.instance, e.snapshot, v.id()), d);
    }
}

impl Index {
    pub(super) fn saved(&self, e: &Eviction) -> io::Result<Option<Review>> {
        let v = Interval::decode(&e.encoded).ok_or_else(invalid)?;
        let c = &e.context;
        if e.snapshot == 0
            || e.instance == [0; 24]
            || !self.decisions.contains_key(&Key::Registration(e.instance))
            || v.event()
            || v.role != Role::Independent
            || v.stream != 1
            || v.additional != 0
            || c[..24] != self.target
            || c[48..56] != self.generation.to_le_bytes()
            || c[24..32] != c[56..64]
            || c[56..64] == [0; 8]
            || c[64..] != u64::from(v.context()).to_le_bytes()
            || self
                .reviews
                .contexts
                .get(&(e.instance, e.snapshot, v.context()))
                .is_some_and(|old| old != c)
            || self
                .reviews
                .versions
                .get(&(e.instance, e.snapshot, v.first, v.version))
                .is_some_and(|&id| id != v.id())
        {
            return Err(invalid());
        }
        match self.reviews.entries.get(&(e.instance, e.snapshot, v.id())) {
            Some(d) if d.source != *e => Err(invalid()),
            old => Ok(old.map(|d| d.result)),
        }
    }
    pub(super) fn review_key(&self, d: &Decision) -> io::Result<Key> {
        let e = &d.source;
        self.saved(e)?;
        let v = Interval::decode(&e.encoded).ok_or_else(invalid)?;
        let present = self
            .decisions
            .contains_key(&Key::Raw(e.instance, v.stream, v.first, v.version));
        match d.result {
            Review::Confirmed | Review::JournalOnly if !present => return Err(invalid()),
            Review::CatalogOnly | Review::Unproven if present => return Err(invalid()),
            _ => (),
        }
        Ok(Key::Review(e.instance, e.snapshot, v.id()))
    }
}
