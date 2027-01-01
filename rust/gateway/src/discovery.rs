//! Exclusive scan/open scheduling. The caller must authenticate UI actions.
//! Scan tokens are scoped to an explicit search and never grant a connection.
mod commands;
use crate::{
    ble::plus2,
    candidates::Candidates,
    gatt::Peer,
    media::{Flash, Media},
    radio_task::{self, Driver, Task},
    settings,
};
use atomfast_core::afm::Page;
pub use commands::{Context, Reply};
const SECOND: u64 = 1_000_000;
const DURATION: u64 = plus2::DISCOVERY_MS as u64 * 1000;
const CHOOSE: u64 = 180 * SECOND;
const DEADLINE: u64 = 3 * SECOND;
pub struct Packet {
    pub peer: Peer,
    pub rssi: i8,
    pub bytes: [u8; 62],
    pub adv: u8,
    pub response: u8,
}
pub enum Event {
    Configured(bool),
    Started(bool),
    Found(Packet),
    Ended,
    Stopped(bool),
    Lost,
    Fault,
}
pub struct Input {
    pub epoch: u32,
    pub at: u64,
    pub event: Event,
}
pub trait Scanner {
    fn telemetry(&mut self) {}
    fn configure(&mut self, epoch: u32) -> bool;
    fn start(&mut self) -> bool;
    fn stop(&mut self) -> bool;
    fn next(&mut self) -> Option<Input>;
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Idle,
    Configuring,
    Starting,
    Scanning,
    Stopping,
    List,
    Fault,
    Forgetting,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Busy,
    Stale,
    NoCandidate,
    Driver,
    Timeout,
    Clock,
    Exhausted,
}
#[derive(Debug, PartialEq)]
#[must_use]
pub enum Step {
    Forget,
    Scan(Phase),
    Radio(radio_task::Action),
}
#[derive(Debug, PartialEq)]
pub enum Failure<E> {
    Scan(Error),
    Radio(radio_task::Error<E>),
}
enum Switch {
    Rescan,
    Forget,
    Probe(Peer),
}
enum AfterStop {
    Probe(Peer),
    Forget,
}
pub struct Gateway<D, S> {
    task: Task<D>,
    scan: S,
    phase: Phase,
    epoch: u32,
    list: Candidates,
    now: u64,
    since: u64,
    last_stop: u64,
    tries: u8,
    cancel: bool,
    incomplete: bool,
    after_stop: Option<AfterStop>,
    switching: Option<Switch>,
    cooldown: u128,
}
impl<D: Driver, S: Scanner> Gateway<D, S> {
    pub fn new(task: Task<D>, scan: S) -> Self {
        Self {
            task,
            scan,
            phase: Phase::Idle,
            epoch: 0,
            list: Candidates::default(),
            now: 0,
            since: 0,
            last_stop: 0,
            tries: 0,
            cancel: false,
            incomplete: false,
            after_stop: None,
            switching: None,
            cooldown: 0,
        }
    }
    pub fn phase(&self) -> Phase {
        self.phase
    }
    pub fn candidates(&self) -> Option<(u32, &Candidates, bool)> {
        matches!(self.phase, Phase::Scanning | Phase::Stopping | Phase::List).then_some((
            self.epoch,
            &self.list,
            self.incomplete,
        ))
    }
    pub(crate) fn snapshot(&self, now: u64) -> Option<crate::http::Ble> {
        (now >= self.now).then(|| self.task.snapshot(now))
    }
    pub fn radio(&mut self) -> Option<&mut Task<D>> {
        (self.phase == Phase::Idle).then_some(&mut self.task)
    }
    fn clock(&mut self, now: u64) -> Result<(), Error> {
        if now < self.now {
            return Err(Error::Clock);
        }
        self.now = now;
        Ok(())
    }
    fn enter(&mut self, p: Phase) {
        self.phase = p;
        self.since = self.now;
    }
    fn fault<T>(&mut self, e: Error) -> Result<T, Error> {
        self.enter(Phase::Fault);
        Err(e)
    }
    pub fn begin(&mut self, now: u64) -> Result<u32, Error> {
        self.clock(now)?;
        if !matches!(self.phase, Phase::Idle | Phase::List) || !self.task.scan_allowed() {
            return Err(Error::Busy);
        }
        self.epoch = self
            .epoch
            .checked_add(1)
            .filter(|v| *v <= i32::MAX as u32)
            .ok_or(Error::Exhausted)?;
        self.list = Candidates::default();
        self.cancel = false;
        self.incomplete = false;
        self.enter(Phase::Configuring);
        if !self.scan.configure(self.epoch) {
            return self.fault(Error::Driver);
        }
        Ok(self.epoch)
    }
    fn stop(&mut self) {
        self.enter(Phase::Stopping);
        self.tries = 1;
        self.last_stop = self.now;
        let _ = self.scan.stop();
    }
    pub fn cancel(&mut self, epoch: u32, now: u64) -> Result<(), Error> {
        self.clock(now)?;
        if self.after_stop.is_some()
            || epoch != self.epoch
            || matches!(self.phase, Phase::Fault | Phase::Idle | Phase::Forgetting)
        {
            return Err(Error::Stale);
        }
        self.cancel = true;
        self.list = Candidates::default();
        match self.phase {
            Phase::Scanning => self.stop(),
            Phase::List => self.enter(Phase::Idle),
            _ => {}
        }
        Ok(())
    }
    pub fn render_candidates(&self, now: u64, dst: &mut [u8]) -> Option<usize> {
        use crate::candidates_json::{render, Snapshot};
        if now < self.now {
            return None;
        }
        let (radio, connected, lost_s) = self.task.status(now);
        let state = match self.phase {
            Phase::Idle => radio,
            Phase::Forgetting => "forgetting",
            Phase::Fault => return None,
            Phase::Stopping => "stopping",
            Phase::List => "list",
            _ => "scan",
        };
        render(
            &Snapshot {
                state,
                epoch: self.epoch,
                now_us: now,
                elapsed_ms: (now.saturating_sub(self.since) / 1000).min(u32::MAX as u64) as u32,
                target: self.task.committed_peer(),
                connected,
                lost_s,
                list: if self.phase == Phase::Idle {
                    Some(&self.list)
                } else {
                    self.candidates().map(|v| v.1)
                },
                error: None,
                note: if self.switching.is_some() {
                    Some("deferred")
                } else {
                    self.incomplete.then_some("incomplete")
                },
            },
            dst,
        )
    }
    /// Authenticated, authorized selection requests only. Opening a link
    /// never grants permission to publish a sample or replace the binding.
    pub fn choose(&mut self, now: u64, epoch: u32, token: u8) -> Result<(), Error> {
        self.clock(now)?;
        if self.phase != Phase::List || epoch != self.epoch || now - self.since >= CHOOSE {
            return Err(Error::Stale);
        }
        let peer = self.list.peer(token).ok_or(Error::NoCandidate)?;
        self.task.probe(peer).map_err(|_| Error::Busy)?;
        self.enter(Phase::Idle);
        Ok(())
    }
    /// For blank media supply the exact initial record with zero BLE prefix.
    /// Otherwise provide scratch space for the complete verified record.
    pub fn confirm<F: Flash>(
        &mut self,
        ticket: u64,
        expected: u64,
        m: &mut Media<F>,
        bytes: &mut [u8],
        p: &mut Page,
    ) -> Result<settings::Active, settings::Error<F::Error>> {
        use crate::selection_record::{self, SIZE};
        let (w, peer) = self
            .task
            .confirmed(ticket)
            .ok_or(settings::Error::Conflict)?;
        let len = match settings::load(m, p, Some(bytes))? {
            Some(v)
                if v.generation == expected
                    && v.selection == self.task.selection()
                    && v.peer == self.task.committed_peer() =>
            {
                v.len
            }
            None if expected == 0
                && self.task.selection().revision == 0
                && self.task.selection().device.is_none()
                && (SIZE..=settings::CAPACITY).contains(&bytes.len())
                && bytes[..SIZE] == [0; SIZE] =>
            {
                bytes.len()
            }
            _ => return Err(settings::Error::Conflict),
        };
        let bytes = &mut bytes[..len];
        if !selection_record::encode(bytes, w.candidate(), Some(peer)) {
            return Err(settings::Error::Invalid);
        }
        if let Ok(active) = settings::commit(m, expected, bytes, p) {
            if self.task.activate(w).is_ok() {
                return Ok(active);
            }
        }
        self.task.stop_for_recovery();
        self.enter(Phase::Fault);
        Err(settings::Error::Uncertain)
    }
    fn done(&mut self) -> Result<(), Error> {
        self.cooldown = u128::from(self.now) + u128::from(DEADLINE);
        match self.after_stop.take() {
            Some(AfterStop::Probe(peer)) => {
                if self.task.probe(peer).is_err() {
                    return self.fault(Error::Driver);
                }
                self.enter(Phase::Idle);
                return Ok(());
            }
            Some(AfterStop::Forget) => {
                self.enter(Phase::Forgetting);
                return Ok(());
            }
            None => {}
        }
        self.enter(if self.cancel {
            Phase::Idle
        } else {
            Phase::List
        });
        Ok(())
    }
    fn advance(&mut self) -> Result<(), Error> {
        if self.phase == Phase::Fault {
            return Err(Error::Driver);
        }
        if self.phase == Phase::List {
            if self.now - self.since >= CHOOSE {
                self.list = Candidates::default();
                self.enter(Phase::Idle);
            }
            return Ok(());
        }
        // Bound work per turn, even in a dense advertising environment.
        for _ in 0..32 {
            let Some(input) = self.scan.next() else { break };
            if input.epoch != self.epoch {
                continue;
            }
            match (self.phase, input.event) {
                (_, Event::Fault) => return self.fault(Error::Driver),
                (_, Event::Lost) => self.incomplete = true,
                (Phase::Configuring, Event::Configured(ok)) => {
                    if !ok {
                        return self.fault(Error::Driver);
                    }
                    if self.cancel {
                        self.done()?;
                        return Ok(());
                    }
                    self.enter(Phase::Starting);
                    if !self.scan.start() {
                        return self.fault(Error::Driver);
                    }
                }
                (Phase::Starting, Event::Started(ok)) => {
                    if !ok {
                        return self.fault(Error::Driver);
                    }
                    self.phase = Phase::Scanning;
                    self.since = input.at;
                    if self.cancel {
                        self.stop();
                    }
                }
                (Phase::Scanning, Event::Found(v)) => {
                    if input.at < self.since || input.at - self.since >= DURATION {
                        continue;
                    }
                    let (n, r) = (v.adv as usize, v.response as usize);
                    if n <= 31 && r <= 31 {
                        self.list.observe(
                            v.peer,
                            v.rssi,
                            input.at,
                            &v.bytes[..n],
                            &v.bytes[n..n + r],
                        );
                    } else {
                        self.incomplete = true;
                    }
                }
                (Phase::Scanning | Phase::Stopping, Event::Ended)
                | (Phase::Stopping, Event::Stopped(true)) => {
                    self.done()?;
                    return Ok(());
                }
                _ => {}
            }
        }
        let age = self.now.saturating_sub(self.since);
        match self.phase {
            Phase::Configuring | Phase::Starting | Phase::Stopping if age >= DEADLINE => {
                return self.fault(Error::Timeout)
            }
            Phase::Scanning if age >= DURATION => self.stop(),
            Phase::Stopping if self.tries < 3 && self.now - self.last_stop >= SECOND => {
                self.tries += 1;
                self.last_stop = self.now;
                let _ = self.scan.stop();
            }
            _ => {}
        }
        Ok(())
    }
    pub fn poll(&mut self, now: u64) -> Result<Step, Failure<D::Error>> {
        self.clock(now).map_err(Failure::Scan)?;
        self.scan.telemetry();
        if self.phase == Phase::Forgetting {
            return Ok(Step::Forget);
        }
        if self.phase == Phase::Idle {
            let action = self.task.poll(now).map_err(Failure::Radio)?;
            if action == radio_task::Action::Released {
                match self.switching.take() {
                    Some(Switch::Rescan) => {
                        self.begin(now).map_err(Failure::Scan)?;
                    }
                    Some(Switch::Forget) => self.enter(Phase::Forgetting),
                    Some(Switch::Probe(peer)) => self.task.probe(peer).map_err(Failure::Radio)?,
                    None => {}
                }
            }
            return Ok(Step::Radio(action));
        }
        self.advance().map_err(Failure::Scan)?;
        Ok(Step::Scan(self.phase))
    }
}
