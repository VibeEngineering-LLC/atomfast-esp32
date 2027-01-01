//! AFQ1 §§156–162,225,245–265. Verify content before any publication.
//! The caller supplies the authorized catalogue for this area and snapshot,
//! including independently resolved dependencies. This grants no receipt.
use atomfast_core::{
    exchange::Operation,
    fragment::{Fragment, DATA},
    loss::{Interval, CAPACITY, CONFIRMED},
};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy)]
pub struct Source {
    pub index: u8,
    pub instance: [u8; 24],
    pub stream: u32,
    pub event: bool,
    pub dependencies: u64,
}
pub struct Snapshot {
    pub(crate) key: atomfast_core::fragment::Key,
    bytes: [u8; 2944],
    rows: Vec<Interval>,
    contexts: Option<Vec<[u8; 72]>>,
    pub(crate) sources: Vec<Source>,
}
fn n(b: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(b[i..i + 8].try_into().unwrap())
}
fn small(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(b[i..i + 4].try_into().unwrap())
}
fn prefix(count: usize) -> u64 {
    u64::MAX >> (64 - count)
}

impl Snapshot {
    pub fn revision(&self) -> u64 {
        n(&self.bytes, 32)
    }
    pub fn area(&self) -> [u8; 24] {
        self.bytes[8..32].try_into().unwrap()
    }
    pub fn bytes(&self) -> &[u8; 2944] {
        &self.bytes
    }
    pub fn intervals(&self) -> &[Interval] {
        &self.rows
    }

    /// None for legacy detail records lacking their historical identities.
    pub fn contexts(&self) -> Option<&[[u8; 72]]> {
        self.contexts.as_deref()
    }

    /// Structural verification only. A historical binding does not grant access.
    pub fn verify_with_contexts(
        parts: &[Fragment],
        details: &[Fragment],
        contexts: &[Fragment],
        sources: &[Source],
    ) -> Option<Self> {
        if contexts.len() > 16 {
            return None;
        }
        let mut s = Self::verify(parts, details, sources)?;
        let mut slots = BTreeMap::new();
        let mut identities = BTreeSet::new();
        for f in contexts {
            let k = f.key();
            let raw: [u8; 72] = f.payload().try_into().ok()?;
            let slot = u8::try_from(n(&raw, 64)).ok()?;
            if slot >= 16
                || k != (atomfast_core::fragment::Key {
                    kind: 17,
                    id: u64::from(slot) + 1,
                    ..s.key
                })
                || f.operation() != Operation::Insert
                || Sha256::digest(raw)[..] != f.digest()
                || !identities.insert(raw[..64].to_vec())
                || slots.insert(slot, raw).is_some()
            {
                return None;
            }
            if raw[..24] == [0; 24] {
                if raw[..64] != [0; 64] {
                    return None;
                }
            } else if n(&raw, 48) == 0 || n(&raw, 56) == 0 || n(&raw, 24) != n(&raw, 56) {
                return None;
            }
        }
        let mut used = BTreeSet::new();
        for v in &s.rows {
            let raw = slots.get(&v.context())?;
            if v.attempt != 0 && raw[..24] == [0; 24] {
                return None;
            }
            used.insert(v.context());
        }
        if used.len() != slots.len() {
            return None;
        }
        s.contexts = Some(slots.into_values().collect());
        Some(s)
    }
    /// Summary and interval verification alone cannot seal a nonempty journal record.
    pub fn verify(parts: &[Fragment], details: &[Fragment], sources: &[Source]) -> Option<Self> {
        if parts.len() != 15 || details.len() > CAPACITY || !(1..=64).contains(&sources.len()) {
            return None;
        }
        let first = &parts[0];
        let key = first.key();
        if key.kind != 15 {
            return None;
        }
        let mut b = [0; 2944];
        let mut seen = 0u16;
        for f in parts {
            if f.key() != key
                || f.digest() != first.digest()
                || f.operation() != Operation::Insert
                || seen & (1 << f.index()) != 0
            {
                return None;
            }
            seen |= 1 << f.index();
            let start = f.index() * DATA;
            b[start..start + f.payload().len()].copy_from_slice(f.payload());
        }
        if Sha256::digest(b)[..] != first.digest()
            || &b[..8] != b"AFQ1\x01\0\0\0"
            || b[8..32] != key.instance
            || n(&b, 32) != key.revision
            || n(&b, 40) >= key.revision
            || n(&b, 192) != details.len() as u64
            || small(&b, 132) as usize != sources.len()
        {
            return None;
        }
        let flags = small(&b, 128);
        let partial = flags & 128 != 0;
        if flags > 255 {
            return None;
        }
        let mask = if partial {
            if flags & 103 != 0 || b[88..128] != [0; 40] || b[136..160] != [0; 24] {
                return None;
            }
            n(&b, 80)
        } else {
            if flags & 1 == 0 {
                if b[80..96] != [0; 16] || b[136..160] != [0; 24] {
                    return None;
                }
            } else if n(&b, 80) == 0 || n(&b, 80) > n(&b, 88) || b[136..160] == [0; 24] {
                return None;
            }
            for (bit, at) in [(2, 96), (4, 112)] {
                if flags & bit == 0 {
                    if b[at..at + 16] != [0; 16] {
                        return None;
                    }
                } else if n(&b, at) == 0 {
                    return None;
                }
            }
            if flags & 6 == 6 && (n(&b, 96) != n(&b, 112) || n(&b, 104) > n(&b, 120)) {
                return None;
            }
            prefix(sources.len())
        };
        if mask.count_ones() as usize != sources.len()
            || n(&b, 240) & !mask != 0
            || n(&b, 248) & !n(&b, 240) != 0
        {
            return None;
        }
        let mut catalog = Sha256::new();
        let mut by_index = [None; 64];
        let mut remaining = mask;
        for &s in sources {
            if u32::from(s.index) != remaining.trailing_zeros() + 1
                || s.stream == 0
                || s.instance == [0; 24]
                || (!s.event && s.dependencies != 0)
                || s.dependencies & !mask != 0
                || (partial && s.dependencies == u64::MAX)
            {
                return None;
            }
            remaining &= remaining - 1;
            by_index[usize::from(s.index) - 1] = Some(s);
            catalog.update(u64::from(s.index).to_le_bytes());
            catalog.update(s.instance);
            catalog.update(s.stream.to_le_bytes());
        }
        if catalog.finalize()[..] != b[160..192] {
            return None;
        }
        let mut ordered = vec![None; details.len()];
        for f in details {
            let k = f.key();
            if k.kind != 16
                || k.instance != key.instance
                || k.revision != key.revision
                || k.source != key.source
                || k.dictionary != key.dictionary
                || f.operation() != Operation::Insert
                || Sha256::digest(f.payload())[..] != f.digest()
                || ordered.get_mut(k.id as usize - 1)?.replace(f).is_some()
            {
                return None;
            }
        }
        let mut rows = Vec::with_capacity(ordered.len());
        let mut digest = Sha256::new();
        let mut exact = [0u64; 64];
        let mut unconfirmed = [0u64; 64];
        let mut ranges = BTreeSet::new();
        for part in ordered {
            let data = part?.payload();
            digest.update(data);
            let v = Interval::decode(data.try_into().ok()?)?;
            let i = v.stream as usize - 1;
            if by_index[i]?.event != v.event() {
                return None;
            }
            let count = u64::from(v.additional) + 1;
            exact[i] = exact[i].checked_add(count)?;
            if v.event() && v.flags & CONFIRMED == 0 {
                unconfirmed[i] = unconfirmed[i].checked_add(count)?;
            }
            if !ranges.insert((i, v.version, v.first, v.last()?)) {
                return None;
            }
            rows.push(v);
        }
        let mut ids = vec![0; rows.len()];
        if !atomfast_core::loss::unique_ids(
            rows.iter().copied(),
            &mut ids,
            atomfast_core::loss::LAST_ID,
        ) {
            return None;
        }
        if digest.finalize()[..] != b[200..232] {
            return None;
        }
        let mut prior = None;
        for (i, version, lo, hi) in ranges {
            if let Some((j, rev, last)) = prior {
                if i == j && version == rev && lo <= last {
                    return None;
                }
            }
            prior = Some((i, version, hi));
        }
        let mut totals = [0u64; 5];
        for i in 0..64 {
            let start = 384 + 24 * i;
            let total = n(&b, start);
            let lost = total.checked_sub(exact[i])?;
            let boot = u16::from_le_bytes(b[256 + 2 * i..258 + 2 * i].try_into().unwrap());
            let unpaid = n(&b, 1920 + 8 * i);
            let deps = n(&b, 2432 + 8 * i);
            let bit = 1u64 << i;
            if (lost > 0) != (n(&b, 240) & bit != 0)
                || (boot != 0) != (n(&b, 248) & bit != 0)
                || (boot == 0 && b[start + 8..start + 24] != [0; 16])
                || n(&b, start + 8) > n(&b, start + 16)
            {
                return None;
            }
            if let Some(s) = by_index[i] {
                if deps != s.dependencies
                    || (!s.event && unpaid != 0)
                    || unpaid < unconfirmed[i]
                    || unpaid - unconfirmed[i] > lost
                {
                    return None;
                }
                let j = usize::from(!s.event);
                totals[j] = totals[j].checked_add(total)?;
                totals[j + 2] = totals[j + 2].checked_add(lost)?;
                totals[4] = totals[4].checked_add(unpaid)?;
            } else if total != 0 || unpaid != 0 || deps != 0 {
                return None;
            }
        }
        if totals != [n(&b, 48), n(&b, 56), n(&b, 64), n(&b, 72), n(&b, 232)]
            || (totals[2] > 0) != (flags & 8 != 0)
            || (totals[3] > 0) != (flags & 16 != 0)
        {
            return None;
        }
        Some(Self {
            key,
            bytes: b,
            contexts: rows.is_empty().then(Vec::new),
            rows,
            sources: sources.to_vec(),
        })
    }
}

/// AFQ1 §§249,259. Input must already have independent witnesses.
/// A projection over one area, never an acknowledgement.
pub struct Replay<'a>(BTreeMap<u8, (Source, &'a Snapshot)>);

pub struct StreamState<'a> {
    pub source: Source,
    pub revision: u64,
    pub total: u64,
    pub unconfirmed: u64,
    pub without_detail: u64,
    pub intervals: Vec<&'a Interval>,
}
#[derive(Default)]
pub struct View<'a> {
    pub rows: Vec<StreamState<'a>>,
    pub events: u128,
    pub measurements: u128,
    pub unconfirmed: u128,
    /// All rows of one full snapshot are visible.
    pub full_flags: Option<u8>,
}
impl View<'_> {
    pub fn mixed(&self) -> bool {
        self.rows.windows(2).any(|p| p[0].revision != p[1].revision)
    }
}
impl<'a> Replay<'a> {
    pub fn restore(
        area: [u8; 24],
        history: impl IntoIterator<Item = &'a Snapshot>,
    ) -> Option<Self> {
        let mut seen = BTreeMap::new();
        let mut identities = BTreeMap::new();
        let mut latest = BTreeMap::new();
        for s in history {
            if s.area() != area {
                return None;
            }
            let hash = (s.key, Sha256::digest(s.bytes()), s.contexts());
            if let Some(old) = seen.insert(s.revision(), hash) {
                if old != hash {
                    return None;
                }
            }
            for &src in &s.sources {
                let id = (src.instance, src.stream);
                if let Some(binding) = identities.insert(id, (src.index, src.event)) {
                    if binding != (src.index, src.event) {
                        return None;
                    }
                }
                let prior = latest.entry(src.index).or_insert((src, s));
                if (prior.0.instance, prior.0.stream) != id {
                    return None;
                }
                if prior.1.revision() < s.revision() {
                    *prior = (src, s);
                }
            }
        }
        Some(Self(latest))
    }
    pub fn visible(&self, allowed: u64) -> View<'a> {
        let mut deps = [0; 64];
        let mut known = 0;
        for (&index, (src, _)) in &self.0 {
            known |= 1u64 << (index - 1);
            deps[usize::from(index - 1)] = src.dependencies;
        }
        let selected =
            atomfast_core::loss::select(known, known, allowed & known, false, &deps).unwrap_or(0);
        let mut view = View::default();
        for (&index, &(source, s)) in &self.0 {
            let i = usize::from(index - 1);
            if selected & (1u64 << i) == 0 {
                continue;
            }
            let total = n(s.bytes(), 384 + 24 * i);
            let unconfirmed = n(s.bytes(), 1920 + 8 * i);
            if source.event {
                view.events += u128::from(total);
            } else {
                view.measurements += u128::from(total);
            }
            view.unconfirmed += u128::from(unconfirmed);
            let intervals: Vec<_> = s
                .intervals()
                .iter()
                .filter(|v| v.stream == u32::from(index))
                .collect();
            let exact = intervals
                .iter()
                .map(|v| u64::from(v.additional) + 1)
                .sum::<u64>();
            view.rows.push(StreamState {
                source,
                revision: s.revision(),
                total,
                unconfirmed,
                intervals,
                without_detail: total - exact,
            });
        }
        if selected == known && !view.mixed() {
            if let Some((_, s)) = self.0.values().next() {
                let flags = s.bytes()[128];
                if flags & 128 == 0 && s.sources.len() == self.0.len() {
                    view.full_flags = Some(flags);
                }
            }
        }
        view
    }
}
