//! Session ownership for the serialized BLE event loop.
//! Keep one gate for the lifetime of all queued callbacks. Capture the Session
//! at connection start and pass it unchanged through subscription and teardown.

#[path = "plus2.rs"]
pub mod plus2;

use atomfast_core::decoder::{decode, DecodeError, Notification, Sample, Session};

#[derive(Default)]
pub struct SessionGate {
    revision: Option<u64>,
    device: Option<u64>,
    last_connection: u64,
    state: State,
}

#[derive(Default)]
enum State {
    #[default]
    Idle,
    Connecting(Session),
    Subscribed(Session),
}

#[derive(Debug, PartialEq, Eq)]
pub enum StartError {
    NoSelection,
    Busy,
    Exhausted,
}

impl SessionGate {
    /// Apply a committed selection revision, including explicit deselection.
    /// Replayed and older revisions cannot undo a newer choice.
    pub fn select(&mut self, revision: u64, device: Option<u64>) -> bool {
        if self.revision.is_some_and(|current| revision <= current) {
            return false;
        }
        self.revision = Some(revision);
        self.device = device;
        self.state = State::Idle;
        true
    }

    pub fn begin(&mut self) -> Result<Session, StartError> {
        if !matches!(self.state, State::Idle) {
            return Err(StartError::Busy);
        }
        let session = Session {
            device: self.device.ok_or(StartError::NoSelection)?,
            selection: self.revision.ok_or(StartError::NoSelection)?,
            connection: self
                .last_connection
                .checked_add(1)
                .ok_or(StartError::Exhausted)?,
        };
        self.last_connection = session.connection;
        self.state = State::Connecting(session);
        Ok(session)
    }

    /// Call only after the adapter has verified the peer and subscription.
    pub fn subscribed(&mut self, source: Session) -> bool {
        if !matches!(self.state, State::Connecting(s) if s == source) {
            return false;
        }
        self.state = State::Subscribed(source);
        true
    }

    pub fn disconnected(&mut self, source: Session) -> bool {
        match self.state {
            State::Connecting(s) | State::Subscribed(s) if s == source => {
                self.state = State::Idle;
                true
            }
            _ => false,
        }
    }

    /// Dispatch the result to the ledger before processing another event.
    pub fn receive(&mut self, event: Notification<'_>) -> Result<Sample, DecodeError> {
        let active = match self.state {
            State::Subscribed(session) => Some(session),
            _ => None,
        };
        decode(active, event)
    }
}

/// Volatile single-writer model. The radio adapter must deliver callbacks and
/// timers in monotonic order. Do not use the in-memory state as a commit log.
#[derive(Default)]
pub struct Receiver {
    gate: SessionGate,
    retry: plus2::Retry,
    ingress: atomfast_core::ledger::Ingress,
}

impl Receiver {
    pub(crate) fn inherit_sequence(&mut self, other: &Self) {
        self.gate.last_connection = self.gate.last_connection.max(other.gate.last_connection);
    }
    pub fn select(&mut self, revision: u64, device: Option<u64>) -> bool {
        if !self.gate.select(revision, device) {
            return false;
        }
        self.retry = Default::default();
        self.ingress = Default::default();
        true
    }

    pub fn begin(&mut self) -> Result<Session, StartError> {
        self.gate.begin()
    }

    pub fn subscribed(&mut self, session: Session) -> bool {
        if !self.gate.subscribed(session) {
            return false;
        }
        self.retry = Default::default();
        self.ingress = Default::default();
        true
    }

    pub fn disconnected(&mut self, session: Session) -> bool {
        if !self.gate.disconnected(session) {
            return false;
        }
        self.ingress = Default::default();
        true
    }

    /// A retry timer carries the session which scheduled it.
    pub fn retry_due(&mut self, previous: Session) -> Result<Option<Session>, StartError> {
        if self.gate.revision != Some(previous.selection)
            || self.gate.device != Some(previous.device)
            || self.gate.last_connection != previous.connection
            || !matches!(self.gate.state, State::Idle)
        {
            return Ok(None);
        }
        self.begin().map(Some)
    }

    /// Schedule only a failed direct open. A late failure must not close a
    /// subscribed session. Discard the timer on selection change.
    pub fn open_failed(&mut self, session: Session) -> Option<u32> {
        if !matches!(self.gate.state, State::Connecting(s) if s == session) {
            return None;
        }
        self.gate.disconnected(session);
        Some(self.retry.open_failed())
    }

    /// Normal link loss waits at the current delay without doubling it.
    pub fn link_lost(&mut self, session: Session) -> Option<u32> {
        let delay = self.retry.delay_ms();
        self.disconnected(session).then_some(delay)
    }

    pub fn owns(&self, session: Session) -> bool {
        matches!(self.gate.state, State::Connecting(s) | State::Subscribed(s) if s == session)
    }

    pub fn current(&self) -> &atomfast_core::ledger::Ingress {
        &self.ingress
    }

    pub fn notify(
        &mut self,
        at_us: u64,
        event: Notification<'_>,
    ) -> Result<atomfast_core::ledger::Update, atomfast_core::ledger::TimeReversed> {
        self.ingress
            .accept(event.session, at_us, self.gate.receive(event))
    }

    pub fn tick(
        &mut self,
        at_us: u64,
    ) -> Result<atomfast_core::ledger::Update, atomfast_core::ledger::TimeReversed> {
        self.ingress.tick(at_us)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atomfast_core::decoder::{CHARACTERISTIC, SERVICE};

    fn frame(session: Session) -> Notification<'static> {
        Notification {
            session,
            service: SERVICE,
            characteristic: CHARACTERISTIC,
            version: 1,
            payload: &[0; 13],
        }
    }

    #[test]
    fn delayed_callbacks_cannot_interfere_with_reconnect() {
        let mut gate = SessionGate::default();
        assert_eq!(gate.begin(), Err(StartError::NoSelection));
        assert!(gate.select(0, Some(0)));
        let first = gate.begin().unwrap();
        assert_eq!(gate.begin(), Err(StartError::Busy));
        assert_eq!(gate.receive(frame(first)), Err(DecodeError::NoSession));
        assert!(gate.disconnected(first));
        let next = gate.begin().unwrap();
        assert!(!gate.subscribed(first));
        assert!(gate.subscribed(next));
        assert!(!gate.disconnected(first));
        assert_eq!(
            gate.receive(frame(first)),
            Err(DecodeError::StaleConnection)
        );
        assert_eq!(gate.receive(frame(next)).unwrap().pulses_2s, 0);
        assert!(gate.disconnected(next));
        assert!(!gate.subscribed(next));
        assert_eq!(gate.receive(frame(next)), Err(DecodeError::NoSession));
    }

    #[test]
    fn config_replay_and_old_selection_are_rejected() {
        let mut gate = SessionGate::default();
        assert!(gate.select(3, Some(17)));
        let old = gate.begin().unwrap();
        assert!(gate.subscribed(old));
        assert!(gate.select(4, Some(18)));
        let other = gate.begin().unwrap();
        assert!(gate.subscribed(other));
        assert_eq!(gate.receive(frame(old)), Err(DecodeError::WrongDevice));
        assert!(gate.select(5, Some(17)));
        let now = gate.begin().unwrap();
        assert!(gate.subscribed(now));
        assert!(!gate.select(5, None));
        assert!(!gate.select(4, Some(18)));
        assert_eq!(gate.receive(frame(old)), Err(DecodeError::StaleSelection));
        let short = Notification {
            payload: &[0; 12],
            ..frame(now)
        };
        assert_eq!(gate.receive(short), Err(DecodeError::WrongLength));
        assert!(gate.receive(frame(now)).is_ok());
        assert!(gate.select(6, None));
        assert_eq!(gate.receive(frame(now)), Err(DecodeError::NoSession));
        assert_eq!(gate.begin(), Err(StartError::NoSelection));
    }

    #[test]
    fn c2_retries_are_scoped_to_the_selected_peer() {
        let mut rx = Receiver::default();
        rx.select(1, Some(11));
        for delay in [600, 1200, 2400, 4800, 9600, 9600, 9600, 9600, 9600] {
            let s = rx.begin().unwrap();
            assert_eq!(rx.open_failed(s), Some(delay));
            assert_eq!(rx.open_failed(s), None);
        }
        let s = rx.begin().unwrap();
        assert!(rx.subscribed(s));
        assert_eq!(rx.open_failed(s), None);
        assert_eq!(rx.link_lost(s), Some(600));
        assert_eq!(rx.link_lost(s), None);
        let next = rx.begin().unwrap();
        assert_eq!(rx.open_failed(next), Some(600));
        rx.select(2, Some(22));
        assert_eq!(rx.retry_due(next), Ok(None));
        let new = rx.begin().unwrap();
        assert_eq!(rx.open_failed(next), None);
        assert_eq!(rx.open_failed(new), Some(600));
        let pending = rx.retry_due(new).unwrap().unwrap();
        assert_eq!(rx.retry_due(new), Ok(None));
        assert_eq!(rx.link_lost(pending), Some(1200));
        let again = rx.retry_due(pending).unwrap().unwrap();
        assert_eq!(rx.retry_due(new), Ok(None));
        assert_eq!(rx.open_failed(again), Some(1200));
    }

    #[test]
    fn never_recycle_a_connection_id() {
        let mut gate = SessionGate {
            last_connection: u64::MAX - 1,
            ..Default::default()
        };
        assert!(gate.select(1, Some(1)));
        let last = gate.begin().unwrap();
        assert_eq!(last.connection, u64::MAX);
        assert!(gate.disconnected(last));
        assert_eq!(gate.begin(), Err(StartError::Exhausted));
    }
}
