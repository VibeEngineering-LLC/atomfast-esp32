use atomfast_core::decoder::Session;
use atomfast_gateway::{
    ble::Receiver,
    config::Selection,
    discovery::{Context, Gateway, Input, Phase, Scanner, Step},
    gatt::{Client, Peer},
    radio_task::{Action, Driver, Signal, Task},
};
use std::{cell::Cell, rc::Rc};

const PEER: Peer = Peer {
    address: [1, 2, 3, 4, 5, 6],
    address_type: 1,
};
const USER: Context = Context {
    csrf_verified: true,
    measuring: false,
    records: 0,
};
const RESCAN: &str = "/api/ble/rescan";
const REPLACE: &[u8] = br#"{"replace":true}"#;

#[derive(Default)]
struct Control {
    native: Cell<bool>,
    waiting_for_native: Cell<bool>,
    close_sent: Cell<bool>,
    calls: Cell<u8>,
    release_ready: Cell<bool>,
    released: Cell<bool>,
    configured: Cell<Option<u32>>,
}

struct Radio {
    session: Option<Session>,
    control: Rc<Control>,
}

impl Driver for Radio {
    type Error = ();

    fn start(&mut self, rx: &Receiver, s: Session, peer: Peer, client: Client) -> Result<(), ()> {
        assert!(peer == PEER && rx.owns(s) && client.owns(s, peer));
        assert!(self.session.replace(s).is_none(), "unexpected reconnect");
        Ok(())
    }

    fn close(&mut self, session: Session) -> Result<bool, ()> {
        assert_eq!(self.session, Some(session));
        let c = &self.control;
        assert!(!c.released.get());
        if !c.native.get() {
            c.waiting_for_native.set(true);
            return Ok(false);
        }
        c.close_sent.set(true);
        c.calls.set(c.calls.get() + 1);
        Ok(true)
    }

    fn poll(&mut self, rx: &mut Receiver) -> Result<Signal, ()> {
        let c = &self.control;
        let session = self.session.unwrap();
        assert!(rx.owns(session));
        if !c.native.replace(true) {
            if c.waiting_for_native.get() {
                // The open completed while a deferred forget was waiting.
                return Ok(Signal::Progress);
            }
            assert!(rx.subscribed(session));
            return Ok(Signal::Subscribed);
        }
        if !c.release_ready.get() {
            return Ok(Signal::Idle);
        }
        assert!(c.close_sent.get());
        assert!(rx.disconnected(session));
        c.released.set(true);
        Ok(Signal::Released(None))
    }
}

struct Scan(Rc<Control>);

impl Scanner for Scan {
    fn configure(&mut self, epoch: u32) -> bool {
        assert!(self.0.released.get(), "configured before release");
        assert_eq!(self.0.configured.replace(Some(epoch)), None);
        true
    }

    fn start(&mut self) -> bool {
        panic!("no configured callback")
    }

    fn stop(&mut self) -> bool {
        panic!("no active scan")
    }

    fn next(&mut self) -> Option<Input> {
        None
    }
}

fn opening() -> (Gateway<Radio, Scan>, Rc<Control>) {
    let control = Rc::new(Control::default());
    let radio = Radio {
        session: None,
        control: control.clone(),
    };
    let selection = Selection {
        revision: 7,
        device: Some(PEER.device()),
    };
    let task = Task::restore(radio, selection, Some(PEER)).unwrap();
    let mut owner = Gateway::new(task, Scan(control.clone()));
    assert!(matches!(owner.poll(0), Ok(Step::Radio(Action::Started(_)))));
    (owner, control)
}

#[test]
fn live_rescan_requires_consent_and_waits_for_release_before_configure() {
    let (mut owner, c) = opening();
    assert_eq!(owner.poll(1), Ok(Step::Radio(Action::Subscribed)));
    let refused = owner.post(2, RESCAN, br#"{"replace":false}"#, USER);
    assert_eq!(refused.status, 409);
    assert_eq!(refused.body(), br#"{"error":"need_replace"}"#);
    let active = owner.post(
        3,
        RESCAN,
        REPLACE,
        Context {
            measuring: true,
            ..USER
        },
    );
    assert_eq!(active.status, 409);
    assert_eq!(active.body(), br#"{"error":"meas_active"}"#);
    assert!(!c.close_sent.get());

    let accepted = owner.post(4, RESCAN, REPLACE, USER);
    assert_eq!(accepted.status, 200);
    assert_eq!(accepted.body(), br#"{"ok":true,"gen":0}"#);
    assert_eq!(owner.poll(5), Ok(Step::Radio(Action::Idle)));
    assert!(c.close_sent.get());
    assert!(!c.released.get());
    assert_eq!(c.configured.get(), None);

    c.release_ready.set(true);
    let mut step = owner.poll(6).unwrap();
    if step == Step::Radio(Action::Released) {
        step = owner.poll(7).unwrap();
    }
    assert_eq!(step, Step::Scan(Phase::Configuring));
    assert!(c.released.get());
    assert_eq!(c.configured.get(), Some(1));
}

#[test]
fn forget_while_opening_is_deferred_until_release() {
    let (mut owner, c) = opening();
    let reply = owner.post(1, "/api/ble/forget", br#"{"confirm":true}"#, USER);
    assert_eq!(reply.status, 202);
    assert_eq!(reply.body(), br#"{"ok":true,"deferred":true}"#);
    assert_eq!(owner.poll(2), Ok(Step::Radio(Action::Progress)));
    assert_eq!(owner.poll(3), Ok(Step::Radio(Action::Idle)));
    assert_eq!(owner.poll(4), Ok(Step::Radio(Action::Idle)));
    assert!(c.waiting_for_native.get());
    assert!(c.close_sent.get());
    assert!(!c.released.get());
    c.release_ready.set(true);
    let mut step = owner.poll(5).unwrap();
    if step == Step::Radio(Action::Released) {
        step = owner.poll(6).unwrap();
    }
    assert!(c.released.get());
    assert_eq!(step, Step::Forget);
    assert_eq!(c.configured.get(), None);
}

#[test]
fn missing_release_never_authorizes_scanner_reuse() {
    use atomfast_gateway::{discovery::Failure, radio_task::Error};
    let (mut owner, c) = opening();
    assert_eq!(owner.poll(1), Ok(Step::Radio(Action::Subscribed)));
    assert_eq!(owner.post(2, RESCAN, REPLACE, USER).status, 200);
    for n in 0..4u64 {
        let now = 3 + 5_000_000 * n;
        assert_eq!(owner.poll(now), Ok(Step::Radio(Action::Idle)));
        assert_eq!(owner.poll(now + 4_999_999), Ok(Step::Radio(Action::Idle)));
        assert_eq!(c.calls.get(), n as u8 + 1);
    }
    assert_eq!(
        owner.poll(20_000_003),
        Err(Failure::Radio(Error::CloseTimeout))
    );
    assert_eq!(owner.poll(20_000_004), Err(Failure::Radio(Error::Stopped)));
    assert!(c.configured.get().is_none());
    assert!(!c.released.get());
}
