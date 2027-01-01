//! M1 measurement state machine. One writer per series and boot.
//! Stage a copy, durably publish the returned segment/attempt and new state
//! together, then advance the input cursor only if Step::consumed is true.
//! The command journal owns request deduplication and plan identity.
use crate::decoder::Sample;

const S: u64 = 1_000_000;
const MAX: u32 = 3_600_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    Now,
    Delay(u32),
    Calendar(i64), // UTC microseconds
    History { end_us: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    Duration(u32),
    Target {
        min_s: u32,
        max_s: u32,
        epsilon_x100: u16,
    },
    HistoryEnd,
}

impl Default for Stop {
    fn default() -> Self {
        Self::Target {
            min_s: 10,
            max_s: 3600,
            epsilon_x100: 100,
        }
    }
}

pub fn threshold(e: u16) -> Option<u64> {
    (10..=5000)
        .contains(&e)
        .then(|| 100_000_000u64.div_ceil(u64::from(e).pow(2)))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plan {
    pub start: Start,
    pub stop: Stop,
    /// Zero selects continuous operation, bounded by reserved journal space.
    pub results: u32,
    pub pause_s: u32,
    pub retry_invalid: bool,
    pub lost_max: u8,
}

impl Default for Plan {
    fn default() -> Self {
        Self {
            start: Start::Now,
            stop: Stop::default(),
            results: 1,
            pause_s: 0,
            retry_invalid: true,
            lost_max: 2,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Plan,
    TimeNotSynced,
    Space,
    Order,
    Overflow,
    State,
    Evidence,
}

impl Plan {
    pub fn required_slots(&self) -> Result<u32, Error> {
        if self.results > 1000 || self.pause_s > MAX || self.lost_max > 60 {
            return Err(Error::Plan);
        }
        match (self.start, self.stop) {
            (Start::History { .. }, Stop::HistoryEnd)
                if self.results == 1 && !self.retry_invalid && self.pause_s == 0 =>
            {
                ()
            }
            (Start::History { .. }, _) | (_, Stop::HistoryEnd) => return Err(Error::Plan),
            (_, Stop::Duration(d)) if (10..=MAX).contains(&d) => (),
            (
                _,
                Stop::Target {
                    min_s,
                    max_s,
                    epsilon_x100,
                },
            ) if min_s > 0
                && min_s <= max_s
                && max_s <= MAX
                && threshold(epsilon_x100).is_some() =>
            {
                ()
            }
            _ => return Err(Error::Plan),
        }
        if let Start::Delay(d) = self.start {
            if !(1..=604_800).contains(&d) {
                return Err(Error::Plan);
            }
        }
        Ok(if self.results == 0 {
            1
        } else {
            self.results * if self.retry_invalid { 3 } else { 1 }
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Counts {
    pub packets: u64,
    pub pulses: u64,
    pub live_us: u64,
    pub rate_sum: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stats {
    pub cps: f64,
    pub sigma_cps: f64,
    pub rate_usvh: f64,
    pub sigma_usvh: Option<f64>,
    pub epsilon_pct: Option<f64>,
}

impl Counts {
    fn add(&mut self, other: Self) -> Result<(), Error> {
        self.packets = self
            .packets
            .checked_add(other.packets)
            .ok_or(Error::Overflow)?;
        self.live_us = self
            .live_us
            .checked_add(other.live_us)
            .ok_or(Error::Overflow)?;
        self.pulses = self
            .pulses
            .checked_add(other.pulses)
            .ok_or(Error::Overflow)?;
        self.rate_sum += other.rate_sum;
        if !self.rate_sum.is_finite() {
            return Err(Error::Overflow);
        }
        Ok(())
    }

    pub fn stats(&self) -> Option<Stats> {
        if self.packets == 0 || self.live_us == 0 {
            return None;
        }
        let rate = self.rate_sum / self.packets as f64;
        let live = self.live_us as f64 / S as f64;
        // Same integer rounding as window::count_root, extended to u64 sums.
        let root = (self.pulses > 0).then(|| {
            let shift = 52 - self.pulses.ilog2() / 2;
            let x = u128::from(self.pulses) << (2 * shift);
            let floor = x.isqrt();
            (floor + u128::from(x - floor * floor > floor)) as f64 / (1u64 << shift) as f64
        });
        Some(Stats {
            cps: self.pulses as f64 / live,
            sigma_cps: root.unwrap_or(1.0) / live,
            rate_usvh: rate,
            sigma_usvh: root.map(|n| rate / n),
            epsilon_pct: root.map(|n| 100.0 / n),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Segment {
    pub index: u64,
    pub start_us: u64,
    pub end_us: u64,
    pub first_us: u64,
    pub last_us: u64,
    pub max_gap_us: u64,
    pub short_gap: bool,
    pub packets: u32,
    pub missing: u32,
    pub independent: bool,
    pub unknown: bool,
}

impl Segment {
    pub fn gap_word(&self) -> u64 {
        self.max_gap_us | ((self.short_gap as u64) << 63)
    }
    pub fn loss_word(&self) -> u32 {
        self.missing | ((self.independent as u32) << 30) | ((self.unknown as u32) << 31)
    }

    fn record(&mut self, t: u64) -> Result<(), Error> {
        if self.packets == 0 {
            self.first_us = t;
        } else {
            let gap = t - self.last_us;
            if gap >> 63 != 0 {
                return Err(Error::Overflow);
            }
            self.max_gap_us = self.max_gap_us.max(gap);
            self.short_gap |= gap < S;
        }
        self.last_us = t;
        self.packets = self.packets.checked_add(1).ok_or(Error::Overflow)?;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Duration,
    Target,
    TargetLimit,
    Limit,
    HistoryEnd,
    Loss,
    Disconnect,
    Manual,
    Interrupted,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Attempt {
    pub result: u32,
    pub attempt: u32,
    pub start_us: u64,
    pub end_us: u64,
    pub active_us: u64,
    pub segments: u64,
    pub counts: Counts,
    pub missing: u64,
    pub unknown: bool,
    pub valid: bool,
    pub partial: bool,
    pub paused: bool,
    pub reason: Reason,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Calendar,
    Waiting(u64),
    Active,
    Paused,
    Absent(u64),
    Complete,
    Stopped,
    Interrupted,
    JournalFull,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    Timer,
    Clock(i64),
    Packet {
        seq: u64,
        sample: Sample,
    },
    Pause,
    /// Additional continuation places already reserved by the ledger.
    Resume {
        slots: u32,
    },
    Stop,
    Disconnect,
    /// A proven loss count for distinct missing positions at this time.
    Missing(u32),
    /// Corrupt detector data has an ingress time. A queue barrier only
    /// timestamps detection, so it can also affect the preceding interval.
    Uncertain {
        backlog: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Step {
    /// False means a timer closed an earlier attempt. Present this input again.
    pub consumed: bool,
    pub accepted: bool,
    pub segment: Option<Segment>,
    pub attempt: Option<Attempt>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Series {
    plan: Plan,
    phase: Phase,
    watermark: u64,
    last_seq: Option<u64>,
    remaining: u32,
    current: Attempt,
    segment: Segment,
    total: Counts,
}

impl Series {
    /// Caller supplies a dedicated reservation (excluding continuation places).
    pub fn new(plan: Plan, at_us: u64, utc_us: Option<i64>, slots: u32) -> Result<Self, Error> {
        if plan.required_slots()? > slots {
            return Err(Error::Space);
        }
        let phase = match plan.start {
            Start::Now => Phase::Active,
            Start::History { end_us } if end_us > at_us => Phase::Active,
            Start::History { .. } => return Err(Error::Plan),
            Start::Delay(d) => {
                Phase::Waiting(at_us.checked_add(u64::from(d) * S).ok_or(Error::Overflow)?)
            }
            Start::Calendar(t) => {
                let now = utc_us.ok_or(Error::TimeNotSynced)?;
                if t < now || t.abs_diff(now) > 31 * 86400 * S {
                    return Err(Error::Plan);
                }
                if t == now {
                    Phase::Active
                } else {
                    Phase::Calendar
                }
            }
        };
        let mut state = Self {
            plan,
            phase,
            watermark: at_us,
            last_seq: None,
            remaining: slots,
            current: Self::blank(1, 1, at_us),
            segment: Segment::default(),
            total: Counts::default(),
        };
        if phase == Phase::Active {
            state.open(at_us);
        }
        Ok(state)
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }
    /// The ledger supplies one newly reserved primary slot before the
    /// current attempt finishes. Never reopen a stopped series.
    pub fn reserve_next(&mut self) -> Result<(), Error> {
        if self.plan.results != 0
            || self.remaining != 1
            || !matches!(
                self.phase,
                Phase::Active
                    | Phase::Paused
                    | Phase::Absent(_)
                    | Phase::Waiting(_)
                    | Phase::Calendar
            )
        {
            return Err(Error::State);
        }
        self.remaining = 2;
        Ok(())
    }
    pub fn total(&self) -> Counts {
        self.total
    }
    pub fn number(&self) -> (u32, u32) {
        (self.current.result, self.current.attempt)
    }
    pub fn progress(&self) -> Option<Counts> {
        matches!(self.phase, Phase::Active | Phase::Paused).then_some(self.current.counts)
    }

    fn blank(result: u32, attempt: u32, t: u64) -> Attempt {
        Attempt {
            result,
            attempt,
            start_us: t,
            end_us: t,
            active_us: 0,
            segments: 0,
            counts: Counts::default(),
            missing: 0,
            unknown: false,
            valid: false,
            partial: false,
            paused: false,
            reason: Reason::Duration,
        }
    }

    fn open(&mut self, t: u64) {
        self.phase = Phase::Active;
        self.current = Self::blank(self.current.result, self.current.attempt, t);
        self.segment = Segment {
            index: 1,
            start_us: t,
            ..Segment::default()
        };
    }

    fn target(&self) -> bool {
        matches!(self.plan.stop,Stop::Target {epsilon_x100,..}
            if threshold(epsilon_x100).is_some_and(|n|self.current.counts.pulses >= n))
    }

    /// The adapter must also wake at the minimum when the count is sufficient.
    pub fn next_timer(&self) -> Result<Option<u64>, Error> {
        match self.phase {
            Phase::Waiting(t) => return Ok(Some(t)),
            Phase::Active => (),
            _ => return Ok(None),
        }
        let seconds = match self.plan.stop {
            Stop::Duration(d) => d,
            Stop::Target { min_s, max_s, .. } => {
                if self.target() {
                    min_s
                } else {
                    max_s
                }
            }
            Stop::HistoryEnd => {
                if let Start::History { end_us } = self.plan.start {
                    return Ok(Some(end_us));
                } else {
                    return Err(Error::Plan);
                }
            }
        };
        let remaining = (u64::from(seconds) * S).saturating_sub(self.current.active_us);
        self.segment
            .start_us
            .checked_add(remaining)
            .map(Some)
            .ok_or(Error::Overflow)
    }

    pub fn step(&mut self, t: u64, event: Event) -> Result<Step, Error> {
        self.step_with(t, event, |_| None)
    }

    /// Supply an independent complete loss tally restricted to the segment
    /// being closed, or None to use observed timing and known losses.
    pub fn step_with(
        &mut self,
        t: u64,
        event: Event,
        proof: impl FnOnce(&Segment) -> Option<u32>,
    ) -> Result<Step, Error> {
        let mut next = *self;
        let out = next.advance(t, event, proof)?;
        *self = next;
        Ok(out)
    }

    fn advance(
        &mut self,
        t: u64,
        event: Event,
        proof: impl FnOnce(&Segment) -> Option<u32>,
    ) -> Result<Step, Error> {
        if t < self.watermark {
            return Err(Error::Order);
        }
        let mut out = Step {
            consumed: true,
            ..Step::default()
        };
        match self.phase {
            Phase::Waiting(due) if t >= due && !(event == Event::Stop && t == due) => {
                self.open(due)
            }
            Phase::Calendar if matches!((event,self.plan.start),(Event::Clock(now),Start::Calendar(due)) if now>=due) => {
                self.open(t)
            }
            Phase::Absent(due) if matches!(event, Event::Packet { .. }) => {
                if t >= due {
                    self.open(t);
                } else {
                    self.phase = Phase::Waiting(due);
                }
            }
            _ => (),
        }
        if self.phase == Phase::Active {
            if matches!(event, Event::Uncertain { backlog: true }) {
                self.segment.unknown = true;
            }
            let due = self.next_timer()?.ok_or(Error::State)?;
            if t > due || (t == due && event != Event::Stop) {
                let reason = match self.plan.stop {
                    Stop::Duration(_) => Reason::Duration,
                    Stop::HistoryEnd => Reason::HistoryEnd,
                    Stop::Target { min_s, max_s, .. } => match (self.target(), min_s == max_s) {
                        (false, _) => Reason::Limit,
                        (true, true) => Reason::TargetLimit,
                        (true, false) => Reason::Target,
                    },
                };
                self.watermark = due;
                // A barrier drained exactly at the cut covers only the
                // preceding FIFO prefix. A timestamped rejection at the
                // cut belongs to the next half-open interval instead.
                out.consumed = t == due && matches!(event, Event::Uncertain { backlog: true });
                return self.finish(due, reason, out, proof);
            }
        }
        self.watermark = t;
        if let Event::Packet { seq, .. } = event {
            if self.last_seq.is_some_and(|last| seq <= last) {
                return Err(Error::Order);
            }
            self.last_seq = Some(seq);
        }
        if event == Event::Stop {
            if matches!(self.phase, Phase::Active | Phase::Paused) {
                return self.finish(t, Reason::Manual, out, proof);
            }
            if matches!(
                self.phase,
                Phase::Waiting(_) | Phase::Calendar | Phase::Absent(_)
            ) {
                self.phase = Phase::Stopped;
            }
            return Ok(out);
        }
        if let Event::Resume { slots } = event {
            if self.phase != Phase::Paused {
                return Err(Error::State);
            }
            if self.current.segments % 3 == 1 && slots == 0 {
                return Err(Error::Space);
            }
            self.segment = Segment {
                index: self
                    .current
                    .segments
                    .checked_add(1)
                    .ok_or(Error::Overflow)?,
                start_us: t,
                ..Segment::default()
            };
            self.phase = Phase::Active;
            return Ok(out);
        }
        if self.phase != Phase::Active {
            if event == Event::Disconnect {
                if let Phase::Waiting(due) = self.phase {
                    self.phase = Phase::Absent(due);
                }
            }
            if event == Event::Pause {
                return Err(Error::State);
            }
            return Ok(out);
        }
        match event {
            Event::Pause => {
                if self.plan.stop == Stop::HistoryEnd {
                    return Err(Error::State);
                }
                out.segment = Some(self.close_segment(t, false, proof)?);
                self.current.paused = true;
                self.phase = Phase::Paused;
                if self.current.missing > u64::from(self.plan.lost_max) {
                    return self.finish(t, Reason::Loss, out, |_| None);
                }
            }
            Event::Disconnect => return self.finish(t, Reason::Disconnect, out, proof),
            Event::Uncertain { .. } => self.segment.unknown = true,
            Event::Missing(n) => {
                self.segment.missing = self
                    .segment
                    .missing
                    .checked_add(n)
                    .filter(|&v| v < 1 << 30)
                    .ok_or(Error::Overflow)?;
                if self
                    .current
                    .missing
                    .checked_add(u64::from(self.segment.missing))
                    .ok_or(Error::Overflow)?
                    > u64::from(self.plan.lost_max)
                {
                    return self.finish(t, Reason::Loss, out, proof);
                }
            }
            Event::Packet { sample, .. } => {
                self.segment.record(t)?;
                self.current.counts.add(Counts {
                    packets: 1,
                    pulses: u64::from(sample.pulses_2s),
                    live_us: 2 * S,
                    rate_sum: f64::from(sample.rate_usvh),
                })?;
                out.accepted = true;
                if let Stop::Target { min_s, .. } = self.plan.stop {
                    if self.target()
                        && self.current.active_us + (t - self.segment.start_us)
                            >= u64::from(min_s) * S
                    {
                        return self.finish(t, Reason::Target, out, proof);
                    }
                }
            }
            _ => (),
        }
        Ok(out)
    }

    fn close_segment(
        &mut self,
        t: u64,
        interrupted: bool,
        proof: impl FnOnce(&Segment) -> Option<u32>,
    ) -> Result<Segment, Error> {
        let seg = &mut self.segment;
        seg.end_us = t;
        if let Some(n) = proof(seg) {
            if n < seg.missing || n >= 1 << 30 {
                return Err(Error::Evidence);
            }
            seg.independent = true;
            seg.unknown = false;
            seg.missing = n;
        } else if seg.packets == 0 {
            seg.unknown |= t - seg.start_us >= 3 * S;
        } else {
            seg.unknown |= seg.first_us - seg.start_us >= 3 * S
                || t - seg.last_us >= 3 * S
                || seg.short_gap
                || seg.max_gap_us >= 3 * S;
        }
        seg.unknown |= interrupted;
        let a = &mut self.current;
        a.segments = seg.index;
        a.unknown |= seg.unknown;
        a.active_us = a
            .active_us
            .checked_add(t - seg.start_us)
            .ok_or(Error::Overflow)?;
        a.missing = a
            .missing
            .checked_add(u64::from(seg.missing))
            .ok_or(Error::Overflow)?;
        Ok(*seg)
    }

    fn finish(
        &mut self,
        t: u64,
        reason: Reason,
        mut out: Step,
        proof: impl FnOnce(&Segment) -> Option<u32>,
    ) -> Result<Step, Error> {
        if self.phase == Phase::Active {
            out.segment = Some(self.close_segment(
                t,
                matches!(reason, Reason::Disconnect | Reason::Interrupted),
                proof,
            )?);
        }
        let mut a = self.current;
        a.end_us = t;
        a.reason = reason;
        a.partial = a.unknown
            || a.missing != 0
            || matches!(
                reason,
                Reason::Manual | Reason::Interrupted | Reason::Disconnect
            );
        a.valid = !a.unknown
            && a.counts.packets != 0
            && a.missing <= u64::from(self.plan.lost_max)
            && !matches!(
                reason,
                Reason::Manual | Reason::Interrupted | Reason::Disconnect | Reason::Loss
            );
        if a.valid {
            self.total.add(a.counts)?;
        }
        out.attempt = Some(a);
        self.remaining = self.remaining.checked_sub(1).ok_or(Error::Space)?;
        self.current = a;
        let retry = !a.valid && self.plan.retry_invalid && a.attempt < 3;
        self.phase = match reason {
            Reason::Manual => Phase::Stopped,
            Reason::Interrupted => Phase::Interrupted,
            _ if !retry && a.result == self.plan.results => Phase::Complete,
            _ if self.remaining == 0 => Phase::JournalFull,
            _ => {
                if retry {
                    self.current.attempt += 1;
                } else {
                    self.current.result = a.result.checked_add(1).ok_or(Error::Overflow)?;
                    self.current.attempt = 1;
                }
                let due = t
                    .checked_add(u64::from(self.plan.pause_s) * S)
                    .ok_or(Error::Overflow)?;
                if reason == Reason::Disconnect {
                    Phase::Absent(due)
                } else if due == t {
                    self.open(t);
                    Phase::Active
                } else {
                    Phase::Waiting(due)
                }
            }
        };
        Ok(out)
    }

    /// Abort at the persisted watermark only, before accepting any later event.
    pub fn interrupt(&mut self) -> Result<Step, Error> {
        let mut next = *self;
        let out = Step {
            consumed: true,
            ..Step::default()
        };
        let out = match self.phase {
            Phase::Active | Phase::Paused => {
                next.finish(self.watermark, Reason::Interrupted, out, |_| None)?
            }
            Phase::Calendar | Phase::Waiting(_) | Phase::Absent(_) => {
                next.phase = Phase::Interrupted;
                out
            }
            _ => out,
        };
        *self = next;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn timed() -> Plan {
        Plan {
            stop: Stop::Duration(10),
            ..Plan::default()
        }
    }
    fn run(plan: Plan) -> Series {
        Series::new(plan, 0, None, 3000).unwrap()
    }
    fn packet(seq: u64, n: u16) -> Event {
        Event::Packet {
            seq,
            sample: Sample {
                raw: [0; 13],
                flags: 0,
                dose_msv: 0.,
                rate_usvh: 0.5,
                pulses_2s: n,
                cps: f32::from(n) / 2.,
                battery_pct: None,
                temp_c: 0,
            },
        }
    }
    fn target(min_s: u32, max_s: u32) -> Stop {
        Stop::Target {
            min_s,
            max_s,
            epsilon_x100: 5000,
        }
    }
    fn tick(s: &mut Series, t: u64) -> Attempt {
        s.step(t, Event::Timer).unwrap().attempt.unwrap()
    }

    #[test]
    fn coverage_boundary_and_clean_retry() {
        for backlog in [false, true] {
            let mut s = run(timed());
            for n in 0..5 {
                s.step(2 * n * S, packet(n + 1, 4)).unwrap();
            }
            let cut = s.step(10 * S, Event::Uncertain { backlog }).unwrap();
            assert_eq!(cut.consumed, backlog);
            let a = cut.attempt.unwrap();
            assert_eq!((a.valid, a.unknown, a.missing), (!backlog, backlog, 0));
            if backlog {
                assert_eq!(s.number(), (1, 2));
                for n in 0..5 {
                    s.step((10 + 2 * n) * S, packet(n + 6, 4)).unwrap();
                }
                assert!(tick(&mut s, 20 * S).valid);
                assert_eq!(s.total().packets, 5);
            }
        }
    }
    #[test]
    fn coverage_independent_positions_supersede_callback_uncertainty() {
        for limit in [0, 2] {
            let mut s = run(Plan {
                lost_max: limit,
                ..timed()
            });
            for n in 0..3 {
                s.step(n * 2 * S, packet(n + 1, 4)).unwrap();
            }
            s.step(7 * S, Event::Uncertain { backlog: true }).unwrap();
            let out = s.step_with(10 * S, Event::Timer, |_| Some(2)).unwrap();
            let a = out.attempt.unwrap();
            assert_eq!(
                (a.missing, a.unknown, a.valid, a.partial),
                (2, false, limit == 2, true)
            );
            assert_eq!(out.segment.unwrap().loss_word(), (1 << 30) | 2);
        }
    }
    #[test]
    fn coverage_unknown_survives_pause_and_resume() {
        let mut s = run(timed());
        s.step(S, packet(1, 0)).unwrap();
        s.step(S + 1, Event::Uncertain { backlog: false }).unwrap();
        let paused = s.step(2 * S, Event::Pause).unwrap();
        assert_eq!(paused.segment.unwrap().loss_word(), 1 << 31);
        s.step(4 * S, Event::Resume { slots: 1 }).unwrap();
        for n in 0..4 {
            s.step((4 + 2 * n) * S, packet(n + 2, 0)).unwrap();
        }
        let a = tick(&mut s, 12 * S);
        assert!(a.unknown && a.partial && !a.valid);
        assert_eq!((a.missing, a.counts.packets), (0, 5));
    }

    #[test]
    fn reservation_and_bounds() {
        let p = Plan {
            results: 1000,
            stop: Stop::Duration(MAX),
            ..timed()
        };
        assert_eq!(Series::new(p, 0, None, 2999), Err(Error::Space));
        assert_eq!(run(p).next_timer(), Ok(Some(3_600_000 * S)));
        assert_eq!(
            Plan {
                retry_invalid: false,
                ..p
            }
            .required_slots(),
            Ok(1000)
        );
        assert_eq!(
            Plan { results: 1001, ..p }.required_slots(),
            Err(Error::Plan)
        );
        assert_eq!(
            Plan {
                stop: Stop::Duration(9),
                ..p
            }
            .required_slots(),
            Err(Error::Plan)
        );
        assert_eq!(
            Plan { lost_max: 61, ..p }.required_slots(),
            Err(Error::Plan)
        );
        assert_eq!(
            [10, 100, 5000, 9].map(threshold),
            [Some(1_000_000), Some(10000), Some(4), None]
        );
    }

    #[test]
    fn boundary_and_counts() {
        let mut s = run(Plan {
            results: 2,
            ..timed()
        });
        for (i, n) in [2, 4, 6, 8, 16].into_iter().enumerate() {
            s.step(i as u64 * 2 * S, packet(i as u64, n)).unwrap();
        }
        let out = s.step(10 * S, packet(5, 4)).unwrap();
        assert!(!out.consumed);
        let a = out.attempt.unwrap();
        assert!(a.valid);
        assert_eq!((a.counts.pulses, a.counts.live_us), (36, 10 * S));
        let stats = s.total().stats().unwrap();
        assert_eq!((stats.cps, stats.sigma_cps), (3.6, 0.6));
        assert!(s.step(10 * S, packet(5, 4)).unwrap().accepted);
        assert_eq!(s.step(10 * S, packet(5, 4)), Err(Error::Order));
        assert_eq!(s.progress().unwrap().packets, 1);
    }

    #[test]
    fn minimum_and_packet_ownership() {
        for at in [0, 999_000, S] {
            let mut s = run(Plan {
                results: 2,
                stop: target(1, 10),
                ..timed()
            });
            let step = s.step(at, packet(1, 4)).unwrap();
            let a = step.attempt.unwrap_or_else(|| tick(&mut s, S));
            assert_eq!(
                (a.end_us, a.counts.live_us, a.reason),
                (S, 2 * S, Reason::Target)
            );
            assert_eq!(s.number(), (2, 1));
            assert!(s.step(at + 2 * S, packet(2, 4)).unwrap().accepted);
            assert_eq!(s.total().pulses, 8);
        }
        let mut s = run(Plan {
            results: 2,
            stop: target(1, 1),
            ..timed()
        });
        s.step(0, packet(1, 4)).unwrap();
        let out = s.step(S, packet(2, 4)).unwrap();
        assert!(!out.consumed);
        assert_eq!(out.attempt.unwrap().reason, Reason::TargetLimit);
        s.step(S, packet(2, 4)).unwrap();
        assert_eq!(tick(&mut s, 2 * S).counts.pulses, 4);
    }

    #[test]
    fn pause_reservation_and_recovery() {
        let mut s = run(Plan {
            stop: target(6, 6),
            ..timed()
        });
        for i in 0..3 {
            s.step((3 * i + 1) * S, packet(i, 4)).unwrap();
            if i < 2 {
                let seg = s
                    .step((3 * i + 2) * S, Event::Pause)
                    .unwrap()
                    .segment
                    .unwrap();
                assert_eq!(seg.index, i + 1);
                if i == 0 {
                    assert_eq!(s.step(3 * S, Event::Resume { slots: 0 }), Err(Error::Space));
                    assert_eq!(s.phase(), Phase::Paused);
                }
                s.step((3 * i + 3) * S, Event::Resume { slots: 1 }).unwrap();
            }
        }
        let a = tick(&mut s, 8 * S);
        assert_eq!(
            (a.active_us, a.end_us, a.counts.live_us, a.segments),
            (6 * S, 8 * S, 6 * S, 3)
        );
        assert!(a.valid && a.paused && !a.partial);
        assert_eq!(a.reason, Reason::TargetLimit);
        let mut s = run(timed());
        s.step(S, packet(1, 4)).unwrap();
        let a = s.interrupt().unwrap().attempt.unwrap();
        assert!(a.unknown && !a.valid && a.end_us == S && a.reason == Reason::Interrupted);
        assert!(s.interrupt().unwrap().attempt.is_none());
    }

    #[test]
    fn unknown_tail_and_independent_tally() {
        for (last, valid) in [(7 * S, false), (7 * S + 1, true)] {
            let mut s = run(timed());
            for t in [S, 3 * S, 5 * S, last] {
                s.step(t, packet(t, 0)).unwrap();
            }
            let a = tick(&mut s, 10 * S);
            assert_eq!(a.valid, valid);
            assert_eq!(a.counts.stats().unwrap().epsilon_pct, None);
        }
        let mut s = run(timed());
        for t in [0, 2 * S, 4 * S] {
            s.step(t, packet(t, 2)).unwrap();
        }
        let mut unproven = s;
        assert!(!tick(&mut unproven, 10 * S).valid);
        let out = s.step_with(10 * S, Event::Timer, |_| Some(2)).unwrap();
        let a = out.attempt.unwrap();
        assert!(a.valid && a.partial && !a.unknown);
        assert_eq!(out.segment.unwrap().loss_word(), (1 << 30) | 2);
    }

    #[test]
    fn empty_retry_and_source_wait() {
        let mut s = run(Plan {
            stop: target(1, 1),
            results: 2,
            ..timed()
        });
        for i in 1..=3 {
            let a = tick(&mut s, i * S);
            assert_eq!((a.result, a.attempt), (1, i as u32));
            assert!(!a.valid && a.counts.stats().is_none());
        }
        assert_eq!(s.number(), (2, 1));
        s.step(3 * S, Event::Disconnect).unwrap();
        assert!(s.step(100 * S, Event::Timer).unwrap().attempt.is_none());
        assert_eq!(s.number(), (2, 2));
        s.step(101 * S, packet(1, 0)).unwrap();
        let a = tick(&mut s, 102 * S);
        assert!(a.valid && a.reason == Reason::Limit);
        assert_eq!(s.total().stats().unwrap().sigma_cps, 0.5);
        assert_eq!(s.phase(), Phase::Complete);
    }

    #[test]
    fn starts_stop_and_capacity() {
        let p = Plan {
            start: Start::Calendar(10),
            ..timed()
        };
        assert_eq!(Series::new(p, 0, None, 3), Err(Error::TimeNotSynced));
        let mut s = Series::new(p, 0, Some(0), 3).unwrap();
        for (t, utc) in [(S, 11), (2 * S, 0), (3 * S, 15)] {
            s.step(t, Event::Clock(utc)).unwrap();
        }
        assert_eq!(s.next_timer(), Ok(Some(11 * S)));
        let a = s.step(11 * S, Event::Stop).unwrap().attempt.unwrap();
        assert!(a.partial && a.reason == Reason::Manual && !a.valid);
        assert!(s.step(11 * S, Event::Stop).unwrap().attempt.is_none());
        assert_eq!(s.phase(), Phase::Stopped);
        let mut s = Series::new(
            Plan {
                start: Start::Delay(1),
                results: 0,
                ..timed()
            },
            0,
            None,
            1,
        )
        .unwrap();
        assert!(!s.step(S - 1, packet(1, 4)).unwrap().accepted);
        s.step(S, packet(2, 4)).unwrap();
        assert_eq!(tick(&mut s, 11 * S).start_us, S);
        assert_eq!(s.phase(), Phase::JournalFull);
    }

    #[test]
    fn history_internal_gaps() {
        for (second, short) in [(1_500_000, false), (S, true)] {
            let mut s = run(Plan {
                start: Start::History { end_us: 8 * S },
                stop: Stop::HistoryEnd,
                retry_invalid: false,
                ..timed()
            });
            for t in [500_000, second, second + 2 * S, 5 * S, 7_500_000] {
                s.step(t, packet(t, 1)).unwrap();
            }
            let out = s.step(8 * S, Event::Timer).unwrap();
            assert_eq!(
                out.segment.unwrap().gap_word(),
                2_500_000 | ((short as u64) << 63)
            );
            assert_eq!(out.attempt.unwrap().valid, !short);
        }
    }
}
