//! M1 kind 4 and kind 6 (08 §20, af08-transfer, storage §Места для отрезков).
//! Stream from a closed Series attempt and its ordered segment journal.
//! The writer must keep all output private until the parent is returned,
//! the plan/catalog are verified and all rows can be published together.
use crate::{
    measurement::{Attempt, Reason, Segment},
    raw::Timestamp,
};

pub type Record = [u8; 256];
#[derive(Clone, Copy)]
pub struct Position {
    pub seq: u64,
    pub order: u64,
    pub revision: u32,
    pub time: Timestamp,
}
#[derive(Clone, Copy)]
pub struct Binding {
    pub instance: [u8; 24],
    pub stream: u32,
    pub boot: u64,
    pub config: u64,
    pub series: u64,
    pub plan: u64,
    pub plan_revision: u64,
    pub parent: Position,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Binding,
    Segment,
    Totals,
    Output,
}
fn put(out: &mut [u8], i: usize, v: u64) {
    out[i..i + 8].copy_from_slice(&v.to_le_bytes())
}
fn small(out: &mut [u8], i: usize, v: u32) {
    out[i..i + 4].copy_from_slice(&v.to_le_bytes())
}
impl Binding {
    fn header(&self, p: Position, end: u64, valid: bool) -> Result<Record, Error> {
        if self.instance == [0; 24]
            || self.stream == 0
            || p.revision == 0
            || [
                p.seq,
                p.order,
                self.boot,
                self.config,
                self.series,
                self.plan,
                self.plan_revision,
            ]
            .contains(&0)
        {
            return Err(Error::Binding);
        }
        let mut out = [0; 256];
        small(&mut out, 0, self.stream);
        small(&mut out, 4, p.revision);
        put(&mut out, 8, p.seq);
        put(&mut out, 16, p.order);
        put(&mut out, 24, self.boot);
        put(&mut out, 32, end);
        let (q, utc) = match p.time {
            Timestamp::Unknown => (0, 0),
            Timestamp::Rtc(t) => (1, t),
            Timestamp::Ntp(t) => (2, t),
            Timestamp::Browser(t) => (3, t),
            Timestamp::Derived(t) => (4, t),
        };
        put(&mut out, 40, utc as u64);
        put(&mut out, 48, self.config);
        out[56] = u8::from(q != 0);
        out[60] = q;
        out[61] = u8::from(valid);
        out[62] = 192;
        Ok(out)
    }
}
fn segment(out: &mut [u8], s: Segment) -> Result<(), Error> {
    if s.end_us < s.start_us
        || s.max_gap_us >> 63 != 0
        || s.missing >> 30 != 0
        || (s.packets == 0 && (s.first_us != 0 || s.last_us != 0))
        || (s.packets > 0
            && (s.first_us < s.start_us || s.last_us < s.first_us || s.last_us > s.end_us))
        || (s.packets <= 1 && (s.first_us != s.last_us || s.max_gap_us != 0 || s.short_gap))
        || (s.packets > 1
            && (s.max_gap_us > s.last_us - s.first_us
                || (s.last_us - s.first_us).div_ceil(u64::from(s.packets - 1)) > s.max_gap_us
                || (!s.short_gap && s.last_us - s.first_us < u64::from(s.packets - 1) * 1_000_000)))
    {
        return Err(Error::Segment);
    }
    for (i, value) in [s.start_us, s.end_us, s.first_us, s.last_us, s.gap_word()]
        .into_iter()
        .enumerate()
    {
        put(out, 8 * i, value)
    }
    small(out, 40, s.packets);
    small(out, 44, s.loss_word());
    Ok(())
}
/// Supply a registration for each continuation, then stage that row.
/// The first argument of each callback is the first segment index (2,5,...).
pub fn encode(
    b: Binding,
    a: &Attempt,
    segments: impl IntoIterator<Item = Segment>,
    mut position: impl FnMut(u64) -> Option<Position>,
    mut stage: impl FnMut(u64, &Record) -> bool,
) -> Result<Record, Error> {
    let mut parent = b.header(b.parent, a.end_us, a.valid)?;
    let c = a.counts;
    if a.result == 0
        || !(1..=3).contains(&a.attempt)
        || a.segments == 0
        || !c.rate_sum.is_finite()
        || c.rate_sum < 0.0
        || c.packets.checked_mul(2_000_000) != Some(c.live_us)
        || (c.packets == 0 && (a.valid || c.rate_sum != 0.0 || c.pulses != 0))
        || (a.valid
            && (a.unknown
                || a.missing > 60
                || matches!(
                    a.reason,
                    Reason::Manual | Reason::Interrupted | Reason::Loss | Reason::Disconnect
                )))
        || (a.segments > 1 && !a.paused)
    {
        return Err(Error::Totals);
    }
    let mut last = a.start_us;
    let (mut active, mut packets, mut missing, mut unknown) = (0u64, 0u64, 0u64, false);
    let mut tail = [0; 256];
    let mut prev = b.parent;
    let mut iter = segments.into_iter();
    for index in 1..=a.segments {
        let s = iter.next().ok_or(Error::Segment)?;
        if s.index != index
            || s.start_us < last
            || (index == 1 && s.start_us != a.start_us)
            || s.end_us > a.end_us
        {
            return Err(Error::Segment);
        }
        if index == 1 {
            segment(&mut parent[200..248], s)?
        } else {
            let k = (index - 2) % 3;
            if k == 0 {
                let p = position(index).ok_or(Error::Output)?;
                if p.seq <= prev.seq || p.order <= prev.order {
                    return Err(Error::Binding);
                }
                prev = p;
                tail = b.header(p, a.end_us, true)?;
                tail[64..88].copy_from_slice(&b.instance);
                small(&mut tail, 88, b.stream);
                put(&mut tail, 92, b.parent.seq);
                put(&mut tail, 100, index);
                small(&mut tail, 108, (a.segments - index + 1).min(3) as u32);
            }
            segment(&mut tail[112 + 48 * k as usize..], s)?;
            if (k == 2 || index == a.segments) && !stage(index - k, &tail) {
                return Err(Error::Output);
            }
        }
        last = s.end_us;
        active += s.end_us - s.start_us;
        packets = packets
            .checked_add(u64::from(s.packets))
            .ok_or(Error::Totals)?;
        missing = missing
            .checked_add(u64::from(s.missing))
            .ok_or(Error::Totals)?;
        unknown |= s.unknown;
    }
    if iter.next().is_some()
        || (!a.paused && last != a.end_us)
        || (active, packets, missing, unknown) != (a.active_us, c.packets, a.missing, a.unknown)
    {
        return Err(Error::Totals);
    }
    put(&mut parent, 64, b.series);
    small(&mut parent, 72, a.result);
    small(&mut parent, 76, a.attempt);
    let reason = match a.reason {
        Reason::TargetLimit => 1,
        Reason::Target => 2,
        Reason::Limit => 3,
        Reason::Duration => 4,
        Reason::HistoryEnd => 10,
        Reason::Manual => 5,
        Reason::Interrupted => 6,
        Reason::Disconnect | Reason::Loss => 7,
    };
    small(&mut parent, 80, reason);
    parent[84] = a.paused as u8 | ((a.missing != 0) as u8) << 1 | (a.partial as u8) << 2;
    for (i, value) in [
        a.start_us, a.end_us, c.live_us, c.pulses, c.packets, a.missing,
    ]
    .into_iter()
    .enumerate()
    {
        put(&mut parent, 88 + i * 8, value)
    }
    if let Some(v) = c.stats() {
        for (i, value) in [
            Some(v.cps),
            Some(v.sigma_cps),
            Some(v.rate_usvh),
            v.sigma_usvh,
            v.epsilon_pct,
        ]
        .into_iter()
        .enumerate()
        {
            if let Some(x) = value {
                if !x.is_finite() {
                    return Err(Error::Totals);
                }
                parent[56] |= 2 << i;
                put(&mut parent, 136 + i * 8, x.to_bits())
            }
        }
    }
    put(&mut parent, 176, b.plan);
    put(&mut parent, 184, b.plan_revision);
    put(&mut parent, 192, c.rate_sum.to_bits());
    put(&mut parent, 248, a.segments);
    Ok(parent)
}

// Re-read an uncorrected local attempt. A page checksum alone cannot bind
// the continuations to their parent or establish the displayed totals.
fn wide(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}
fn word(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

pub struct Review {
    parent: Record,
    dictionary: u64,
    instance: [u8; 24],
    seen: u64,
    last: u64,
    packets: u64,
    missing: u64,
    unknown: bool,
}
impl Review {
    pub fn new(instance: [u8; 24], dictionary: u64, r: Record) -> Option<Self> {
        if dictionary == 0
            || instance == [0; 24]
            || word(&r, 0) != 4
            || word(&r, 4) != 1
            || [8, 16, 24, 48, 64, 176, 184, 248]
                .iter()
                .any(|&i| wide(&r, i) == 0)
            || word(&r, 72) == 0
            || !(1..=3).contains(&word(&r, 76))
            || !matches!(word(&r, 80), 1..=7 | 10)
            || word(&r, 84) > 7
            || wide(&r, 32) != wide(&r, 96)
            || !match (r[56] & 1, r[60]) {
                (0, 0) => r[40..48] == [0; 8],
                (1, 1..=3) => true,
                _ => false,
            }
            || r[61] > 1
            || r[62..64] != 192u16.to_le_bytes()
            || r[57..60] != [0; 3]
        {
            return None;
        }
        let mut out = Self {
            parent: r,
            dictionary,
            instance,
            seen: 0,
            last: wide(&r, 88),
            packets: 0,
            missing: 0,
            unknown: false,
        };
        out.add(&r[200..248])?;
        Some(out)
    }
    fn add(&mut self, b: &[u8]) -> Option<()> {
        let loss = word(b, 44);
        let gap = wide(b, 32);
        let s = Segment {
            index: self.seen + 1,
            start_us: wide(b, 0),
            end_us: wide(b, 8),
            first_us: wide(b, 16),
            last_us: wide(b, 24),
            max_gap_us: gap & (u64::MAX >> 1),
            short_gap: gap >> 63 != 0,
            packets: word(b, 40),
            missing: loss & ((1 << 30) - 1),
            independent: loss & (1 << 30) != 0,
            unknown: loss >> 31 != 0,
        };
        segment(&mut [0; 48], s).ok()?;
        if s.start_us < self.last
            || (self.seen == 0 && s.start_us != self.last)
            || s.end_us > wide(&self.parent, 96)
        {
            return None;
        }
        if !s.independent && !s.unknown {
            let gap = if s.packets == 0 {
                s.end_us - s.start_us
            } else {
                (s.first_us - s.start_us)
                    .max(s.max_gap_us)
                    .max(s.end_us - s.last_us)
            };
            if gap >= 3_000_000 || s.short_gap {
                return None;
            }
        }
        self.last = s.end_us;
        self.seen += 1;
        self.packets = self.packets.checked_add(u64::from(s.packets))?;
        self.missing = self.missing.checked_add(u64::from(s.missing))?;
        self.unknown |= s.unknown;
        Some(())
    }
    pub fn part(&mut self, dictionary: u64, r: &Record) -> Option<()> {
        let p = &self.parent;
        let delta = 1 + (self.seen - 1) / 3;
        let n = wide(p, 248).checked_sub(self.seen)?.min(3) as usize;
        if n == 0
            || dictionary != self.dictionary
            || r[..8] != p[..8]
            || wide(r, 8) != wide(p, 8).checked_add(delta)?
            || wide(r, 16) != wide(p, 16).checked_add(delta)?
            || r[24..56] != p[24..56]
            || r[56..64] != [p[56] & 1, 0, 0, 0, p[60], 1, 192, 0]
            || r[64..88] != self.instance
            || r[88..92] != p[..4]
            || wide(r, 92) != wide(p, 8)
            || wide(r, 100) != self.seen + 1
            || word(r, 108) != n as u32
            || r[112 + 48 * n..].iter().any(|&v| v != 0)
        {
            return None;
        }
        for b in r[112..112 + 48 * n].chunks_exact(48) {
            self.add(b)?
        }
        Some(())
    }
    pub fn parent(&self) -> &Record {
        &self.parent
    }
    pub fn finish(&self) -> Option<(crate::measurement::Counts, bool)> {
        let p = &self.parent;
        let c = crate::measurement::Counts {
            packets: self.packets,
            pulses: wide(p, 112),
            live_us: wide(p, 104),
            rate_sum: f64::from_bits(wide(p, 192)),
        };
        let paused = p[84] & 1 != 0;
        let stop = word(p, 80);
        if self.seen != wide(p, 248)
            || (!paused && (self.seen != 1 || self.last != wide(p, 96)))
            || self.packets != wide(p, 120)
            || self.missing != wide(p, 128)
            || c.packets.checked_mul(2_000_000)? != c.live_us
            || !c.rate_sum.is_finite()
            || c.rate_sum < 0.0
            || (c.packets == 0 && (c.pulses != 0 || c.rate_sum != 0.0))
            || (p[61] == 1
                && (self.unknown || self.missing > 60 || c.packets == 0 || matches!(stop, 5..=7)))
            || (p[84] & 2 != 0) != (self.missing != 0)
            || (p[84] & 4 != 0) != (self.unknown || self.missing != 0 || matches!(stop, 5..=7))
        {
            return None;
        }
        let mut mask = p[56] & 1;
        let stats = c.stats();
        for (i, v) in [
            stats.map(|v| v.cps),
            stats.map(|v| v.sigma_cps),
            stats.map(|v| v.rate_usvh),
            stats.and_then(|v| v.sigma_usvh),
            stats.and_then(|v| v.epsilon_pct),
        ]
        .into_iter()
        .enumerate()
        {
            if let Some(x) = v {
                if !x.is_finite() {
                    return None;
                }
                mask |= 2 << i
            }
            if wide(p, 136 + i * 8) != v.unwrap_or(0.0).to_bits() {
                return None;
            }
        }
        (mask == p[56]).then_some((c, self.unknown))
    }
}
