#[path = "support/flash.rs"]
pub mod flash;
use atomfast_core::decoder::Session;
use atomfast_gateway::{
    ble::Receiver,
    config::Selection,
    discovery::*,
    gatt::{Client, Peer},
    media::{Media, PAGE},
    radio_task::{Action, Driver, Signal, Task},
    settings,
};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    rc::Rc,
};
#[derive(Default)]
struct Mock(Option<Session>, u8);
impl Driver for Mock {
    type Error = ();
    fn start(&mut self, rx: &Receiver, s: Session, p: Peer, c: Client) -> Result<(), ()> {
        assert!(rx.owns(s) && c.owns(s, p));
        self.0 = Some(s);
        Ok(())
    }
    fn close(&mut self, _: Session) -> Result<bool, ()> {
        panic!("unexpected close")
    }
    fn poll(&mut self, rx: &mut Receiver) -> Result<Signal, ()> {
        use atomfast_core::decoder::*;
        let session = self.0.unwrap();
        self.1 += 1;
        if self.1 == 1 {
            assert!(rx.subscribed(session));
            return Ok(Signal::Subscribed);
        }
        if self.1 == 4 {
            assert!(rx.disconnected(session));
            return Ok(Signal::Released(None));
        }
        let payload = [
            0, 0xee, 0xee, 0xe1, 0x3c, 7, 0x7a, 0xba, 0x3d, 0x26, 0, 0x40, 0x19,
        ];
        Ok(Signal::Update(
            rx.notify(
                21_000_010 + self.1 as u64,
                Notification {
                    session,
                    service: SERVICE,
                    characteristic: CHARACTERISTIC,
                    version: 1,
                    payload: &payload[..if self.1 == 2 { 3 } else { 13 }],
                },
            )
            .unwrap(),
        ))
    }
}
#[derive(Default, Clone)]
struct Gap {
    q: Rc<RefCell<VecDeque<Input>>>,
    stops: Rc<Cell<u8>>,
    starts: Rc<Cell<u8>>,
}
impl Scanner for Gap {
    fn configure(&mut self, _: u32) -> bool {
        true
    }
    fn start(&mut self) -> bool {
        self.starts.set(self.starts.get() + 1);
        true
    }
    fn stop(&mut self) -> bool {
        self.stops.set(self.stops.get() + 1);
        true
    }
    fn next(&mut self) -> Option<Input> {
        self.q.borrow_mut().pop_front()
    }
}
impl Gap {
    fn push(&self, epoch: u32, at: u64, event: Event) {
        self.q.borrow_mut().push_back(Input { epoch, at, event })
    }
    fn found(&self, epoch: u32, at: u64, id: u8) {
        let mut bytes = [0; 62];
        bytes[..13].copy_from_slice(b"\x02\x01\x06\x09\x09AtomFast");
        self.push(
            epoch,
            at,
            Event::Found(Packet {
                peer: Peer {
                    address: [0, 1, 2, 3, 4, id],
                    address_type: 1,
                },
                bytes,
                rssi: -60,
                adv: 3,
                response: 10,
            }),
        );
    }
}
fn setup() -> (Gateway<Mock, Gap>, Gap) {
    let t = Task::restore(
        Mock::default(),
        Selection {
            revision: 0,
            device: None,
        },
        None,
    )
    .unwrap();
    let g = Gap::default();
    (Gateway::new(t, g.clone()), g)
}
#[test]
fn explicit_choice_only_after_stop_and_current_generation() {
    let (mut owner, g) = setup();
    let mut c = flash::Chip::default();
    let mut m = Media::new(&mut c).unwrap();
    let mut p = [0; PAGE];
    let mut bytes = [0; 60];
    bytes[59] = 7;
    assert_eq!(owner.poll(0), Ok(Step::Radio(Action::Unselected)));
    let id = owner.begin(0).unwrap();
    g.push(id, 1, Event::Configured(true));
    g.push(id, 2, Event::Started(true));
    g.found(id, 3, 4);
    g.found(id, 4, 5);
    g.found(id, 20_000_002, 7);
    assert_eq!(owner.poll(20_000_002), Ok(Step::Scan(Phase::Stopping)));
    assert_eq!(owner.candidates().unwrap().1.len(), 2);
    assert!(owner.choose(20_000_003, id, 1).is_err());
    g.push(id, 20_000_004, Event::Stopped(true));
    assert_eq!(owner.poll(20_000_004), Ok(Step::Scan(Phase::List)));
    let second = owner.begin(21_000_000).unwrap();
    g.push(second, 21_000_001, Event::Configured(true));
    g.push(second, 21_000_002, Event::Started(true));
    g.found(id, 21_000_003, 9);
    g.found(second, 21_000_004, 6);
    g.push(second, 21_000_005, Event::Lost);
    g.push(second, 21_000_006, Event::Ended);
    assert_eq!(owner.poll(21_000_007), Ok(Step::Scan(Phase::List)));
    let (_, list, lost) = owner.candidates().unwrap();
    assert!(lost);
    assert_eq!(list.len(), 1);
    assert!(owner.choose(21_000_008, id, 1).is_err());
    assert_eq!(owner.choose(21_000_009, second, 8), Err(Error::NoCandidate));
    owner.choose(21_000_009, second, 1).unwrap();
    let Ok(Step::Radio(Action::Started(s))) = owner.poll(21_000_010) else {
        panic!()
    };
    assert_eq!(owner.poll(21_000_011), Ok(Step::Radio(Action::Subscribed)));
    let mut out = [0; 2048];
    let n = owner.render_candidates(21_000_011, &mut out).unwrap();
    assert!(std::str::from_utf8(&out[..n])
        .unwrap()
        .contains("confirming"));
    let Ok(Step::Radio(Action::Persist(bad))) = owner.poll(21_000_012) else {
        panic!()
    };
    assert!(owner
        .confirm(bad.ticket, 0, &mut m, &mut bytes, &mut p)
        .is_err());
    assert!(owner.radio().unwrap().acknowledge(bad.ticket));
    let Ok(Step::Radio(Action::Confirm(id))) = owner.poll(21_000_013) else {
        panic!()
    };
    assert!(!owner.radio().unwrap().acknowledge(id));
    assert!(owner.radio().unwrap().fresh(21_000_013).is_none());
    assert_eq!(owner.poll(21_000_014), Ok(Step::Radio(Action::Confirm(id))));
    assert!(owner.confirm(id, 1, &mut m, &mut bytes, &mut p).is_err());
    assert!(settings::load(&mut m, &mut p, None).unwrap().is_none());
    let saved = owner.confirm(id, 0, &mut m, &mut bytes, &mut p).unwrap();
    let Ok(Step::Radio(Action::Persist(first))) = owner.poll(21_000_015) else {
        panic!()
    };
    assert_eq!((first.ticket, first.session), (id, s));
    assert_eq!(owner.radio().unwrap().fresh(21_000_015).unwrap().session, s);
    assert!(owner.radio().unwrap().acknowledge(id));
    assert!(owner.confirm(id, 1, &mut m, &mut bytes, &mut p).is_err());
    assert_eq!(saved.peer.unwrap().address[5], 6);
    assert_eq!(bytes[59], 7);
    assert!(settings::load(&mut m, &mut p, None).unwrap() == Some(saved));
    assert_eq!(s.device, saved.selection.device.unwrap());
    assert_eq!(owner.begin(22_000_000), Err(Error::Busy));
}
#[test]
fn no_stop_confirmation_no_selection() {
    let (mut owner, g) = setup();
    let id = owner.begin(0).unwrap();
    g.push(id, 0, Event::Configured(true));
    g.push(id, 0, Event::Started(true));
    assert_eq!(owner.poll(0), Ok(Step::Scan(Phase::Scanning)));
    owner.cancel(id, 1).unwrap();
    for n in 1..=2 {
        assert_eq!(
            owner.poll(n * 1_000_000 + 1),
            Ok(Step::Scan(Phase::Stopping))
        );
    }
    assert_eq!(g.stops.get(), 3);
    assert_eq!(owner.poll(3_000_001), Err(Failure::Scan(Error::Timeout)));
    assert!(owner.radio().is_none());
    assert!(owner.candidates().is_none());
}
#[test]
fn empty_expired_failed_and_cancelled_are_distinct() {
    let (mut owner, g) = setup();
    let id = owner.begin(0).unwrap();
    g.push(id, 0, Event::Configured(true));
    g.push(id, 1, Event::Started(true));
    g.push(id, 3, Event::Ended);
    assert_eq!(owner.poll(4), Ok(Step::Scan(Phase::List)));
    assert!(owner.candidates().unwrap().1.is_empty());
    assert_eq!(owner.poll(180_000_004), Ok(Step::Scan(Phase::Idle)));
    let id = owner.begin(181_000_000).unwrap();
    owner.cancel(id, 181_000_000).unwrap();
    g.push(id, 181_000_001, Event::Configured(true));
    assert_eq!(owner.poll(181_000_001), Ok(Step::Scan(Phase::Idle)));
    assert_eq!(g.starts.get(), 1);
    let id = owner.begin(182_000_000).unwrap();
    g.push(id, 182_000_001, Event::Configured(false));
    assert_eq!(owner.poll(182_000_001), Err(Failure::Scan(Error::Driver)));
}

#[test]
fn failed_trial_resumes_previous_peer_with_unique_session() {
    let peer = Peer {
        address: [9; 6],
        address_type: 0,
    };
    let old = Selection {
        revision: 7,
        device: Some(peer.device()),
    };
    let t = Task::restore(Mock(None, 3), old, Some(peer)).unwrap();
    let g = Gap::default();
    let mut owner = Gateway::new(t, g.clone());
    let id = owner.begin(0).unwrap();
    g.push(id, 1, Event::Configured(true));
    g.push(id, 2, Event::Started(true));
    g.found(id, 3, 4);
    g.push(id, 4, Event::Ended);
    assert_eq!(owner.poll(5), Ok(Step::Scan(Phase::List)));
    owner.choose(6, id, 1).unwrap();
    let Ok(Step::Radio(Action::Started(a))) = owner.poll(7) else {
        panic!()
    };
    assert_eq!(owner.poll(8), Ok(Step::Radio(Action::Released)));
    assert_eq!(owner.radio().unwrap().selection(), old);
    let Ok(Step::Radio(Action::Started(b))) = owner.poll(9) else {
        panic!()
    };
    assert!(b.connection > a.connection);
    assert_eq!(b.device, peer.device());
}

const USER: Context = Context {
    csrf_verified: true,
    measuring: false,
    records: 0,
};
const RESCAN: &str = "/api/ble/rescan";
const START: &[u8] = br#"{"replace":false}"#;
const SELECT: &str = "/api/ble/select";
const PICK: &[u8] = br#"{"gen":1,"tok":1}"#;
const MANUAL: &str = "/api/ble/manual";
const FORGET: &str = "/api/ble/forget";
const YES: &[u8] = br#"{"confirm":true}"#;
#[test]
fn http_scan_and_select_wait_for_gap_stop() {
    let (mut o, g) = setup();
    let invalid = Context {
        csrf_verified: false,
        ..USER
    };
    assert_eq!(o.post(0, RESCAN, b"?", invalid).status, 403);
    assert_eq!(o.post(0, RESCAN, b"?", USER).status, 400);
    assert_eq!(
        o.post(0, RESCAN, START, USER).body(),
        br#"{"ok":true,"gen":1}"#
    );
    assert_eq!(o.post(0, RESCAN, START, USER).status, 409);
    g.push(1, 1, Event::Configured(true));
    g.push(1, 2, Event::Started(true));
    g.found(1, 3, 4);
    assert_eq!(o.poll(4), Ok(Step::Scan(Phase::Scanning)));
    assert_eq!(
        o.post(5, SELECT, br#"{"gen":0,"tok":1}"#, USER).body(),
        br#"{"error":"stale"}"#
    );
    assert_eq!(o.post(5, SELECT, br#"{"gen":1,"tok":2}"#, USER).status, 404);
    assert_eq!(o.post(5, SELECT, PICK, USER).status, 200);
    assert_eq!(g.stops.get(), 1);
    assert_eq!(o.post(6, FORGET, YES, USER).status, 409);
    assert_eq!(o.poll(7), Ok(Step::Scan(Phase::Stopping)));
    g.push(1, 8, Event::Stopped(true));
    assert_eq!(o.poll(9), Ok(Step::Scan(Phase::Idle)));
    assert!(matches!(o.poll(10), Ok(Step::Radio(Action::Started(_)))));
}
#[test]
fn manual_requires_consent_before_opening() {
    let (mut o, _) = setup();
    let body = br#"{"addr":"010203040506","atype":0}"#;
    let confirm = br#"{"addr":"01:02:03:04:05:06","atype":0,"confirm_clear":true}"#;
    let ctx = Context {
        records: u32::MAX,
        ..USER
    };
    assert_eq!(
        o.post(1, MANUAL, body, ctx).body(),
        br#"{"error":"need_clear","records":4294967295}"#
    );
    assert_eq!(
        o.post(
            2,
            MANUAL,
            confirm,
            Context {
                measuring: true,
                ..ctx
            }
        )
        .body(),
        br#"{"error":"meas_active"}"#
    );
    assert_eq!(o.poll(2), Ok(Step::Radio(Action::Unselected)));
    assert_eq!(o.post(3, MANUAL, confirm, ctx).body(), br#"{"ok":true}"#);
    assert_eq!(o.post(4, MANUAL, confirm, ctx).status, 409);
    assert!(matches!(o.poll(5), Ok(Step::Radio(Action::Started(_)))));
}
#[test]
fn http_forget_is_idempotent_and_preserves_settings_tail() {
    let peer = Peer {
        address: [9; 6],
        address_type: 0,
    };
    let old = Selection {
        revision: 7,
        device: Some(peer.device()),
    };
    let mut c = flash::Chip::default();
    let mut m = Media::new(&mut c).unwrap();
    let mut bytes = [7; 60];
    let mut p = [0; PAGE];
    assert!(atomfast_gateway::selection_record::encode(
        &mut bytes,
        old,
        Some(peer)
    ));
    let before = settings::commit(&mut m, 0, &bytes, &mut p).unwrap();
    let t = Task::restore(Mock::default(), old, Some(peer)).unwrap();
    let g = Gap::default();
    let mut o = Gateway::new(t, g.clone());
    let id = o.begin(0).unwrap();
    g.push(id, 1, Event::Configured(true));
    g.push(id, 2, Event::Started(true));
    g.push(id, 3, Event::Ended);
    assert_eq!(o.poll(4), Ok(Step::Scan(Phase::List)));
    assert_eq!(
        o.post(5, RESCAN, START, USER).body(),
        br#"{"error":"cooldown"}"#
    );
    assert_eq!(o.post(6, "/api/ble/cancel", b"", USER).status, 200);
    assert_eq!(o.post(7, "/api/ble/cancel", b"", USER).status, 409);
    assert_eq!(o.post(8, FORGET, br#"{"confirm":false}"#, USER).status, 400);
    assert_eq!(
        o.post(
            9,
            FORGET,
            YES,
            Context {
                measuring: true,
                ..USER
            }
        )
        .status,
        409
    );
    for _ in 0..2 {
        assert_eq!(o.post(10, FORGET, YES, USER).status, 200)
    }
    assert_eq!(o.poll(11), Ok(Step::Forget));
    assert!(o.finish_forget(0, &mut m, &mut bytes, &mut p).is_err());
    assert!(settings::load(&mut m, &mut p, None).unwrap().unwrap().peer == Some(peer));
    let saved = o
        .finish_forget(before.generation, &mut m, &mut bytes, &mut p)
        .unwrap()
        .unwrap();
    assert_eq!(saved.generation, before.generation + 1);
    bytes.fill(0);
    assert!(settings::load(&mut m, &mut p, Some(&mut bytes))
        .unwrap()
        .unwrap()
        .peer
        .is_none());
    assert_eq!(bytes[32..], [7; 28]);
    assert_eq!(o.poll(12), Ok(Step::Radio(Action::Unselected)));
}

#[test]
fn owner_never_provisions_from_scratch_and_keeps_first_reading_pending() {
    use atomfast_gateway::runtime::{Buffer, Event as Output, Owner};
    let (gateway, _) = setup();
    let mut c = flash::Chip::default();
    let mut owner = Owner::attach(gateway, Media::new(&mut c).unwrap(), None).unwrap();
    let mut p = [0; PAGE];
    let mut bytes = [0; 60];
    bytes[59] = 9;
    assert_eq!(
        owner
            .post(1, MANUAL, br#"{"addr":"010203040506","atype":0}"#, USER)
            .status,
        200
    );
    for now in [2, 3] {
        let _ = owner
            .turn(now, Buffer::Scratch(&mut bytes), &mut p)
            .unwrap();
    }
    let Ok(Output::Link(Step::Radio(Action::Persist(bad)))) =
        owner.turn(4, Buffer::Scratch(&mut bytes), &mut p)
    else {
        panic!()
    };
    assert!(owner.journal(bad.ticket).unwrap().0.acknowledge(bad.ticket));
    assert_eq!(
        owner.turn(5, Buffer::Scratch(&mut bytes), &mut p),
        Ok(Output::NeedsInitialSettings)
    );
    assert!(owner.active().is_none());
    let Ok(Output::Bound(id)) = owner.turn(6, Buffer::Initial(&mut bytes), &mut p) else {
        panic!()
    };
    assert_eq!(owner.active().unwrap().generation, 1);
    for now in [7, 8] {
        let Ok(Output::Link(Step::Radio(Action::Persist(first)))) =
            owner.turn(now, Buffer::Scratch(&mut bytes), &mut p)
        else {
            panic!()
        };
        assert_eq!(first.ticket, id);
    }
    assert!(owner.journal(bad.ticket).is_none());
    let (_, media) = owner.journal(id).unwrap();
    bytes.fill(0);
    let active = settings::load(media, &mut p, Some(&mut bytes))
        .unwrap()
        .unwrap();
    assert!(active == owner.active().unwrap());
    assert_eq!(bytes[59], 9);
}
