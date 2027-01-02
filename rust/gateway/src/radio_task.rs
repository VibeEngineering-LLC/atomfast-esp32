//! Single owner for the committed selection, GATT driver and journal handoff.
//! Run one non-blocking step per scheduler turn. Never infer a durable entry
//! from receipt of a radio packet or from a failed storage call.
use crate::supervisor::Dispatch;
use crate::{
    ble::Receiver,
    config::{self, BleConfig, Selection, Write},
    gatt::{Client, Peer, RetryTimer},
};
use atomfast_core::{
    decoder::Session,
    ledger::{Reading, Update, STALE_US},
};

pub enum Signal {
    Idle,
    Busy,
    Progress,
    Subscribed,
    Power(u32),
    Update(Update, u64),
    Gap {
        at_us: u64,
        callbacks: u32,
        saturated: bool,
        control_lost: bool,
    },
    Released(Option<RetryTimer>),
}
pub trait Driver {
    #[cfg(feature = "f1")]
    fn take_observation(&mut self) -> u64 {
        0
    }
    type Error;
    fn start(
        &mut self,
        rx: &Receiver,
        s: Session,
        peer: Peer,
        client: Client,
    ) -> Result<(), Self::Error>;
    /// Request closure of exactly this session. False while no connection
    /// handle exists or unregister is underway. Only Released permits reuse.
    fn close(&mut self, session: Session) -> Result<bool, Self::Error>;
    /// Graceful disconnect only. Keep queued notifications deliverable.
    fn recover(&mut self, _session: Session) -> Dispatch {
        Dispatch::Skipped
    }
    /// Released requires completed unregister and a drained queue.
    fn poll(&mut self, rx: &mut Receiver) -> Result<Signal, Self::Error>;
}
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Record {
    Update(Update),
    Overflow {
        callbacks: u32,
        saturated: bool,
        control_lost: bool,
    },
}
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pending {
    #[cfg(feature = "f1")]
    pub observed: u64,
    /// Local handoff number, never the persisted series sequence.
    pub ticket: u64,
    pub at_us: u64,
    pub session: Session,
    pub record: Record,
}
#[derive(Debug, Clone, Copy, PartialEq)]
#[must_use]
pub enum Action {
    Unselected,
    Started(Session),
    WaitUntil(u128),
    Idle,
    Busy,
    Progress,
    Subscribed,
    Power(u32),
    Confirm(u64),
    Persist(Pending),
    Released,
}
#[derive(Debug, PartialEq)]
pub enum Error<E> {
    Binding,
    Config(config::Error),
    Driver(E),
    Stopped,
    Exhausted,
    CloseTimeout,
    Unexpected,
}
struct Trial {
    write: Write,
    peer: Peer,
    rx: Receiver,
}
struct Closing {
    attempts: u8,
    due: u128,
}
pub struct Task<D> {
    closing: Option<Closing>,
    trial: Option<Trial>,
    subscribed: bool,
    lost: Option<u64>,
    driver: D,
    config: BleConfig,
    peer: Option<Peer>,
    candidate: Option<(Write, Option<Peer>)>,
    live: Option<Session>,
    retry: Option<RetryTimer>,
    empty_releases:u8,
    had_reading:bool,
    skip_interval:bool,
    pending: Option<Pending>,
    // The receiver clears its session on disconnect. Keep the last durable
    // time boundary separately until the selection actually changes.
    boundary: Option<Reading>,
    reported: bool,
    received: u64,
    rejected: u64,
    ticket: u64,
    busy: bool,
    stopped: bool,
}
fn valid(peer: Option<Peer>) -> bool {
    peer.is_none_or(|p| p.address_type <= 3)
}
impl<D: Driver> Task<D> {
    pub fn restore(
        driver: D,
        selection: Selection,
        peer: Option<Peer>,
    ) -> Result<Self, Error<D::Error>> {
        if !valid(peer) || selection.device != peer.map(Peer::device) {
            return Err(Error::Binding);
        }
        Ok(Self {
            driver,
            trial: None,
            closing: None,
            subscribed: false,
            lost: None,
            config: BleConfig::restore(selection),
            peer,
            candidate: None,
            live: None,
            retry: None,
            empty_releases:0,had_reading:false,skip_interval:false,
            pending: None,
            boundary: None,
            reported: false,
            received: 0,
            rejected: 0,
            ticket: 0,
            busy: false,
            stopped: false,
        })
    }
    #[cfg(feature = "f1")]
    pub(crate) fn observer_session(&self) -> Option<Session> {
        self.live
    }
    pub(crate) fn pending(&self) -> Option<Pending> {
        self.pending.filter(|_| !self.confirming())
    }
    fn confirming(&self) -> bool {
        self.trial.is_some()
            && matches!(
                self.pending,
                Some(Pending {
                    record: Record::Update(Update {
                        arrival: atomfast_core::ledger::Arrival::Reading(..),
                        ..
                    }),
                    ..
                })
            )
    }
    pub fn recover_busy(&mut self) -> Dispatch {
        if !core::mem::take(&mut self.busy)
            || self.stopped
            || self.trial.is_some()
            || self.candidate.is_some()
            || self.pending.is_some()
            || self.closing.is_some()
        {
            return Dispatch::Skipped;
        }
        self.live
            .map_or(Dispatch::Skipped, |s| self.driver.recover(s))
    }
    pub(crate) fn request_close(&mut self) -> bool {
        if self.live.is_none()
            || self.stopped
            || self.candidate.is_some()
            || self.pending.is_some()
            || self.closing.is_some()
        {
            return false;
        }
        self.closing = Some(Closing {
            attempts: 0,
            due: 0,
        });
        true
    }
    pub(crate) fn status(&self, now: u64) -> (&'static str, Option<Peer>, u32) {
        let peer = self.trial.as_ref().map(|v| v.peer).or(self.peer);
        let connected = peer.filter(|p| {
            self.subscribed
                && self.live.is_some_and(|s| {
                    s.device == p.device()
                        && (self.trial.is_some() || s.selection == self.selection().revision)
                })
        });
        let state = if self.stopped {
            "wait"
        } else if connected.is_some() {
            if self.trial.is_some() {
                "confirming"
            } else {
                "live"
            }
        } else if self.live.is_some() || self.trial.is_some() {
            "opening"
        } else if peer.is_none() {
            "list"
        } else {
            "wait"
        };
        (
            state,
            connected,
            self.lost.map_or(0, |v| {
                (now.saturating_sub(v) / 1_000_000).min(u32::MAX as u64) as u32
            }),
        )
    }
    pub(crate) fn probe(&mut self, peer: Peer) -> Result<(), Error<D::Error>> {
        if !self.scan_allowed() {
            return Err(Error::Config(config::Error::Busy));
        }
        let write = self.begin(self.selection().revision, Some(peer))?;
        self.candidate = None;
        let mut rx = Receiver::default();
        rx.inherit_sequence(self.config.receiver());
        rx.select(write.candidate().revision, Some(peer.device()));
        self.trial = Some(Trial { write, peer, rx });
        self.retry = None;
        Ok(())
    }
    pub(crate) fn confirmed(&self, ticket: u64) -> Option<(Write, Peer)> {
        let t = self.trial.as_ref()?;
        let p = self.pending?;
        (self.confirming()
            && !self.stopped
            && p.ticket == ticket
            && t.rx.owns(p.session)
            && t.rx
                .current()
                .last()
                .is_some_and(|r| r.session == p.session))
        .then_some((t.write, t.peer))
    }
    pub(crate) fn activate(&mut self, w: Write) -> Result<(), Error<D::Error>> {
        let t = self
            .trial
            .take()
            .filter(|v| v.write == w)
            .ok_or(Error::Unexpected)?;
        self.config.finish(w, true).map_err(Error::Config)?;
        *self.config.receiver() = t.rx;
        self.boundary = None;
        self.reported = false;
        self.peer = Some(t.peer);
        self.lost = None;
        Ok(())
    }
    pub fn selection(&self) -> Selection {
        self.config.active()
    }
    pub fn begin(&mut self, revision: u64, peer: Option<Peer>) -> Result<Write, Error<D::Error>> {
        if self.stopped {
            return Err(Error::Stopped);
        }
        if self.closing.is_some() {
            return Err(Error::Config(config::Error::Busy));
        }
        if !valid(peer) {
            return Err(Error::Binding);
        }
        let write = self
            .config
            .begin(revision, peer.map(Peer::device))
            .map_err(Error::Config)?;
        self.candidate = Some((write, peer));
        Ok(write)
    }
    /// Commit includes the exact address type supplied to begin.
    pub fn finish(&mut self, w: Write, committed: bool) -> Result<Selection, Error<D::Error>> {
        let (_, peer) = self
            .candidate
            .filter(|(tok, _)| *tok == w)
            .ok_or(Error::Config(config::Error::StaleWrite))?;
        self.candidate = None;
        match self.config.finish(w, committed) {
            Ok(sel) => {
                self.boundary = None;
                self.reported = false;
                self.peer = peer;
                self.retry = None;
                Ok(sel)
            }
            Err(e) => {
                if e != config::Error::NotCommitted {
                    self.stopped = true;
                }
                Err(Error::Config(e))
            }
        }
    }
    /// A live display is volatile. A queued sample can age out before
    /// storage completes. Suppress the value immediately on a binding change.
    pub fn fresh(&mut self, now: u64) -> Option<Reading> {
        let s = self.live?;
        let rx = self.config.receiver();
        let r = rx.current().last()?;
        (!self.stopped
            && self.closing.is_none()
            && rx.owns(s)
            && r.session == s
            && now.checked_sub(r.at_us)? < STALE_US)
            .then_some(r)
    }
    // Drop a reading without advancing the durable radio boundary.
    pub(crate) fn skip_unarchived(&mut self,ticket:u64)->bool {
        let Some(p)=self.pending().filter(|p|p.ticket==ticket) else {return false;};
        if !matches!(p.record,Record::Update(Update{arrival:atomfast_core::ledger::Arrival::Reading(..),..})) {
            return false;
        }
        self.pending=None;
        self.skip_interval=true;
        true
    }
    /// Called only after the writer durably accounts for this ticket.
    pub fn acknowledge(&mut self, ticket: u64) -> bool {
        let Some(p) = self.pending().filter(|p| p.ticket == ticket) else {
            return false;
        };
        if let Record::Update(u) = p.record {
            if let atomfast_core::ledger::Arrival::Reading(r, _) = u.arrival {
                #[cfg(all(feature="f1-local",target_os="espidf"))]
                if self.subscribed && !self.had_reading {
                    crate::idf_f1_start::try_report(format_args!("GATT first_reading at_us={}",r.at_us));
                }
                self.skip_interval=false;
                self.had_reading=true;
                self.empty_releases=0;
                self.boundary = Some(r);
                self.reported = false;
            } else if u.gap_after.is_some() {
                self.reported = true
            }
        }
        self.pending = None;
        true
    }
    pub fn poll(&mut self, now: u64) -> Result<Action, Error<D::Error>> {
        self.busy = false;
        if let Some(p) = self.pending() {
            return Ok(Action::Persist(p));
        }
        if self.stopped {
            return Err(Error::Stopped);
        }
        if let Some(p) = self.pending {
            return Ok(Action::Confirm(p.ticket));
        }
        let result = self.advance(now);
        if result.is_err() {
            self.stopped = true;
        }
        result
    }
    pub(crate) fn snapshot(&self, now: u64) -> crate::http::Ble {
        let last = self.latest();
        let connected = self.status(now).1.is_some()
            && self.trial.is_none()
            && self.closing.is_none()
            && !self.stopped;
        crate::http::Ble {
            peer: self.committed_peer(),
            connected,
            received: self.received,
            rejected: self.rejected,
            last,
            current: connected && last.is_some_and(|r| Some(r.session) == self.live),
        }
    }
    pub fn latest(&self) -> Option<Reading> {
        self.boundary.filter(|r| {
            self.selection().device == Some(r.session.device)
                && self.selection().revision == r.session.selection
        })
    }
    fn overdue(&self, now: u64) -> Option<Reading> {
        self.latest().filter(|r| {
            !self.reported && self.trial.is_none() && now.saturating_sub(r.at_us) > STALE_US
        })
    }
    fn report_timer(&mut self, now: u64, last: Reading) -> Result<Action, Error<D::Error>> {
        self.enqueue(
            last.session,
            now,
            Record::Update(Update {
                arrival: atomfast_core::ledger::Arrival::Timer,
                gap_after: Some(last),
            }),
        )
    }
    fn advance(&mut self, now: u64) -> Result<Action, Error<D::Error>> {
        if self.live.is_none() && self.candidate.is_none() {
            if let Some(last) = self.overdue(now) {
                return self.report_timer(now, last);
            }
        }
        let target = self.trial.as_ref().map(|v| v.peer).or(self.peer);
        let rx = match &mut self.trial {
            Some(t) => &mut t.rx,
            None => self.config.receiver(),
        };
        let Some(session) = self.live else {
            let Some(peer) = target else {
                return Ok(Action::Unselected);
            };
            let (s, client) = if let Some(timer) = self.retry.as_mut() {
                if u128::from(now) < timer.deadline_us() {
                    return Ok(Action::WaitUntil(timer.deadline_us()));
                }
                timer
                    .poll(rx, now)
                    .map_err(|_| Error::Exhausted)?
                    .ok_or(Error::Unexpected)?
            } else {
                let s = rx.begin().map_err(|_| Error::Exhausted)?;
                (s, Client::new(s, peer, now).ok_or(Error::Binding)?)
            };
            self.retry = None;
            self.driver
                .start(rx, s, peer, client)
                .map_err(Error::Driver)?;
            crate::idf_f1_start::report(format_args!("GATT opening"));
            self.had_reading=false;
            self.live = Some(s);
            return Ok(Action::Started(s));
        };
        // BLE_SEL_SWITCH_CLOSE_RETRY_MS and BLE_SEL_CLOSE_RETRY_MAX.
        // Keep draining native callbacks between attempts. A timeout never
        // authorizes reuse of a potentially registered interface.
        if let Some(closing) = self.closing.as_mut() {
            if u128::from(now) >= closing.due
                && closing.attempts < 4
                && self.driver.close(session).map_err(Error::Driver)?
            {
                closing.attempts += 1;
                closing.due = u128::from(now) + 5_000_000;
            }
        }
        let signal = self.driver.poll(rx).map_err(Error::Driver)?;
        if self
            .closing
            .as_ref()
            .is_some_and(|c| c.attempts == 4 && u128::from(now) >= c.due)
            && matches!(signal, Signal::Idle)
        {
            return Err(Error::CloseTimeout);
        }
        let at_us;
        let record = match signal {
            // The driver reports Idle only after the native queue is empty.
            // Busy and Progress never advance the journal watermark.
            Signal::Idle => {
                if let Some(last) = self.overdue(now) {
                    return self.report_timer(now, last);
                }
                return Ok(Action::Idle);
            }
            Signal::Busy => {
                self.busy = true;
                return Ok(Action::Busy);
            }
            Signal::Progress => return Ok(Action::Progress),
            Signal::Power(level) => {
                #[cfg(all(feature="f1-local",target_os="espidf"))]
                crate::idf_f1_start::try_report(format_args!("GATT power_index={level}"));
                return Ok(Action::Power(level));
            }
            Signal::Subscribed => {
                crate::idf_f1_start::report(format_args!("subscribed"));
                self.subscribed = true;
                if self.trial.is_none() {
                    self.lost = None;
                }
                return Ok(Action::Subscribed);
            }
            Signal::Released(timer) => {
                crate::idf_f1_start::report(format_args!("released"));
                if rx.owns(session) {
                    return Err(Error::Unexpected);
                }
                let switching = self.closing.take().is_some();
                self.live = None;
                self.subscribed = false;
                if let Some(t) = self.trial.take() {
                    self.config.receiver().inherit_sequence(&t.rx);
                    if self.config.finish(t.write, false) != Err(config::Error::NotCommitted) {
                        return Err(Error::Unexpected);
                    }
                    return Ok(Action::Released);
                }
                self.lost.get_or_insert(now);
                if !switching && self.config.active().revision == session.selection {
                    let t=timer.ok_or(Error::Unexpected)?;
                    if !self.had_reading {self.empty_releases=self.empty_releases.saturating_add(1);}
                    crate::idf_f1_start::report(format_args!("retry empty={} due_us={}",self.empty_releases,t.deadline_us()));
                    self.retry=Some(t);
                }
                return Ok(Action::Released);
            }
            Signal::Gap {
                at_us: time,
                callbacks,
                saturated,
                control_lost,
            } => {
                at_us = time;
                self.stopped = control_lost;
                Record::Overflow {
                    callbacks,
                    saturated,
                    control_lost,
                }
            }
            Signal::Update(mut u, time) => {
                use atomfast_core::ledger::Arrival;
                if !matches!(u.arrival, Arrival::Timer) {
                    self.received = self.received.saturating_add(1);
                    if matches!(u.arrival, Arrival::Rejected(_)) {
                        self.rejected = self.rejected.saturating_add(1)
                    }
                }
                if u.gap_after.is_none()
                    && matches!(u.arrival, atomfast_core::ledger::Arrival::Reading(..))
                {
                    u.gap_after = self.overdue(time);
                }
                at_us = time;
                Record::Update(u)
            }
        };
        self.enqueue(session, at_us, record)
    }
    fn enqueue(
        &mut self,
        session: Session,
        at_us: u64,
        mut record: Record,
    ) -> Result<Action, Error<D::Error>> {
        if self.skip_interval {
            if let Record::Update(Update{arrival:atomfast_core::ledger::Arrival::Reading(_,dt),..})=&mut record {
                *dt=None;
            }
        }
        self.ticket = self.ticket.checked_add(1).ok_or(Error::Exhausted)?;
        let p = Pending {
            #[cfg(feature = "f1")]
            observed: self.driver.take_observation(),
            at_us,
            ticket: self.ticket,
            session,
            record,
        };

        #[cfg(feature = "f1")]
        {
        use atomfast_core::ledger::Arrival;
        use crate::idf_f1_start::{Hex, report};
        if let Some(t) = self.trial.as_ref() {
            if !t.rx.owns(session) || session.device != t.peer.device() {
                return Err(Error::Unexpected);
            }
        }
        match record {
            Record::Update(Update{arrival:Arrival::Reading(r,_),..})=>{
                let rx = match self.trial.as_ref() {
                    Some(t) => &t.rx,
                    None => {
                        if self.peer.map(Peer::device) != Some(session.device)
                            || self.selection().revision != session.selection
                        {
                            return Err(Error::Unexpected);
                        }
                        self.config.receiver()
                    }
                };
                if !self.subscribed || self.live != Some(session) || r.session != session
                    || !rx.owns(session) || rx.current().last() != Some(r) {
                    return Err(Error::Unexpected);
                }
                report(format_args!("RX ticket={} raw={}",p.ticket,Hex(r.value.raw)));
            }
            Record::Update(Update{arrival:Arrival::Rejected(_),..})=>report(format_args!("rejected={}",self.rejected)),
            Record::Overflow{callbacks,..}=>report(format_args!("overflow={callbacks}")),
            _=>()
        }
        }
        self.pending = Some(p);
        if self.confirming() {
            Ok(Action::Confirm(p.ticket))
        } else {
            Ok(Action::Persist(p))
        }
    }
}

impl<D: Driver> Task<D> {
    /// Block further callbacks after an indeterminate binding write. A
    /// queued journal handoff remains visible to the existing writer.
    pub(crate) fn stop_for_recovery(&mut self) {
        self.stopped = true;
        self.retry = None;
    }
    pub(crate) fn committed_peer(&self) -> Option<Peer> {
        self.peer
    }
}
impl<D: Driver> Task<D> {
    pub(crate) fn scan_allowed(&self) -> bool {
        self.trial.is_none()
            && self.live.is_none()
            && self.pending.is_none()
            && self.candidate.is_none()
            && !self.stopped
    }
}

impl Pending {
    pub(crate) fn coverage_fault(&self) -> Option<bool> {
        use crate::radio_task::Record;
        use atomfast_core::{
            decoder::DecodeError::*,
            ledger::{Arrival, Update},
        };
        match self.record {
            Record::Overflow { .. } => Some(true),
            Record::Update(Update {
                arrival:
                    Arrival::Rejected(
                        UnsupportedFormat | WrongLength | InvalidRate | OverRange | InvalidDose,
                    ),
                ..
            }) => Some(false),
            _ => None,
        }
    }
}

#[cfg(all(test, feature = "f1"))]
impl<D:Driver> Task<D>{
    pub(crate) fn ring_inject(&mut self, reading:Reading, ticket:u64) {
        assert!(self.pending.is_none());
        self.pending=Some(Pending{ticket,session:reading.session,at_us:reading.at_us,
            observed:0, record:Record::Update(Update{gap_after:None,arrival:atomfast_core::ledger::Arrival::Reading(reading,None)})});
    }
}
