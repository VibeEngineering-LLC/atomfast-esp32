//! Serialized Bluedroid client for the committed peer. The SDK boundary must
//! attach the session at issue time, including operations without a conn_id.
//! Drain pending callbacks before reusing a native connection or registration.
use crate::{
    ble::{plus2, Receiver},
    ble_frame::Frame,
};
use atomfast_core::{
    decoder::{Session, CHARACTERISTIC, SERVICE},
    ledger::{TimeReversed, Update},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Peer {
    pub address: [u8; 6],
    pub address_type: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Handles {
    pub value: u16,
    pub cccd: u16,
}

impl Peer {
    /// MAC in display order, matching the series identity across reconnects.
    /// The address type is still required for opening and validating the link.
    pub const fn device(self) -> u64 {
        let [a, b, c, d, e, f] = self.address;
        u64::from_be_bytes([0, 0, a, b, c, d, e, f])
    }
}

/// Discovery reports one unambiguous match within a single service instance.
/// The driver must resolve the CCCD by characteristic, never by adding one.
pub struct Discovery {
    pub service: u128,
    pub characteristic: u128,
    pub range: (u16, u16),
    pub handles: Handles,
    pub supports_notify: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Search(u128),
    Register(u16),
    WriteWithResponse(u16, [u8; 2]),
    Ready,
    Close,
    Ignore,
}

#[derive(Clone, Copy)]
enum Phase {
    Opening,
    Searching,
    Registering(Handles),
    Writing(Handles),
    Active(Handles),
    Closing,
    Ended,
}

pub struct Client {
    session: Session,
    peer: Peer,
    conn: Option<u16>,
    phase: Phase,
    last_activity_us: u64,
}

impl Client {
    /// Bind before issuing direct open. Keep one Client per native operation.
    pub fn new(session: Session, peer: Peer, now_us: u64) -> Option<Self> {
        if session.device != peer.device() || peer.address_type > 3 {
            return None;
        }
        Some(Self {
            session,
            peer,
            conn: None,
            phase: Phase::Opening,
            last_activity_us: now_us,
        })
    }

    pub fn owns(&self, session: Session, peer: Peer) -> bool {
        self.session == session && self.peer == peer && !matches!(self.phase, Phase::Ended)
    }

    /// Return a retry token only after a verified close or failed open.
    /// Preserve the native peer, never look up the currently selected one
    /// when a delayed timer fires.
    pub fn schedule_after_end(
        &mut self,
        rx: &mut Receiver,
        session: Session,
        conn: Option<u16>,
        now_us: u64,
    ) -> Option<RetryTimer> {
        let delay_ms = self.ended(rx, session, conn)?;
        Some(RetryTimer {
            session,
            peer: self.peer,
            due_us: u128::from(now_us) + u128::from(delay_ms) * 1000,
            consumed: false,
        })
    }

    /// Untimed callers keep the original deadline. The native adapter uses
    /// opened_at with the monotonic timestamp captured by the OPEN callback.
    pub fn opened(&mut self, session: Session, peer: Peer, conn: u16) -> Command {
        self.opened_at(session, peer, conn, self.last_activity_us)
    }

    pub fn opened_at(&mut self, session: Session, peer: Peer, conn: u16, at_us: u64) -> Command {
        if session != self.session || !matches!(self.phase, Phase::Opening) {
            return Command::Ignore;
        }
        self.conn = Some(conn);
        if peer != self.peer || at_us < self.last_activity_us {
            return self.close();
        }
        self.last_activity_us = at_us;
        self.phase = Phase::Searching;
        Command::Search(SERVICE)
    }

    fn matches(&self, session: Session, conn: u16) -> bool {
        session == self.session && self.conn == Some(conn)
    }

    pub fn connection(&self) -> Option<u16> {
        if matches!(self.phase, Phase::Ended) {
            None
        } else {
            self.conn
        }
    }

    pub fn invalidate(&mut self, session: Session) -> Command {
        if self.session != session
            || self.conn.is_none()
            || matches!(self.phase, Phase::Closing | Phase::Ended)
        {
            Command::Ignore
        } else {
            self.close()
        }
    }

    fn close(&mut self) -> Command {
        self.phase = Phase::Closing;
        Command::Close
    }

    pub fn discovered(&mut self, session: Session, conn: u16, found: Option<Discovery>) -> Command {
        if !self.matches(session, conn) || !matches!(self.phase, Phase::Searching) {
            return Command::Ignore;
        }
        let Some(d) = found else { return self.close() };
        let h = d.handles;
        if d.service != SERVICE
            || d.characteristic != CHARACTERISTIC
            || !d.supports_notify
            || d.range.0 == 0
            || d.range.0 >= h.value
            || h.value >= h.cccd
            || h.cccd > d.range.1
        {
            return self.close();
        }
        self.phase = Phase::Registering(h);
        Command::Register(h.value)
    }

    pub fn registered(&mut self, session: Session, value: u16, ok: bool) -> Command {
        let Phase::Registering(h) = self.phase else {
            return Command::Ignore;
        };
        if session != self.session {
            return Command::Ignore;
        }
        if !ok || value != h.value {
            return self.close();
        }
        self.phase = Phase::Writing(h);
        Command::WriteWithResponse(h.cccd, plus2::NOTIFY_CCCD)
    }

    pub fn written(
        &mut self,
        rx: &mut Receiver,
        session: Session,
        conn: u16,
        cccd: u16,
        ok: bool,
        at_us: u64,
    ) -> Command {
        let Phase::Writing(h) = self.phase else {
            return Command::Ignore;
        };
        if !self.matches(session, conn) {
            return Command::Ignore;
        }
        if !ok || cccd != h.cccd || at_us < self.last_activity_us || !rx.subscribed(session) {
            return self.close();
        }
        self.phase = Phase::Active(h);
        self.last_activity_us = at_us;
        Command::Ready
    }

    /// Capture synchronously before the SDK releases the callback buffer.
    pub fn capture(
        &self,
        session: Session,
        conn: u16,
        peer: Peer,
        at_us: u64,
        handle: u16,
        bytes: &[u8],
    ) -> Option<Frame> {
        let Phase::Active(h) = self.phase else {
            return None;
        };
        if !self.matches(session, conn) || peer != self.peer || handle != h.value {
            return None;
        }
        Some(Frame::capture(session, at_us, handle, bytes))
    }

    pub fn dispatch(
        &mut self,
        rx: &mut Receiver,
        frame: &Frame,
    ) -> Result<Option<Update>, TimeReversed> {
        let Phase::Active(h) = self.phase else {
            return Ok(None);
        };
        if frame.session != self.session || frame.handle != h.value {
            return Ok(None);
        }
        if frame.at_us < self.last_activity_us {
            return Err(TimeReversed);
        }
        let update = rx.notify(frame.at_us, frame.notification())?;
        if matches!(update.arrival, atomfast_core::ledger::Arrival::Reading(..)) {
            self.last_activity_us = frame.at_us;
        }
        Ok(Some(update))
    }

    /// Run the ledger timer independently at the six-second stale boundary.
    /// Close an established link after prolonged silence, even if malformed
    /// packets keep arriving. Wait for native disconnect before reopening.
    pub fn watchdog(&mut self, now_us: u64) -> Command {
        if self.conn.is_some()
            && !matches!(self.phase, Phase::Closing | Phase::Ended)
            && now_us.saturating_sub(self.last_activity_us) > plus2::SILENCE_LIMIT_US
        {
            return self.close();
        }
        Command::Ignore
    }

    pub fn ended(&mut self, rx: &mut Receiver, session: Session, conn: Option<u16>) -> Option<u32> {
        if session != self.session || self.conn != conn || matches!(self.phase, Phase::Ended) {
            return None;
        }
        self.phase = Phase::Ended;
        if conn.is_none() {
            rx.open_failed(session)
        } else {
            rx.link_lost(session)
        }
    }
}

pub struct RetryTimer {
    session: Session,
    peer: Peer,
    due_us: u128,
    consumed: bool,
}

impl RetryTimer {
    pub fn deadline_us(&self) -> u128 {
        self.due_us
    }

    pub fn poll(
        &mut self,
        rx: &mut Receiver,
        now_us: u64,
    ) -> Result<Option<(Session, Client)>, crate::ble::StartError> {
        if self.consumed || u128::from(now_us) < self.due_us {
            return Ok(None);
        }
        self.consumed = true;
        let Some(session) = rx.retry_due(self.session)? else {
            return Ok(None);
        };
        Ok(Client::new(session, self.peer, now_us).map(|client| (session, client)))
    }
}
