//! M1 history measurement on a verified, ordered raw snapshot.
//! The caller resolves the catalog and proves a unique clock segment
//! covering both bounds before opening the pass. Never use receipt UTC.
use crate::{
    decoder::decode_body,
    history_plan::HistoryPlan,
    measurement::{Attempt, Event, Plan, Segment, Series, Start, Stop},
    raw::{self, Timestamp},
};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    BadRange,
    NoData,
    Ambiguous,
    Corrupt,
    Changed,
    Capacity,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slice {
    pub instance: [u8; 24],
    pub stream: u32,
    pub device: u64,
    pub source: u64,
    pub boot: u64,
    pub generation: u64,
    pub clock_revision: u64,
    pub from: i64,
    pub to: i64,
    pub start_us: u64,
    pub end_us: u64,
}
impl Slice {
    pub fn includes(self, r: &raw::RawSlot) -> Result<bool, Error> {
        self.schedule()?;
        let m = r.meta;
        let s = self;
        if m.instance != s.instance || m.stream != s.stream {
            return Err(Error::Ambiguous);
        }
        let in_mono = m.boot == s.boot && (s.start_us..s.end_us).contains(&r.mono_us);
        let from = s.from * 1_000_000;
        let utc = match m.timestamp {
            Timestamp::Rtc(t)
            | Timestamp::Ntp(t)
            | Timestamp::Browser(t)
            | Timestamp::Derived(t) => t,
            Timestamp::Unknown if !in_mono => return Ok(false),
            Timestamp::Unknown => return Err(Error::Ambiguous),
        };
        let in_utc = (from..s.to * 1_000_000).contains(&utc);
        if in_mono != in_utc {
            return Err(Error::Ambiguous);
        }
        if !in_mono {
            return Ok(false);
        }
        if m.source_id != s.source || utc.abs_diff(from) != r.mono_us - s.start_us {
            return Err(Error::Ambiguous);
        }
        Ok(true)
    }

    pub fn schedule(self) -> Result<Plan, Error> {
        let from = self.from.checked_mul(1_000_000).ok_or(Error::BadRange)?;
        let to = self.to.checked_mul(1_000_000).ok_or(Error::BadRange)?;
        if from >= to {
            return Err(Error::BadRange);
        }
        if self.stream == 0
            || [
                self.boot,
                self.source,
                self.device,
                self.generation,
                self.clock_revision,
            ]
            .contains(&0)
            || self.end_us.checked_sub(self.start_us) != Some(to.abs_diff(from))
        {
            return Err(Error::Ambiguous);
        }
        Ok(Plan {
            start: Start::History {
                end_us: self.end_us,
            },
            stop: Stop::HistoryEnd,
            results: 1,
            pause_s: 0,
            retry_invalid: false,
            lost_max: 0,
        })
    }
}
#[derive(Debug, PartialEq)]
pub struct Preview {
    slice: Slice,
    attempt: Attempt,
    segment: Segment,
    versions: [u8; 32],
    token: [u8; 32],
    gaps: u64,
}
/// Durable receipt commits the normalized command, never the temporary token.
pub fn command_digest(id: u64, from: i64, to: i64, name: &str, token: &[u8; 32]) -> [u8; 32] {
    let mut d = Sha256::new();
    d.update(b"AFR-command-1");
    d.update(id.to_le_bytes());
    d.update(from.to_le_bytes());
    d.update(to.to_le_bytes());
    d.update(token);
    d.update(name.as_bytes());
    d.finalize().into()
}
impl Preview {
    /// Count suspect intervals, not the number of missed detector packets.
    pub fn gaps(&self) -> u64 {
        self.gaps
    }
    pub fn attempt(&self) -> &Attempt {
        &self.attempt
    }
    pub fn segment(&self) -> &Segment {
        &self.segment
    }
    pub fn versions(&self) -> [u8; 32] {
        self.versions
    }
    pub fn token(&self) -> [u8; 32] {
        self.token
    }
    /// Call on the writer's fresh pass before allocating a series number.
    pub fn verify(&self, expected: &[u8; 32]) -> Result<(), Error> {
        if self.token != *expected {
            return Err(Error::Changed);
        }
        Ok(())
    }
    pub fn plan(
        &self,
        expected: &[u8; 32],
        id: u64,
        revision: u64,
        series: u64,
        name: &str,
    ) -> Result<HistoryPlan, Error> {
        self.verify(expected)?;
        let mut data = [0; 34];
        data.get_mut(..name.len())
            .ok_or(Error::Capacity)?
            .copy_from_slice(name.as_bytes());
        let plan = HistoryPlan {
            id,
            revision,
            series,
            from: self.slice.from,
            to: self.slice.to,
            stream: self.slice.stream,
            name: data,
            len: name.len() as u8,
            digest: self.versions,
        };
        plan.encode().ok_or(Error::Corrupt)?;
        Ok(plan)
    }
}
pub struct Pass {
    slice: Slice,
    state: Series,
    versions: Sha256,
    bodies: Sha256,
    remaining: u64,
    prev: Option<(u64, u64, u64, u64)>,
    gaps: u64,
    failed: bool,
}
impl Pass {
    /// Count selected versions first. The two passes must use the same cut.
    pub fn new(slice: Slice, count: u64) -> Result<Self, Error> {
        let schedule = slice.schedule()?;
        if count == 0 {
            return Err(Error::NoData);
        }
        let state = Series::new(schedule, slice.start_us, None, 1).map_err(|_| Error::BadRange)?;
        let mut versions = Sha256::new();
        versions.update(b"AFR1");
        versions.update(slice.instance);
        versions.update(slice.stream.to_le_bytes());
        versions.update(slice.from.to_le_bytes());
        versions.update(slice.to.to_le_bytes());
        versions.update(count.to_le_bytes());
        let mut bodies = Sha256::new();
        bodies.update(b"AFR-preview-1");
        for x in [
            slice.device,
            slice.source,
            slice.boot,
            slice.generation,
            slice.clock_revision,
            slice.start_us,
            slice.end_us,
        ] {
            bodies.update(x.to_le_bytes());
        }
        Ok(Self {
            slice,
            state,
            versions,
            bodies,
            remaining: count,
            prev: None,
            gaps: 0,
            failed: false,
        })
    }
    /// Return false for an excluded boundary row. A failed pass cannot
    /// subsequently be finalized, even if the caller ignores the error.
    pub fn push(&mut self, bytes: &[u8; raw::SLOT_SIZE]) -> Result<bool, Error> {
        if self.failed {
            return Err(Error::Changed);
        }
        self.failed = true;
        let result = self.add(bytes);
        self.failed = result.is_err();
        result
    }
    fn add(&mut self, bytes: &[u8; raw::SLOT_SIZE]) -> Result<bool, Error> {
        let r = raw::decode(bytes).map_err(|_| Error::Corrupt)?;
        let m = r.meta;
        let s = self.slice;
        if !s.includes(&r)? {
            return Ok(false);
        }
        if !m.valid || [m.seq, m.session, m.registration_order].contains(&0) {
            return Err(Error::Corrupt);
        }
        let gap = if let Some((seq, order, session, last)) = self.prev {
            if m.seq <= seq || m.registration_order <= order {
                return Err(Error::Changed);
            }
            let dt = r.mono_us.checked_sub(last).ok_or(Error::Changed)?;
            m.seq - seq != 1 || m.session != session || !(1_000_000..3_000_000).contains(&dt)
        } else {
            r.mono_us - s.start_us >= 3_000_000
        };
        if gap {
            self.gaps += 1;
            self.state
                .step(r.mono_us, Event::Uncertain { backlog: false })
                .map_err(|_| Error::Corrupt)?;
        }
        let sample = decode_body(r.raw).map_err(|_| Error::Corrupt)?;
        let step = self
            .state
            .step(r.mono_us, Event::Packet { seq: m.seq, sample })
            .map_err(|_| Error::Corrupt)?;
        if !step.consumed || !step.accepted {
            return Err(Error::Corrupt);
        }
        self.remaining = self.remaining.checked_sub(1).ok_or(Error::Changed)?;
        self.versions.update(m.seq.to_le_bytes());
        self.versions.update(m.version.to_le_bytes());
        self.bodies.update(bytes);
        self.prev = Some((m.seq, m.registration_order, m.session, r.mono_us));
        Ok(true)
    }
    pub fn finish(self) -> Result<Preview, Error> {
        self.finish_with_ingress(false)
    }
    /// A rejected sample or queue barrier cannot establish a loss count.
    pub fn finish_with_ingress(mut self, uncertain: bool) -> Result<Preview, Error> {
        if self.failed || self.remaining != 0 {
            return Err(Error::Changed);
        }
        let last = self.prev.ok_or(Error::NoData)?.3;
        self.gaps += u64::from(self.slice.end_us - last >= 3_000_000);
        if uncertain {
            self.state
                .step(last, Event::Uncertain { backlog: false })
                .map_err(|_| Error::Corrupt)?;
            self.bodies.update(b"ingress-uncertain");
        }
        let done = self
            .state
            .step(self.slice.end_us, Event::Timer)
            .map_err(|_| Error::Corrupt)?;
        let versions = self.versions.finalize();
        self.bodies.update(versions);
        Ok(Preview {
            slice: self.slice,
            attempt: done.attempt.ok_or(Error::Corrupt)?,
            segment: done.segment.ok_or(Error::Corrupt)?,
            versions: versions.into(),
            token: self.bodies.finalize().into(),
            gaps: self.gaps,
        })
    }
}

/// Recheck retained AFM1 members in sequence order against a reviewed
/// attempt. The caller supplies the exact segment boundaries and resolves
/// the source dictionary. No inference from equal totals alone.
pub struct Members {
    hash: Option<Sha256>,
    prior: Option<(u64, u64, u64, u64)>,
    ordinal: usize,
    segment: [u8; 48],
    remaining: u32,
    failed: bool,
    packets: u64,
    pulses: u64,
    rate: f64,
    max_gap: u64,
}
impl Members {
    pub fn new(instance: [u8; 24], plan: Option<&HistoryPlan>, count: u64) -> Self {
        let hash = plan.map(|h| {
            let mut d = Sha256::new();
            d.update(b"AFR1");
            d.update(instance);
            d.update(h.stream.to_le_bytes());
            d.update(h.from.to_le_bytes());
            d.update(h.to.to_le_bytes());
            d.update(count.to_le_bytes());
            d
        });
        Self {
            hash,
            prior: None,
            ordinal: 0,
            segment: [0; 48],
            remaining: 0,
            failed: false,
            packets: 0,
            pulses: 0,
            rate: 0.0,
            max_gap: 0,
        }
    }
    /// Supply a segment from the reviewed attempt and its zero-based index.
    /// Empty segments have no calls. Any failed addition invalidates this pass.
    pub fn add(
        &mut self,
        r: &raw::RawSlot,
        parent: &crate::measure_record::Record,
        plan: Option<&HistoryPlan>,
        segment: &[u8; 48],
        ordinal: usize,
    ) -> Option<()> {
        if self.failed {
            return None;
        }
        self.failed = true;
        let word = |k: usize| u64::from_le_bytes(parent[k..k + 8].try_into().unwrap());
        let field = |k: usize| u64::from_le_bytes(segment[k..k + 8].try_into().unwrap());
        let m = r.meta;
        if !m.valid
            || m.version != 1
            || m.boot != word(24)
            || m.config_revision != word(48)
            || m.registration_order >= word(16)
            || m.stream != 1
            || [m.session, m.seq, m.registration_order].contains(&0)
            || ordinal as u64 >= word(248)
            || !(field(16)..=field(24)).contains(&r.mono_us)
            || self.packets >= word(120)
            || plan.is_some() != self.hash.is_some()
        {
            return None;
        }
        if let Some(h) = plan {
            let utc = match m.timestamp {
                Timestamp::Ntp(t) | Timestamp::Browser(t) => t,
                _ => return None,
            };
            if m.stream != h.stream
                || utc
                    != h.from
                        .checked_mul(1_000_000)?
                        .checked_add(i64::try_from(r.mono_us.checked_sub(word(88))?).ok()?)?
                || utc >= h.to.checked_mul(1_000_000)?
            {
                return None;
            }
            let d = self.hash.as_mut()?;
            d.update(m.seq.to_le_bytes());
            d.update(m.version.to_le_bytes());
        }
        let continuing = self.prior.is_some() && ordinal == self.ordinal;
        if let Some((seq, order, session, t)) = self.prior {
            if m.seq <= seq
                || m.registration_order <= order
                || session != m.session
                || ordinal < self.ordinal
            {
                return None;
            }
            let gap = r.mono_us.checked_sub(t)?;
            if continuing {
                if segment != &self.segment
                    || m.seq - seq != 1
                    || !(1_000_000..3_000_000).contains(&gap)
                {
                    return None;
                }
                self.max_gap = self.max_gap.max(gap);
            }
        }
        if !continuing {
            if self.remaining != 0 || r.mono_us != field(16) {
                return None;
            }
            self.ordinal = ordinal;
            self.segment = *segment;
            self.remaining = u32::from_le_bytes(segment[40..44].try_into().unwrap());
            self.max_gap = 0;
        }
        self.remaining = self.remaining.checked_sub(1)?;
        // The high bit of the stored gap denotes a short interval, which
        // cannot occur in a continuous replay. Compare the entire word.
        if self.remaining == 0 && (r.mono_us != field(24) || self.max_gap != field(32)) {
            return None;
        }
        let v = decode_body(r.raw).ok()?;
        self.packets += 1;
        self.pulses = self.pulses.checked_add(u64::from(v.pulses_2s))?;
        self.rate += f64::from(v.rate_usvh);
        self.prior = Some((m.seq, m.registration_order, m.session, r.mono_us));
        self.failed = false;
        Some(())
    }
    pub fn verify(
        self,
        parent: &crate::measure_record::Record,
        plan: Option<&HistoryPlan>,
    ) -> bool {
        let word = |k: usize| u64::from_le_bytes(parent[k..k + 8].try_into().unwrap());
        // Review proved that the sum of all segment counts equals the
        // parent total. No visited segment can contribute more than its share.
        !self.failed
            && self.prior.is_some()
            && self.remaining == 0
            && self.packets == word(120)
            && self.pulses == word(112)
            && self.rate.to_bits() == word(192)
            && self.hash.map(|d| <[u8; 32]>::from(d.finalize())) == plan.map(|h| h.digest)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        measure_record::{self, Binding, Position},
        measurement::Reason,
    };
    fn hex<const N: usize>(s: &str) -> [u8; N] {
        assert_eq!(s.len(), 2 * N);
        core::array::from_fn(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).unwrap())
    }
    fn slice() -> Slice {
        let mut instance = [0; 24];
        instance[23] = 1;
        Slice {
            instance,
            stream: 3,
            device: 7,
            source: 4,
            boot: 7,
            generation: 22,
            clock_revision: 1,
            from: 100,
            to: 104,
            start_us: 100000000,
            end_us: 104000000,
        }
    }
    fn slot(seq: u8, version: u8, pulses: u8) -> [u8; 192] {
        let us = 100_000_000u64 + u64::from(seq - 1) * 2_000_000;
        let mut b = [0; 192];
        b[23] = 1;
        b[24] = 1;
        b[28] = 1;
        b[32] = 3;
        b[36] = version;
        b[40] = seq;
        b[48] = seq;
        b[56] = 7;
        b[64..72].copy_from_slice(&us.to_le_bytes());
        b[72..80].copy_from_slice(&us.to_le_bytes());
        b[80] = 1;
        b[88] = 1;
        b[92] = 2;
        b[93] = 1;
        b[94] = 64;
        b[105] = pulses;
        b[112] = 1;
        b[120] = 4;
        b
    }
    fn member(seq: u8) -> raw::RawSlot {
        let mut b = slot(seq, 1, 3);
        b[32] = 1;
        raw::decode(&b).unwrap()
    }
    fn span(first: u64, last: u64) -> [u8; 48] {
        let mut s = [0; 48];
        for (i, x) in [first, last, first, last, last - first]
            .into_iter()
            .enumerate()
        {
            s[i * 8..i * 8 + 8].copy_from_slice(&x.to_le_bytes());
        }
        s[40] = 2;
        s
    }
    fn paused() -> (measure_record::Record, [u8; 48], [u8; 48]) {
        let mut r = [0; 256];
        r[16] = 20;
        r[24] = 7;
        r[48] = 1;
        r[84] = 1;
        r[112] = 12;
        r[120] = 4;
        r[248] = 3;
        let a = span(100_000_000, 102_000_000);
        r[200..248].copy_from_slice(&a);
        (r, a, span(110_000_000, 111_500_000))
    }
    #[test]
    fn pause_skips_empty_segment_and_resets_gap() {
        let (r, a, b) = paused();
        let mut m = Members::new(slice().instance, None, 4);
        for seq in [1, 2] {
            m.add(&member(seq), &r, None, &a, 0).unwrap();
        }
        m.add(&member(6), &r, None, &b, 2).unwrap();
        let mut last = member(7);
        last.mono_us = 111_500_000;
        m.add(&last, &r, None, &b, 2).unwrap();
        assert!(m.verify(&r, None));
    }
    #[test]
    fn pause_does_not_excuse_substitutions() {
        let (r, a, b) = paused();
        for k in 0..6 {
            let mut m = Members::new(slice().instance, None, 4);
            m.add(&member(1), &r, None, &a, 0).unwrap();
            let mut next = member(6);
            if k != 0 {
                m.add(&member(2), &r, None, &a, 0).unwrap();
            }
            let mut ordinal = 2;
            match k {
                0 => (), // left the first segment before its final packet
                1 => next.meta.seq = 2,
                2 => next.meta.registration_order = 2,
                3 => next.meta.session += 1,
                4 => next.mono_us += 1,
                _ => ordinal = 0,
            }
            assert_eq!(m.add(&next, &r, None, &b, ordinal), None);
            assert!(!m.verify(&r, None));
        }
        let mut m = Members::new(slice().instance, None, 4);
        m.add(&member(1), &r, None, &a, 0).unwrap();
        m.add(&member(2), &r, None, &a, 0).unwrap();
        assert!(!m.verify(&r, None)); // omitted a whole nonempty segment
    }
    #[test]
    fn reject_wrong_final_time_max_gap_count_or_sequence() {
        let (r, a, _) = paused();
        for k in 0..5 {
            let mut m = Members::new(slice().instance, None, 4);
            let mut last = member(2);
            let mut s = a;
            match k {
                0 => last.mono_us -= 1,
                1 => s[32] ^= 1,
                2 => s[40] = 1,
                3 => last.meta.seq += 1,
                _ => last.mono_us = 100_500_000,
            }
            let result = m
                .add(&member(1), &r, None, &s, 0)
                .and_then(|_| m.add(&last, &r, None, &s, 0));
            assert_eq!(result, None);
            assert!(!m.verify(&r, None));
        }
    }
    fn replay(s: Slice, v: u8, pulses: u8) -> Preview {
        let mut p = Pass::new(s, 2).unwrap();
        for (i, n) in [(1, 2), (2, pulses), (3, 7)] {
            let mut b = slot(i, v, n);
            b[32] = s.stream as u8;
            assert_eq!(p.push(&b), Ok(i != 3));
        }
        p.finish().unwrap()
    }
    #[test]
    fn exact_transfer_r() {
        let s = slice();
        let p = replay(s, 1, 3);
        assert_eq!(
            p.versions(),
            hex("4186346069495eab4e53a6cdd21a811f685d4d43641a44105d2d3cecd5a7afa4")
        );
        let a = p.attempt();
        assert!(a.valid);
        assert_eq!(a.reason, Reason::HistoryEnd);
        assert_eq!(
            (a.counts.pulses, a.counts.packets, a.counts.live_us),
            (5, 2, 4000000)
        );
        let b = Binding {
            instance: s.instance,
            boot: 7,
            stream: 4,
            config: 1,
            series: 1,
            plan: 7,
            plan_revision: 1,
            parent: Position {
                seq: 41,
                order: 41,
                revision: 1,
                time: Timestamp::Ntp(104000000),
            },
        };
        let bytes = measure_record::encode(b, a, [*p.segment()], |_| None, |_, _| false).unwrap();
        // docs/af08-transfer.md, R, exact record after the CSV.
        assert_eq!(bytes,hex("040000000100000029000000000000002900000000000000070000000000000000ea32060000000000ea32060000000001000000000000003f0000000201c000010000000000000001000000010000000a0000000000000000e1f5050000000000ea32060000000000093d0000000000050000000000000002000000000000000000000000000000000000000000f43fa8f4979b77e3e13f00000000000000000000000000000000d1f17d82555c464007000000000000000100000000000000000000000000000000e1f5050000000000ea32060000000000e1f50500000000806514060000000080841e000000000002000000000000000100000000000000"));
    }
    #[test]
    fn stale_preview_and_changed_provenance() {
        let s = slice();
        let p = replay(s, 1, 3);
        let token = p.token();
        let revised = replay(s, 2, 3);
        assert_eq!(
            revised.versions(),
            hex("6a2766c036d540e2ae62e5c40d7c652467081d88453540c2c73ac88feaecbf61")
        );
        assert_eq!(p.attempt(), revised.attempt());
        assert_eq!(revised.verify(&token), Err(Error::Changed));
        let changed = replay(s, 1, 4);
        assert_eq!(p.versions(), changed.versions());
        assert_eq!(changed.plan(&token, 7, 1, 1, "R"), Err(Error::Changed));
        for other in [
            Slice {
                clock_revision: 2,
                ..s
            },
            Slice {
                generation: 23,
                ..s
            },
            Slice { device: 8, ..s },
        ] {
            assert_eq!(replay(other, 1, 3).verify(&token), Err(Error::Changed));
        }
        let seven = replay(Slice { stream: 7, ..s }, 1, 3);
        let plan = seven.plan(&seven.token(), 7, 1, 1, "R").unwrap();
        assert_eq!(
            plan.digest,
            hex("0801654f29d955c8bb4a2e1d00a65ab1a334726f7e633f69dfd0b6dbff51cb7c")
        );
        assert_eq!(HistoryPlan::decode(&plan.encode().unwrap()), Some(plan));
    }
    #[test]
    fn bad_bounds_empty_duplicate_and_clock_conflict() {
        let s = slice();
        assert_eq!(Slice { to: s.from, ..s }.schedule(), Err(Error::BadRange));
        assert!(matches!(Pass::new(s, 0), Err(Error::NoData)));
        for (offset, val) in [(56, 8), (72, 1), (40, 1), (48, 1)] {
            let mut p = Pass::new(s, 2).unwrap();
            p.push(&slot(1, 1, 2)).unwrap();
            let mut b = slot(2, 1, 3);
            b[offset] = val;
            assert!(p.push(&b).is_err());
            assert_eq!(p.finish(), Err(Error::Changed));
        }
    }
    #[test]
    fn missing_identity_or_session_break_is_not_a_pause() {
        for offset in [40, 112] {
            let mut p = Pass::new(slice(), 2).unwrap();
            p.push(&slot(1, 1, 2)).unwrap();
            let mut b = slot(2, 1, 3);
            b[offset] = 3;
            b[48] = 3;
            p.push(&b).unwrap();
            let v = p.finish().unwrap();
            let a = v.attempt();
            assert!(a.unknown && !a.valid && !a.paused);
            assert_eq!(v.gaps(), 1);
            assert_eq!(a.counts.live_us, 4000000);
        }
    }

    #[test]
    fn gap_edges_and_coincident_signals() {
        for (first, last, break_session, gaps) in [
            (2_999_999, 5_999_998, false, 0),
            (3_000_000, 5_999_999, false, 1),
            (2_000_000, 5_000_000, false, 2),
            (2_000_000, 5_000_000, true, 2),
            (1_000_000, 2_000_000, false, 1),
            (1_000_000, 1_999_999, false, 2),
            (3_000_000, 3_000_000, false, 3),
        ] {
            let s = Slice {
                to: 108,
                end_us: 108_000_000,
                ..slice()
            };
            let mut p = Pass::new(s, 2).unwrap();
            for (seq, offset) in [(1, first), (2, last)] {
                let mut b = slot(seq, 1, 0);
                let at = s.start_us + offset;
                b[64..72].copy_from_slice(&at.to_le_bytes());
                b[72..80].copy_from_slice(&at.to_le_bytes());
                if seq == 2 && break_session {
                    b[112] = 2
                }
                p.push(&b).unwrap();
            }
            let v = p.finish().unwrap();
            assert_eq!(v.gaps(), gaps);
            assert_eq!(v.attempt().valid, gaps == 0);
            assert_eq!(v.attempt().unknown, gaps != 0);
            assert_eq!(v.attempt().missing, 0);
            assert_eq!(v.attempt().counts.live_us, 4_000_000);
        }
    }
    #[test]
    fn rejected_body_is_not_a_proven_missing_packet() {
        let mut p = Pass::new(slice(), 2).unwrap();
        p.push(&slot(1, 1, 2)).unwrap();
        p.push(&slot(2, 1, 3)).unwrap();
        let v = p.finish_with_ingress(true).unwrap();
        assert_eq!((v.gaps(), v.attempt().missing), (0, 0));
        assert!(v.attempt().partial && v.attempt().unknown && !v.attempt().valid);
        assert_ne!(v.token(), replay(slice(), 1, 3).token());
    }

    #[test]
    fn complete_local_span_without_narrowing_packet_count() {
        let n = 97965u64;
        let s = Slice {
            to: 100 + 2 * n as i64,
            end_us: 100_000_000 + 2_000_000 * n,
            ..slice()
        };
        let mut p = Pass::new(s, n).unwrap();
        for i in 0..n {
            let mut b = slot(1, 1, 3);
            let at = s.start_us + i * 2_000_000;
            b[40..48].copy_from_slice(&(i + 1).to_le_bytes());
            b[48..56].copy_from_slice(&(i + 1).to_le_bytes());
            b[64..72].copy_from_slice(&at.to_le_bytes());
            b[72..80].copy_from_slice(&at.to_le_bytes());
            p.push(&b).unwrap();
        }
        let r = p.finish().unwrap();
        assert_eq!(r.gaps(), 0);
        assert!(r.attempt().valid);
        let c = r.attempt().counts;
        assert_eq!(
            (c.packets, c.pulses, c.live_us),
            (97965, 293895, 195930000000)
        );
        assert_eq!(
            r.versions(),
            hex("9d64f0df559a737e64a8f2b72451e0188eaaa8e09bc74b6cb36664fb5675ba71")
        );
    }
}
