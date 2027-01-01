//! AFQ1 loss intervals (af08-exchange §§172–190, 309, 317–325).
//! A catalogue owner must verify stream class, context, attempt, and the
//! evidence behind a shared cause. Equal flags alone never establish it.
pub const CAPACITY: usize = 259 * 63;
pub const LAST_ID: u64 = (1u64 << 56) - 1;
const MAX_EXTRA: u32 = (1 << 24) - 1;
pub const EVENT: u8 = 1;
pub const CONFIRMED: u8 = 2;
pub const OUTCOME_UNKNOWN: u8 = 4;
pub const RESTORE_UNCERTAIN: u8 = 8;
pub const TIMED: u8 = 16;

/// 08 §56 and AFQ1 §§245–265. Eligible means authorized, described and
/// reproducible. Resolve unknown dependencies independently before selection.
/// Return all rows for a full transfer, otherwise only the closure of safe debts.
pub fn select(
    registered: u64,
    debt: u64,
    eligible: u64,
    full_due: bool,
    deps: &[u64; 64],
) -> Option<u64> {
    if registered == 0 || (debt | eligible) & !registered != 0 || (debt == 0 && !full_due) {
        return None;
    }
    let mut safe = eligible;
    loop {
        let before = safe;
        let mut pending = safe;
        while pending != 0 {
            let bit = pending.trailing_zeros();
            pending &= pending - 1;
            let d = deps[bit as usize];
            if d == u64::MAX || d & !safe != 0 {
                safe &= !(1u64 << bit);
            }
        }
        if safe == before {
            break;
        }
    }
    if safe == registered {
        return Some(registered);
    }
    let mut chosen = safe & debt;
    let mut pending = chosen;
    while pending != 0 {
        let d = deps[pending.trailing_zeros() as usize];
        pending &= pending - 1;
        pending |= d & !chosen;
        chosen |= d;
    }
    (chosen != 0).then_some(chosen)
}

/// AFQ1 §194. The area is stable across boots and both workers. The
/// single writer reserves the number before the request leaves the device.
pub fn attempt_id(area: [u8; 24], number: u64) -> Option<[u8; 24]> {
    if area == [0; 24] || number == 0 {
        return None;
    }
    let mut id = area;
    id[16..].copy_from_slice(&number.to_le_bytes());
    Some(id)
}

/// Never infer a compact reference by truncating a foreign wire ID.
pub fn attempt_number(area: [u8; 24], id: [u8; 24]) -> Option<u64> {
    let n = u64::from_le_bytes(id[16..].try_into().ok()?);
    (attempt_id(area, n)? == id).then_some(n)
}

#[test]
fn compact_attempt_requires_its_area_and_nonzero_number() {
    let area = [0xaa; 24];
    for number in [1, 2, 256, u64::MAX] {
        let id = attempt_id(area, number).unwrap();
        assert_eq!(id[..16], [0xaa; 16]);
        assert_eq!(id[16..], number.to_le_bytes());
        assert_eq!(attempt_number(area, id), Some(number));
        assert_eq!(attempt_number([0xbb; 24], id), None);
    }
    let mut zero = area;
    zero[16..].fill(0);
    assert_eq!(attempt_number(area, zero), None);
    assert_eq!(attempt_id([0; 24], 1), None);
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Role {
    Independent,
    Continuation { parent: u64 },
    MissingParent,
    Unknown,
}
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct Interval {
    pub stream: u32,
    pub boot: u64,
    pub start_us: u64,
    pub end_us: u64,
    pub first: u64,
    pub version: u32,
    pub basis: u64,
    pub attempt: u64,
    pub flags: u8,
    pub role: Role,
    pub additional: u32,
}
fn crc(bytes: &[u8]) -> u32 {
    let mut value = u32::MAX;
    for byte in bytes {
        value ^= u32::from(*byte);
        for _ in 0..8 {
            value = (value >> 1) ^ (0xedb88320 & 0u32.wrapping_sub(value & 1))
        }
    }
    !value
}
impl Interval {
    pub fn id(&self) -> u64 {
        self.basis & LAST_ID
    }
    pub fn context(&self) -> u8 {
        (self.basis >> 56) as u8
    }
    pub fn event(&self) -> bool {
        self.flags & EVENT != 0
    }
    pub fn last(&self) -> Option<u64> {
        self.first.checked_add(u64::from(self.additional))
    }
    fn fields(&self) -> Option<(u8, u32)> {
        if !(1..=64).contains(&self.stream)
            || self.first == 0
            || self.version == 0
            || self.id() == 0
            || self.context() > 15
            || self.flags & !31 != 0
            || self.additional > MAX_EXTRA
            || self.last().is_none()
        {
            return None;
        }
        if self.flags & TIMED == 0 {
            if (self.boot, self.start_us, self.end_us) != (0, 0, 0) {
                return None;
            }
        } else if self.boot == 0 || self.start_us > self.end_us {
            return None;
        }
        if self.role != Role::Independent && self.additional != 0 {
            return None;
        }
        match self.role {
            Role::Independent => Some((0, self.additional)),
            Role::Continuation { parent } => {
                let delta = self.first.checked_sub(parent)?;
                if parent == 0 || !(1..=u64::from(MAX_EXTRA)).contains(&delta) {
                    return None;
                }
                Some((1, delta as u32))
            }
            Role::MissingParent => Some((2, 0)),
            Role::Unknown => Some((3, 0)),
        }
    }
    pub fn encode(&self) -> Option<[u8; 64]> {
        let (role, k) = self.fields()?;
        let mut r = [0; 64];
        r[..4].copy_from_slice(&self.stream.to_le_bytes());
        for (at, v) in [
            (4, self.boot),
            (12, self.start_us),
            (20, self.end_us),
            (28, self.first),
            (40, self.basis),
            (48, self.attempt),
        ] {
            r[at..at + 8].copy_from_slice(&v.to_le_bytes())
        }
        r[36..40].copy_from_slice(&self.version.to_le_bytes());
        r[56] = self.flags | (role << 5);
        r[57..60].copy_from_slice(&k.to_le_bytes()[..3]);
        let check = crc(&r[..60]);
        r[60..].copy_from_slice(&check.to_le_bytes());
        Some(r)
    }
    pub fn decode(r: &[u8; 64]) -> Option<Self> {
        if r[56] & 128 != 0 || crc(&r[..60]).to_le_bytes() != r[60..] {
            return None;
        }
        let wide = |at: usize| u64::from_le_bytes(r[at..at + 8].try_into().unwrap());
        let first = wide(28);
        let k = u32::from_le_bytes([r[57], r[58], r[59], 0]);
        let (role, additional) = match r[56] >> 5 {
            0 => (Role::Independent, k),
            1 => (
                Role::Continuation {
                    parent: first.checked_sub(u64::from(k))?,
                },
                0,
            ),
            2 if k == 0 => (Role::MissingParent, 0),
            3 if k == 0 => (Role::Unknown, 0),
            _ => return None,
        };
        let row = Self {
            stream: u32::from_le_bytes(r[..4].try_into().unwrap()),
            boot: wide(4),
            start_us: wide(12),
            end_us: wide(20),
            first,
            version: u32::from_le_bytes(r[36..40].try_into().unwrap()),
            basis: wide(40),
            attempt: wide(48),
            flags: r[56] & 31,
            role,
            additional,
        };
        row.fields()?;
        Some(row)
    }
    pub fn extend(&self, point: &Self) -> Option<Self> {
        self.fields()?;
        point.fields()?;
        if self.role != Role::Independent
            || point.role != Role::Independent
            || point.additional != 0
            || self.additional == MAX_EXTRA
            || self.stream != point.stream
            || self.version != point.version
            || self.basis != point.basis
            || self.boot != point.boot
            || self.flags != point.flags
            || self.attempt != point.attempt
        {
            return None;
        }
        let mut merged = *self;
        if self.last()?.checked_add(1) == Some(point.first) && self.end_us <= point.start_us {
            merged.end_us = point.end_us;
        } else if point.first.checked_add(1) == Some(self.first) && point.end_us <= self.start_us {
            merged.first = point.first;
            merged.start_us = point.start_us;
        } else {
            return None;
        }
        merged.additional += 1;
        Some(merged)
    }
    /// A missing interior timestamp is bounded only under proven ordering.
    pub fn time(&self, seq: u64, ordered: bool) -> Option<Time> {
        self.fields()?;
        let last = self.last()?;
        if !(self.first..=last).contains(&seq) {
            return None;
        }
        Some(if self.flags & TIMED == 0 {
            Time::Unknown
        } else if seq == self.first {
            Time::Exact(self.start_us)
        } else if seq == last {
            Time::Exact(self.end_us)
        } else if ordered {
            Time::Bounded(self.start_us, self.end_us)
        } else {
            Time::Unknown
        })
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Time {
    Unknown,
    Exact(u64),
    Bounded(u64, u64),
}

/// An unnumbered loss, with an owner-verified common cause predicate.
/// Iterate all live rows exactly once. Positions are physical, age is not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Change {
    pub write: Option<(usize, Interval)>,
    pub last_id: u64,
    pub measurement_missing: u64,
    pub event_missing: u64,
}
pub struct Search {
    point: Interval,
    count: usize,
    seen: usize,
    last_id: u64,
    left: Option<(usize, Interval)>,
    right: Option<(usize, Interval)>,
    oldest: Option<(usize, Interval)>,
}
impl Search {
    /// Input basis has a context only. Allocate an ID only at publication.
    pub fn new(mut point: Interval, count: usize, last_id: u64) -> Option<Self> {
        if count > CAPACITY
            || last_id > LAST_ID
            || last_id < count as u64
            || point.id() != 0
            || point.additional != 0
        {
            return None;
        }
        point.basis |= 1;
        point.fields()?;
        Some(Self {
            point,
            count,
            seen: 0,
            last_id,
            left: None,
            right: None,
            oldest: None,
        })
    }
    /// Caller verifies the full immutable context before passing common=true.
    pub fn visit(&mut self, row: Interval, common: bool) -> Option<()> {
        row.fields()?;
        if self.seen >= self.count || row.id() > self.last_id {
            return None;
        }
        let pos = self.seen;
        if row.event() && self.oldest.is_none_or(|(_, old)| row.id() < old.id()) {
            self.oldest = Some((pos, row))
        }
        if common && row.context() == self.point.context() {
            let point = Interval {
                basis: row.basis,
                ..self.point
            };
            if let Some(extended) = row.extend(&point) {
                let choice = if row.first < point.first {
                    &mut self.left
                } else {
                    &mut self.right
                };
                if choice.is_none_or(|(_, prior)| row.id() < prior.id()) {
                    *choice = Some((pos, extended))
                }
            }
        }
        self.seen += 1;
        Some(())
    }
    pub fn finish(self) -> Option<Change> {
        if self.seen != self.count {
            return None;
        }
        let mut c = Change {
            write: self.left.or(self.right),
            last_id: self.last_id,
            measurement_missing: 0,
            event_missing: 0,
        };
        if c.write.is_some() {
            return Some(c);
        }
        let pos = if self.count < CAPACITY {
            self.count
        } else if self.point.event() {
            c.event_missing = 1;
            return Some(c);
        } else if let Some((pos, victim)) = self.oldest {
            c.event_missing = 1 + u64::from(victim.additional);
            pos
        } else {
            c.measurement_missing = 1;
            return Some(c);
        };
        if self.last_id == LAST_ID {
            return None;
        }
        c.last_id += 1;
        c.write = Some((
            pos,
            Interval {
                basis: (self.point.basis & !LAST_ID) | c.last_id,
                ..self.point
            },
        ));
        Some(c)
    }
}

/// Check the complete set using caller-owned scratch storage. The context
/// byte must never make a duplicate creation number appear unique.
pub fn unique_ids(
    rows: impl IntoIterator<Item = Interval>,
    scratch: &mut [u64],
    last: u64,
) -> bool {
    if last > LAST_ID || scratch.len() > CAPACITY {
        return false;
    }
    let mut count = 0;
    for row in rows {
        if row.fields().is_none() || row.id() > last || count >= scratch.len() {
            return false;
        }
        scratch[count] = row.id();
        count += 1;
    }
    if count != scratch.len() {
        return false;
    }
    scratch.sort_unstable();
    scratch.windows(2).all(|v| v[0] != v[1])
}
