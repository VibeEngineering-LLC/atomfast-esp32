//! K33. Observer policy only. A restart candidate is never a command to reset.
//! Each owner advances its own counter after useful work or a successful
//! readiness check when idle. A timer firing is not proof of readiness.
const SECOND: u64 = 1_000_000;
pub(crate) const LOCAL: u64 = 10 * SECOND;
const GLOBAL: u64 = 30 * SECOND;
const COOLDOWN: u64 = 600 * SECOND;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    Acquisition,
    Storage,
    Control,
}
impl Unit {
    pub const ALL: [Self; 3] = [Self::Acquisition, Self::Storage, Self::Control];
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Ready,
    Waiting,
    Recovering,
    Failed,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Prior {
    /// No trustworthy prior restart record or elapsed time.
    Unknown,
    /// Boot-relative monotonic observations only. A previous emergency
    /// restart cannot be more recent than the beginning of this boot.
    BootClock,
    /// The caller has ruled out a recent emergency restart.
    Clear,
    /// Verified microseconds since the last emergency restart at initialization.
    Ago(u64),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Continue,
    Diagnostics,
    RestartCandidate,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ticket {
    pub unit: Unit,
    boot: u64,
    issued: u64,
}
/// Observation times only. No inferred physical cause or reboot permission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outage {
    Detected {
        last: [u64; 3],
        failed: [bool; 3],
    },
    /// All three advanced in a single observation interval.
    Resumed {
        since: u64,
    },
    /// Missing samples make a duration or recovery claim unsafe.
    Interrupted {
        since: u64,
    },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Inhibit {
    FlashBusy,
    BootWindow,
    Repeated,
    Unverified,
}
pub struct Report {
    /// Active scope and first continuous observation, in boot microseconds.
    pub operation: Option<(Activity, u64)>,
    pub inhibit: Option<Inhibit>,
    pub outage: Option<Outage>,
    pub local: [Option<Ticket>; 3],
    /// Last progress and first observed return, in boot microseconds.
    pub recovered: [Option<(u64, u64)>; 3],
    pub gap: bool,
    pub decision: Decision,
}
#[derive(Clone, Copy)]
struct Watch {
    counter: u32,
    last: u64,
    phase: Phase,
    ticket: Option<Ticket>,
}
impl Watch {
    fn new(counter: u32, last: u64) -> Self {
        Self {
            counter,
            last,
            phase: Phase::Ready,
            ticket: None,
        }
    }
}
pub struct Monitor {
    boot: u64,
    start: u64,
    sampled: u64,
    prior: Prior,
    watches: [Watch; 3],
    diagnostic: bool,
    #[cfg(any(test, target_os = "espidf"))]
    operation: Option<(Activity, u64)>,
    observed: [bool; 3],
    progress_floor: u64,
    last_stall: Option<u64>,
    inhibit: Option<Inhibit>,
    outage: Option<u64>,
}
impl Monitor {
    pub fn new(boot: u64, now: u64, counters: [u32; 3], prior: Prior) -> Self {
        Self {
            boot,
            start: now,
            sampled: now,
            prior,
            watches: counters.map(|counter| Watch::new(counter, now)),
            diagnostic: false,
            #[cfg(any(test, target_os = "espidf"))]
            operation: None,
            observed: [false; 3],
            progress_floor: now,
            last_stall: None,
            inhibit: None,
            outage: None,
        }
    }
    pub fn phase(&self, unit: Unit) -> Phase {
        self.watches[unit as usize].phase
    }
    /// A failure applies once, only to the exact pending recovery.
    pub fn failed(&mut self, job: Ticket) -> bool {
        let w = &mut self.watches[job.unit as usize];
        if w.ticket != Some(job) {
            return false;
        }
        w.ticket = None;
        w.phase = Phase::Failed;
        true
    }
    /// Single observer. Read owner state and generation together. Only a
    /// real SDK rejection may fail a ticket, never a skipped operation.
    pub fn observe(&mut self, now: u64, p: &Progress) -> Option<Report> {
        let mut counters = p.snapshot();
        let i = Unit::Acquisition as usize;
        let raw = p.0[i].load(Relaxed);
        counters[i] = raw & !STATE;
        if raw & STATE == REJECTED && counters[i] == self.watches[i].counter {
            if let Some(ticket) = self.watches[i].ticket {
                self.failed(ticket);
            }
        }
        let r = self.sample(now, counters)?;
        if r.gap {
            p.cancel_request();
        } else if r.local[i].is_some() {
            p.request_acquisition(counters[i]);
        }
        Some(r)
    }
    #[cfg(target_os = "espidf")]
    pub fn observe_board(&mut self, now: u64) -> Option<Report> {
        self.observe_owner(now, &PROGRESS, &LOCATION)
    }
    #[cfg(any(test, target_os = "espidf"))]
    fn observe_owner(&mut self, now: u64, p: &Progress, location: &Location) -> Option<Report> {
        let mut report = self.observe(now, p)?;
        // Consume the edge only once for an accepted observation. Equal
        // activity names do not prove that a single call remained in flight.
        let (activity, changed) = location.sample();
        if report.gap || changed || self.operation.is_none_or(|(old, _)| old != activity) {
            self.operation = Some((activity, now));
        }
        report.operation = self.operation;
        // This is a veto only. A snapshot cannot grant permission to reset
        // or exclude a later flash transaction by the sole journal owner.
        if matches!(
            activity,
            Activity::Read | Activity::Program | Activity::Erase
        ) && (matches!(report.outage, Some(Outage::Detected { .. }))
            || report.decision == Decision::RestartCandidate)
        {
            self.diagnostic = true;
            self.inhibit.get_or_insert(Inhibit::FlashBusy);
            report.inhibit = self.inhibit;
            report.decision = Decision::Diagnostics;
        }
        Some(report)
    }
    /// One observation per monotonic second. Never synthesize missing samples.
    pub fn sample(&mut self, now: u64, counters: [u32; 3]) -> Option<Report> {
        let elapsed = now.checked_sub(self.start)? / SECOND;
        let previous = (self.sampled - self.start) / SECOND;
        if elapsed <= previous {
            return None;
        }
        let previous_at = self.sampled;
        self.sampled = now;
        let gap = elapsed - previous > 1;
        let mut out = Report {
            operation: None,
            inhibit: self.inhibit,
            outage: None,
            local: [None; 3],
            recovered: [None; 3],
            gap,
            decision: Decision::Continue,
        };
        for (i, w) in self.watches.iter_mut().enumerate() {
            if gap || w.counter != counters[i] {
                self.observed[i] = !gap;
                // A changed counter places the last progress somewhere
                // between observations. Use the earlier bound for cooldown.
                if !gap {
                    self.progress_floor = previous_at;
                }
                if !gap && matches!(w.phase, Phase::Recovering | Phase::Failed) {
                    out.recovered[i] = Some((w.last, now));
                }
                *w = Watch::new(counters[i], now);
                continue;
            }
            if matches!(w.phase, Phase::Ready | Phase::Waiting) {
                if now - w.last >= LOCAL {
                    let job = Ticket {
                        unit: Unit::ALL[i],
                        boot: self.boot,
                        issued: now,
                    };
                    w.phase = Phase::Recovering;
                    w.ticket = Some(job);
                    out.local[i] = Some(job);
                } else {
                    w.phase = Phase::Waiting
                }
            }
        }
        if let Some(since) = self.outage {
            if gap {
                self.outage = None;
                out.outage = Some(Outage::Interrupted { since });
            } else if self.watches.iter().all(|w| w.last == now) {
                self.outage = None;
                out.outage = Some(Outage::Resumed { since });
            }
        } else if self.watches.iter().all(|w| now - w.last >= GLOBAL) {
            let last = self.watches.map(|w| w.last);
            self.outage = last.into_iter().max();
            out.outage = Some(Outage::Detected {
                last,
                failed: self.watches.map(|w| w.phase == Phase::Failed),
            });
        }
        // Check the onset, not the later decision time. Even if the driver
        // never returns, the observer can keep diagnostics available. A gap
        // resets evidence of readiness but cannot clear the boot latch.
        if self.prior == Prior::BootClock
            && !self.diagnostic
            && self.watches.iter().all(|w| now - w.last >= GLOBAL)
        {
            let since = self.watches.iter().map(|w| w.last).max().unwrap_or(now);
            if self.last_stall != Some(since) {
                self.inhibit = if since <= COOLDOWN {
                    Some(Inhibit::BootWindow)
                } else if self.boot == 0 || !self.observed.iter().all(|v| *v) {
                    Some(Inhibit::Unverified)
                } else if self.progress_floor <= COOLDOWN {
                    Some(Inhibit::BootWindow)
                } else if self
                    .last_stall
                    .is_some_and(|old| self.progress_floor.saturating_sub(old) <= COOLDOWN)
                {
                    Some(Inhibit::Repeated)
                } else {
                    None
                };
                self.last_stall = Some(since);
                self.diagnostic = self.inhibit.is_some();
                out.inhibit = self.inhibit;
            }
        }
        if self.diagnostic {
            out.decision = Decision::Diagnostics;
        } else if self
            .watches
            .iter()
            .all(|w| w.phase == Phase::Failed && now - w.last >= GLOBAL)
        {
            // Latch before returning. If the caller cannot persist the evidence
            // or hand off the restart, never issue another candidate this boot.
            self.diagnostic = true;
            let clear = match self.prior {
                Prior::Unknown => false,
                Prior::BootClock => {
                    self.inhibit.is_none() && self.last_stall.is_some_and(|t| t > COOLDOWN)
                }
                Prior::Clear => true,
                Prior::Ago(us) => us.saturating_add(now - self.start) > COOLDOWN,
            };
            out.decision = if clear && self.boot != 0 {
                Decision::RestartCandidate
            } else {
                Decision::Diagnostics
            };
        }
        Some(out)
    }
}

/// Independent liveness counters, not a publication barrier for owner data.
#[derive(Default)]
pub struct Progress([core::sync::atomic::AtomicU32; 3]);
use core::sync::atomic::Ordering::Relaxed;
// Upper three bits belong to the recovery attempt for this generation.
const REQUEST: u32 = 1 << 29;
const RUNNING: u32 = 2 << 29;
const REJECTED: u32 = 3 << 29;
const SUBMITTED: u32 = 4 << 29;
const SKIPPED: u32 = 5 << 29;
const STATE: u32 = 7 << 29;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dispatch {
    Skipped,
    Submitted,
    Rejected,
}
impl Progress {
    pub const fn new() -> Self {
        Self([const { core::sync::atomic::AtomicU32::new(0) }; 3])
    }
    pub fn advance(&self, unit: Unit) {
        let n = &self.0[unit as usize];
        if unit == Unit::Acquisition {
            // Completion and cancellation must be one atomic operation.
            let mut old = n.load(Relaxed);
            loop {
                match n.compare_exchange_weak(old, old.wrapping_add(1) & !STATE, Relaxed, Relaxed) {
                    Ok(_) => break,
                    Err(actual) => old = actual,
                }
            }
        } else {
            n.fetch_add(1, Relaxed);
        }
    }
    pub fn snapshot(&self) -> [u32; 3] {
        let mut counts = self.0.each_ref().map(|n| n.load(Relaxed));
        counts[Unit::Acquisition as usize] &= !STATE;
        counts
    }
    /// Sole observer. Discard a ticket if the owner has already advanced.
    pub fn request_acquisition(&self, observed: u32) -> bool {
        observed & STATE == 0
            && self.0[Unit::Acquisition as usize]
                .compare_exchange(observed, observed | REQUEST, Relaxed, Relaxed)
                .is_ok()
    }
    pub fn cancel_request(&self) {
        self.0[Unit::Acquisition as usize].fetch_and(!STATE, Relaxed);
    }
    fn transition(&self, from: u32, to: u32) -> bool {
        let n = &self.0[Unit::Acquisition as usize];
        let old = n.load(Relaxed);
        old & STATE == from
            && n.compare_exchange(old, (old & !STATE) | to, Relaxed, Relaxed)
                .is_ok()
    }
    /// Only the serial radio owner can take or finish an attempt. After
    /// cancellation a new request cannot enter RUNNING until that owner returns.
    pub fn take_busy_request(&self) -> bool {
        self.transition(REQUEST, RUNNING)
    }
    pub fn finish_busy(&self, outcome: Dispatch) -> bool {
        self.transition(
            RUNNING,
            match outcome {
                Dispatch::Skipped => SKIPPED,
                Dispatch::Submitted => SUBMITTED,
                Dispatch::Rejected => REJECTED,
            },
        )
    }
}
#[cfg(target_os = "espidf")]
pub static PROGRESS: Progress = Progress::new();

/// Instantaneous single-owner location, never evidence of progress or cause.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Activity {
    BetweenTurns,
    Clock,
    Local,
    Ble,
    Wifi,
    Delivery,
    Http,
    Read,
    Erase,
    Program,
}
#[cfg(any(test, target_os = "espidf"))]
mod location {
    use super::{Activity, Relaxed};
    use core::sync::atomic::AtomicU32;
    const CHANGED: u32 = 1 << 31;
    pub(crate) struct Location(AtomicU32);
    impl Location {
        pub(crate) const fn new() -> Self {
            Self(AtomicU32::new(Activity::BetweenTurns as u32))
        }
        #[cfg(test)]
        pub(crate) fn current(&self) -> Activity {
            Self::decode(self.0.load(Relaxed))
        }
        // The observer clears only the edge bit. Entry and exit both set it
        // in the same atomic write as the new scope, including nested calls.
        pub(crate) fn sample(&self) -> (Activity, bool) {
            let state = self.0.fetch_and(!CHANGED, Relaxed);
            (Self::decode(state), state & CHANGED != 0)
        }
        fn decode(state: u32) -> Activity {
            use Activity::*;
            [
                BetweenTurns,
                Clock,
                Local,
                Ble,
                Wifi,
                Delivery,
                Http,
                Read,
                Erase,
                Program,
            ]
            .get((state & !CHANGED) as usize)
            .copied()
            .unwrap_or(BetweenTurns)
        }
        // Only the board owner changes the scope.
        pub(crate) fn enter(&self, op: Activity) -> Scope<'_> {
            Scope(self, self.0.swap(op as u32 | CHANGED, Relaxed) & !CHANGED)
        }
    }
    #[must_use]
    pub(crate) struct Scope<'a>(&'a Location, u32);
    impl Drop for Scope<'_> {
        fn drop(&mut self) {
            self.0 .0.store(self.1 | CHANGED, Relaxed)
        }
    }
}
#[cfg(any(test, target_os = "espidf"))]
use location::Location;
#[cfg(target_os = "espidf")]
pub(crate) static LOCATION: Location = Location::new();

#[cfg(test)]
mod tests {
    use super::{Activity, Location};
    #[test]
    fn unchanged_scope_is_distinct_from_reentry_and_nested_io() {
        let place = Location::new();
        let _outer = place.enter(Activity::Http);
        assert_eq!(place.sample(), (Activity::Http, true));
        assert_eq!(place.sample(), (Activity::Http, false));
        {
            let _write = place.enter(Activity::Program);
        }
        assert_eq!(place.sample(), (Activity::Http, true));
        drop(_outer);
        let _outer = place.enter(Activity::Http);
        assert_eq!(place.sample(), (Activity::Http, true));
    }
    #[test]
    fn board_never_offers_restart_during_flash_or_with_missing_observations() {
        use super::{Decision, Inhibit, Monitor, Prior, Progress, Unit, SECOND};
        for activity in [Activity::Read, Activity::Program, Activity::Erase] {
            let place = Location::new();
            let counters = Progress::new();
            let mut m = Monitor::new(3, 701 * SECOND, counters.snapshot(), Prior::BootClock);
            for unit in Unit::ALL {
                counters.advance(unit);
            }
            let _io = place.enter(activity);
            for t in 702..=732 {
                let r = m.observe_owner(t * SECOND, &counters, &place).unwrap();
                for job in r.local.into_iter().flatten() {
                    assert!(m.failed(job));
                }
                if t == 732 {
                    assert_eq!(r.decision, Decision::Diagnostics);
                    assert_eq!(r.inhibit, Some(Inhibit::FlashBusy));
                    assert_eq!(r.operation, Some((activity, 702 * SECOND)));
                }
            }
            drop(_io);
            assert_eq!(
                m.observe_owner(733 * SECOND, &counters, &place)
                    .unwrap()
                    .decision,
                Decision::Diagnostics
            );
        }
    }
    #[test]
    fn board_samples_do_not_consume_edges_early_or_span_gaps() {
        use super::{Monitor, Prior, Progress, SECOND};
        let place = Location::new();
        let p = Progress::new();
        let mut m = Monitor::new(3, 0, p.snapshot(), Prior::BootClock);
        let _ble = place.enter(Activity::Ble);
        for t in 1..=9 {
            assert_eq!(
                m.observe_owner(t * SECOND, &p, &place).unwrap().operation,
                Some((Activity::Ble, SECOND))
            );
        }
        {
            let _nested = place.enter(Activity::Read);
        }
        assert!(m.observe_owner(9 * SECOND + 1, &p, &place).is_none());
        assert_eq!(
            m.observe_owner(10 * SECOND, &p, &place).unwrap().operation,
            Some((Activity::Ble, 10 * SECOND))
        );
        let gap = m.observe_owner(32 * SECOND, &p, &place).unwrap();
        assert!(gap.gap);
        assert_eq!(gap.operation, Some((Activity::Ble, 32 * SECOND)));
        assert!(gap.outage.is_none());
    }
    #[test]
    fn owner_location_restores_outer_operation_on_error_without_progress() {
        let place = Location::new();
        assert_eq!(place.current(), Activity::BetweenTurns);
        let outer = place.enter(Activity::Http);
        let fail = || -> Result<(), ()> {
            let _flash = place.enter(Activity::Program);
            assert_eq!(place.current(), Activity::Program);
            Err(())?;
            Ok(())
        };
        assert_eq!(fail(), Err(()));
        assert_eq!(place.current(), Activity::Http);
        drop(outer);
        assert_eq!(place.current(), Activity::BetweenTurns);
    }
}
