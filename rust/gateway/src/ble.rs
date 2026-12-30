//! Session ownership for the serialized BLE event loop.
//! Keep one gate for the lifetime of all queued callbacks. Capture the Session
//! at connection start and pass it unchanged through subscription and teardown.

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
            connection: self.last_connection.checked_add(1).ok_or(StartError::Exhausted)?,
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
        assert_eq!(gate.receive(frame(first)), Err(DecodeError::StaleConnection));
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
        let short = Notification { payload: &[0; 12], ..frame(now) };
        assert_eq!(gate.receive(short), Err(DecodeError::WrongLength));
        assert!(gate.receive(frame(now)).is_ok());
        assert!(gate.select(6, None));
        assert_eq!(gate.receive(frame(now)), Err(DecodeError::NoSession));
        assert_eq!(gate.begin(), Err(StartError::NoSelection));
    }

    #[test]
    fn never_recycle_a_connection_id() {
        let mut gate = SessionGate { last_connection: u64::MAX - 1, ..Default::default() };
        assert!(gate.select(1, Some(1)));
        let last = gate.begin().unwrap();
        assert_eq!(last.connection, u64::MAX);
        assert!(gate.disconnected(last));
        assert_eq!(gate.begin(), Err(StartError::Exhausted));
    }
}
