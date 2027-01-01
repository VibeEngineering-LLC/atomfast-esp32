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
struct Mock(Option<Session>, u32, u8, Option<Client>);
impl Driver for Mock {
    type Error = ();
    fn start(&mut self, rx: &Receiver, s: Session, p: Peer, c: Client) -> Result<(), ()> {
        assert!(rx.owns(s) && c.owns(s, p));
        self.0 = Some(s);
        let mut c = c;
        let _ = c.opened(s, p, 1);
        self.3 = Some(c);
        Ok(())
    }
    fn close(&mut self, _: Session) -> Result<bool, ()> {
        assert_eq!(self.1, 3);
        Ok(true)
    }
    fn poll(&mut self, rx: &mut Receiver) -> Result<Signal, ()> {
        use atomfast_core::decoder::*;
        let session = self.0.unwrap();
        self.1 += 1;
        if self.1 == 1 {
            assert!(rx.subscribed(session));
            return Ok(Signal::Subscribed);
        }
        if matches!(self.2, 7 | 9) && self.1 == 4 {
            return Ok(Signal::Idle);
        }
        if matches!(self.2, 11..=15) {
            if self.1 >= 10 {
                return Ok(Signal::Idle);
            }
            if (self.2 != 14 && self.1 == 5) || (self.2 == 14 && self.1 == 9) {
                let at = if self.2 == 14 { 31_000_014 } else { 23_500_014 };
                if matches!(self.2, 11 | 14 | 15) {
                    return Ok(Signal::Gap {
                        at_us: at,
                        callbacks: 3,
                        saturated: false,
                        control_lost: false,
                    });
                }
                let mut other = session;
                if self.2 == 13 {
                    other.device += 1
                }
                let update = rx
                    .notify(
                        at,
                        Notification {
                            session: other,
                            service: SERVICE,
                            characteristic: CHARACTERISTIC,
                            version: 1,
                            payload: &[1, 2],
                        },
                    )
                    .unwrap();
                return Ok(Signal::Update(update, at));
            }
        }
        if (self.2 == 2 && self.1 >= 9) || (self.2 == 16 && self.1 >= 27) {
            return Ok(Signal::Idle);
        }
        if self.1
            == match self.2 {
                1 | 6..=10 => 7,
                2 | 11..=15 => 10,
                16 => 28,
                17 => 110,
                18 => 230,
                19 | 21 => u32::MAX,
                3 | 4 | 5 => 5,
                _ => 4,
            }
        {
            if self.2 == 3 {
                let mut client = self.3.take().unwrap();
                return Ok(Signal::Released(client.schedule_after_end(
                    rx,
                    session,
                    client.connection(),
                    23_000_015,
                )));
            }
            assert!(rx.disconnected(session));
            return Ok(Signal::Released(None));
        }
        let payload = [
            0, 0xee, 0xee, 0xe1, 0x3c, 7, 0x7a, 0xba, 0x3d, 0x26, 0, 0x40, 0x19,
        ];
        let ordinal = if matches!(self.2, 11..=13) && self.1 > 5 {
            self.1 - 1
        } else {
            self.1
        };
        let captured = offset(self.2)
            + if self.2 == 20 { 1_000_010 } else { 21_000_010 }
            + ordinal as u64
            + u64::from(ordinal.saturating_sub(3))
                * if self.2 == 21 { 6_999_999 } else { 1_999_999 };
        Ok(Signal::Update(
            rx.notify(
                captured,
                Notification {
                    session,
                    service: SERVICE,
                    characteristic: CHARACTERISTIC,
                    version: 1,
                    payload: &payload[..if self.1 == 2 { 3 } else { 13 }],
                },
            )
            .unwrap(),
            captured,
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
    let t = Task::restore(Mock(None, 3, 0, None), old, Some(peer)).unwrap();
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
    use atomfast_gateway::{
        afm_store::{status, Store, DESCRIPTOR},
        placement::{PageSummary, PAGES},
        registration,
    };
    let binding = status::Binding {
        target: [2; 24],
        database_generation: 1,
        revision: 1,
        medium: [3; 16],
    };
    let mut pages = vec![PageSummary::default(); PAGES];
    let mut statuses = [0; PAGE];
    let mut d = [0; DESCRIPTOR];
    let volume = atomfast_gateway::volume::Volume {
        accounting_area: Some([21; 24]),
        board: [2; 6],
        instance: flash::ID,
        binding,
    };
    let mut media = Media::new(&mut c).unwrap();
    volume.prepare(&mut media, &mut d, &mut [0; PAGE]).unwrap();
    assert!(matches!(
        volume.prepare(&mut media, &mut d, &mut [0; PAGE]),
        Err(atomfast_gateway::afm_store::Error::Conflict)
    ));
    let mut startup = Owner::attach(gateway, media, None).unwrap();
    let mut foreign = volume;
    foreign.binding.medium[0] ^= 1;
    assert!(startup
        .open_local(foreign, &mut pages, &mut d, &mut statuses, &mut [0; PAGE])
        .is_err());
    let mut owner = startup
        .open_local(volume, &mut pages, &mut d, &mut statuses, &mut [0; PAGE])
        .unwrap();
    assert_eq!(owner.boot(), 1);
    let mut p = [0; PAGE];
    use atomfast_gateway::{
        network::Station,
        wifi_record::{self, Change, Saved},
    };
    let mut bytes = [0; wifi_record::END + 1];
    bytes[..wifi_record::END].copy_from_slice(&wifi_record::initial());
    bytes[wifi_record::END] = 9;

    use atomfast_gateway::http::{
        Access,
        Method::{Get, Post},
        System,
    };
    let access = Access {
        authorized: true,
        command: USER,
    };
    let sys = System {
        wifi_connected: true,
        setup_active: true,
        setup_closing: true,
        ble_ready: true,
        session: 1,
        boot_count: 8,
        fs_mounted: false,
        fs_mount_failed: false,
        fs_mount_err: 0,
    };
    let mut response = [0u8; 1024];
    let req = br#"{"addr":"010203040506","atype":0}"#;
    let denied = Access {
        authorized: false,
        ..access
    };
    assert_eq!(
        owner
            .http(0, Post, MANUAL, req, denied, sys, &mut response)
            .status,
        401
    );
    let csrf = Access {
        command: Context {
            csrf_verified: false,
            ..USER
        },
        ..access
    };
    assert_eq!(
        owner
            .http(0, Post, MANUAL, req, csrf, sys, &mut response)
            .status,
        403
    );
    assert_eq!(
        owner
            .http(0, Post, MANUAL, req, access, sys, &mut [0; 12])
            .status,
        503
    );
    assert_eq!(
        owner
            .loss_summary(denied, &mut d, &mut p, &mut response)
            .status,
        401
    );
    assert_eq!(
        owner
            .loss_summary(access, &mut d, &mut p, &mut [0; 8])
            .status,
        503
    );
    for (query, auth, code) in [
        ("0", denied, 401),
        ("00", access, 400),
        ("259", access, 400),
        ("1", access, 400),
        ("0&x", access, 400),
        ("0", access, 200),
    ] {
        let reply = owner.loss_details(query, auth, &mut d, &mut p, &mut response);
        assert_eq!(reply.status, code);
        if code == 200 {
            let v: serde_json::Value = serde_json::from_slice(reply.json).unwrap();
            assert_eq!(v["boot"], "1");
            assert_eq!(v["rows"], serde_json::json!([]));
            assert_eq!(v["count"], 0);
        }
    }
    let summary = owner.loss_summary(access, &mut d, &mut p, &mut response);
    assert_eq!(summary.status, 200);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(summary.json).unwrap(),
        serde_json::json!({"raw":"0","events":"0","raw_without_detail":"0","events_without_detail":"0"})
    );
    let empty = owner.http(
        10_000_000,
        Get,
        "/api/status",
        b"",
        access,
        sys,
        &mut response,
    );
    let json = std::str::from_utf8(empty.json).unwrap();
    assert_eq!(empty.status, 200);
    assert!(json.contains(r#""setup_active":true,"setup_closing":true"#));
    let fields: serde_json::Value = serde_json::from_str(json).unwrap();
    assert_eq!(fields.get("ble_last_rec"), Some(&serde_json::Value::Null));
    assert_eq!(fields["bound"], false);
    assert_eq!(fields["sample_matches"], false);
    assert_eq!(fields["uptime_s"], 10);
    assert_eq!(
        fields["memory_bytes"],
        serde_json::json!({"main": null, "observer": null, "sntp": null})
    );
    assert_eq!(fields["time_ok"], false);
    assert_eq!(fields["time_source"], "unknown");
    assert_eq!(fields.get("now_utc"), Some(&serde_json::Value::Null));
    assert_eq!(
        owner
            .http(0, Get, "/api/ble/cands", b"", access, sys, &mut response)
            .status,
        200
    );
    assert_eq!(
        owner
            .http(1, Post, MANUAL, req, access, sys, &mut response)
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
    use atomfast_gateway::runtime::{Cycle, CycleError, LocalRoute};
    let mut route = LocalRoute {
        device: 0,
        selection: 0,
        source: 1,
        source_revision: 7,
        first_dictionary: 0x100000001,
        event_dictionary: 2,
        targets: [97965, 0, 0],
    };
    assert_eq!(
        owner.cycle(
            4,
            Buffer::Scratch(&mut bytes),
            route,
            &mut d,
            &mut statuses,
            &mut p
        ),
        Ok(Cycle::Diagnostic(bad.ticket))
    );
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
        assert!(!owner.drain_for_restart());
    }
    assert!(owner.handoff(bad.ticket).is_none());
    let saved = owner.active().unwrap();
    assert_eq!(
        owner.cycle(
            9,
            Buffer::Scratch(&mut bytes),
            route,
            &mut d,
            &mut statuses,
            &mut p
        ),
        Err(CycleError::Route)
    );
    route.device = saved.selection.device.unwrap();
    route.selection = saved.selection.revision;
    assert_eq!(
        owner.cycle(
            10,
            Buffer::Scratch(&mut bytes),
            route,
            &mut d,
            &mut statuses,
            &mut p
        ),
        Ok(Cycle::Reading(
            id,
            atomfast_gateway::raw_writer::Receipt::Written
        ))
    );
    assert!(owner.handoff(id).is_none());

    for (age, stale) in [(5_999_999, false), (6_000_000, true)] {
        let resp = owner.http(
            21_000_013 + age,
            Get,
            "/api/status",
            b"",
            access,
            sys,
            &mut response,
        );
        assert_eq!(resp.status, 200);
        let json = std::str::from_utf8(resp.json).unwrap();
        assert!(json.contains(&format!(r#""ble_stale":{stale}"#)));
        let s: serde_json::Value = serde_json::from_str(json).unwrap();
        assert_eq!(s["bound"], true);
        assert_eq!(s["sample_matches"], true);
        assert!(s["target"].as_str().unwrap().contains("**:**:**"));
        assert!(json.contains(r#""ble_rx_total":2,"ble_bad_total":1"#));
        assert!(json.contains(r#""pulses_2s":38,"cps":19,"battery":64,"temp_c":25"#));
    }
    assert_eq!(
        owner
            .http(
                27_000_014,
                Get,
                "/api/status",
                b"",
                access,
                sys,
                &mut [0; 10]
            )
            .json,
        br#"{"ok":false,"err":"oom"}"#
    );
    let endpoint = "/api/connect";
    let request = br#"{"ssid":"x"}"#;
    for (auth, body, status) in [
        (denied, request.as_slice(), 401),
        (csrf, request.as_slice(), 403),
        (access, b"{}".as_slice(), 400),
    ] {
        assert_eq!(
            owner
                .station_post(endpoint, body, auth, &mut bytes, &mut p)
                .status,
            status
        );
        assert!(owner.active() == Some(saved));
    }
    assert_eq!(
        owner
            .station_post(endpoint, request, access, &mut bytes, &mut p)
            .status,
        200
    );
    assert_eq!(bytes, [0; wifi_record::END + 1]);
    assert!(
        matches!(owner.station(&mut bytes,&mut p).unwrap(),Saved::Pending(s) if s.ssid()==b"x" && s.passphrase_len()==0)
    );
    assert!(matches!(
        owner.change_station(
            Change::Confirm(Station::new(b"z", b"").unwrap()),
            &mut bytes,
            &mut p
        ),
        Err(settings::Error::Conflict)
    ));
    let verified = owner
        .change_station(
            Change::Confirm(Station::new(b"x", b"").unwrap()),
            &mut bytes,
            &mut p,
        )
        .unwrap();
    assert_eq!(verified.generation, saved.generation + 2);
    assert!(
        matches!(owner.station(&mut bytes,&mut p).unwrap(),Saved::Verified(s) if s.ssid()==b"x")
    );
    assert_eq!(
        owner
            .station_post("/api/wifi/reset", b"", access, &mut bytes, &mut p)
            .status,
        200
    );
    let reset = owner.active().unwrap();
    assert_eq!(reset.generation, verified.generation + 1);
    assert!(reset.peer == saved.peer && reset.selection == saved.selection);
    let mut media = Media::new(&mut c).unwrap();
    bytes.fill(0);
    assert!(settings::load(&mut media, &mut p, Some(&mut bytes)).unwrap() == Some(reset));
    assert!(matches!(wifi_record::decode(&bytes), Some(Saved::Empty)));
    assert_eq!(bytes[wifi_record::END], 9);
    let mut store = Store::mount(&mut media, flash::FMT, flash::ID, &mut p, |root| {
        registration::last(root, flash::ID, 1) == Some(1)
    })
    .unwrap();
    let diag = store.diagnostics(&mut p).unwrap();
    assert_eq!(
        (diag.rejected, diag.last_rejection, diag.callbacks),
        (1, 8, 0)
    );
    store.read_page(0, &mut p).unwrap();
    let first = atomfast_core::raw::decode(&p[64..256]).unwrap();
    assert_eq!(
        (first.mono_us, first.meta.seq, first.meta.boot),
        (21_000_013, 1, 1)
    );
    let original = store.source(1, &mut p).unwrap();
    assert_eq!(original.config_revision, 1);
    let initial_events =
        registration::last(store.active_descriptor(&mut p).unwrap(), flash::ID, 8).unwrap();
    let mut last_mono = first.mono_us;
    // Cut each sector operation while publishing the previous boot boundary
    // and starting a new boot, including a completed write with lost reply.
    {
        let mut mount = |chip: &mut flash::Chip| {
            let radio = Task::restore(Mock::default(), reset.selection, reset.peer).unwrap();
            let mut startup = Owner::attach(
                Gateway::new(radio, Gap::default()),
                Media::new(chip).unwrap(),
                Some(reset),
            )
            .unwrap();
            let result = startup.open_local(volume, &mut pages, &mut d, &mut statuses, &mut p);
            result.is_ok()
        };
        let mut full = c.clone();
        assert!(mount(&mut full));
        assert!(full.n > c.n);
        for op in c.n + 1..=full.n {
            for limit in [0, 127, 2051, PAGE] {
                let mut torn = c.clone();
                torn.cut = op;
                torn.limit = limit;
                assert!(!mount(&mut torn));
                assert_eq!(torn.n, op);
                torn.cut = 0;
                // The last two publications each erase and program the
                // alternate root. A torn root must block further writes.
                let remaining = full.n - op;
                let damaged = match remaining {
                    3 | 1 => limit != 0,
                    2 | 0 => limit != PAGE,
                    _ => false,
                };
                assert_eq!(mount(&mut torn), !damaged, "op={op} limit={limit}");
                if damaged {
                    assert_eq!(torn.n, op);
                    let mut media = Media::new(&mut torn).unwrap();
                    let mut scratch = [0; PAGE];
                    let published = u64::from(remaining < 2);
                    let mut store =
                        Store::mount(&mut media, flash::FMT, flash::ID, &mut scratch, |root| {
                            registration::last(root, flash::ID, 1) == Some(1)
                                && registration::last(root, flash::ID, 8)
                                    == Some(initial_events + published)
                        })
                        .unwrap();
                    assert!(store.uncertain());
                    store.read_page(0, &mut scratch).unwrap();
                    assert_eq!(
                        atomfast_core::raw::decode(&scratch[64..256]).unwrap(),
                        first
                    );
                    continue;
                }
                let mut scratch = [0; PAGE];
                let mut media = Media::new(&mut torn).unwrap();
                let mut recovered =
                    Store::mount(&mut media, flash::FMT, flash::ID, &mut scratch, |root| {
                        registration::last(root, flash::ID, 1) == Some(1)
                            && registration::last(root, flash::ID, 8) == Some(initial_events + 1)
                    })
                    .unwrap();
                let gap = recovered.diagnostics(&mut scratch).unwrap();
                assert_eq!(
                    (gap.open_seq, gap.open_boot, gap.begin_us),
                    (initial_events + 1, 1, first.mono_us)
                );
            }
        }
    }
    // Crash while the first reading of boot 2 closes the preceding gap.
    // Every observable closure must have a durable matching reading.
    {
        let mut write_first = |chip: &mut flash::Chip, run: bool| {
            let radio =
                Task::restore(Mock(None, 0, 20, None), reset.selection, reset.peer).unwrap();
            let mut startup = Owner::attach(
                Gateway::new(radio, Gap::default()),
                Media::new(chip).unwrap(),
                Some(reset),
            )
            .unwrap();
            let mut owner = startup
                .open_local(volume, &mut pages, &mut d, &mut statuses, &mut p)
                .unwrap();
            if !run {
                return true;
            }
            for now in 0..8 {
                match owner.local_cycle(
                    now,
                    Buffer::Scratch(&mut bytes),
                    atomfast_gateway::runtime::LocalProfile {
                        first_dictionary: route.first_dictionary,
                        event_dictionary: route.event_dictionary,
                        targets: route.targets,
                    },
                    &mut d,
                    &mut statuses,
                    &mut p,
                ) {
                    Ok(Cycle::Reading(..)) => return true,
                    Err(_) => return false,
                    _ => (),
                }
            }
            panic!()
        };
        let mut base = c.clone();
        assert!(write_first(&mut base, false));
        let mut full = c.clone();
        assert!(write_first(&mut full, true));
        assert!(full.n > base.n);
        let mut saw_pending_close = false;
        for op in base.n + 1..=full.n {
            for limit in [0, 127, 2051, PAGE] {
                let mut torn = c.clone();
                torn.cut = op;
                torn.limit = limit;
                assert!(!write_first(&mut torn, true));
                assert_eq!(torn.n, op);
                torn.cut = 0;
                let mut scratch = [0; PAGE];
                let mut media = Media::new(&mut torn).unwrap();
                let mut store =
                    Store::mount(&mut media, flash::FMT, flash::ID, &mut scratch, |_| true)
                        .unwrap();
                let root = store.active_descriptor(&mut scratch).unwrap();
                let raw = registration::last(root, flash::ID, 1).unwrap();
                let count = registration::last(root, flash::ID, 8).unwrap() - initial_events;
                assert!(
                    matches!((raw, count), (1, 1) | (2, 1) | (2, 2)),
                    "op={op} limit={limit} raw={raw} events={count}"
                );
                if raw == 2 && count == 1 && !store.uncertain() {
                    saw_pending_close = true;
                    drop(store);
                    assert!(write_first(&mut torn, false));
                    let mut media = Media::new(&mut torn).unwrap();
                    let mut store =
                        Store::mount(&mut media, flash::FMT, flash::ID, &mut scratch, |_| true)
                            .unwrap();
                    let mut desc = [0; DESCRIPTOR];
                    let mut map = [0; PAGE];
                    let close = store
                        .event(initial_events + 2, &mut desc, &mut map, &mut scratch)
                        .unwrap();
                    assert_eq!((close[64], close[141]), (11, 22));
                    assert_eq!(&close[88..96], &1_000_013u64.to_le_bytes());
                    assert_eq!(&close[160..168], &(initial_events + 1).to_le_bytes());
                    let gap = store.diagnostics(&mut scratch).unwrap();
                    assert_eq!(
                        (gap.open_seq, gap.open_boot, gap.begin_us),
                        (initial_events + 3, 2, 1_000_013)
                    );
                }
            }
        }
        assert!(saw_pending_close);
    }
    for boot in 2..=66 {
        let mut media = Media::new(&mut c).unwrap();
        let mut active = settings::load(&mut media, &mut p, Some(&mut bytes))
            .unwrap()
            .unwrap();
        if (4..=5).contains(&boot) {
            // Simulate another committed selection and then re-select the first instrument.
            let mut peer = reset.peer.unwrap();
            if boot == 4 {
                peer.address[5] ^= 1;
            }
            assert!(atomfast_gateway::selection_record::encode(
                &mut bytes,
                Selection {
                    device: Some(peer.device()),
                    revision: active.selection.revision + 1
                },
                Some(peer)
            ));
            active = settings::commit(&mut media, active.generation, &bytes, &mut p).unwrap();
        }
        if (6..=65).contains(&boot) {
            bytes[wifi_record::END] = boot as u8;
            active = settings::commit(&mut media, active.generation, &bytes, &mut p).unwrap();
        }
        let index = if boot <= 3 {
            2
        } else {
            (boot as u32 - 1).min(64)
        };
        let source = if boot == 4 {
            original.source_id + 1
        } else {
            original.source_id
        };
        let radio = Task::restore(
            Mock(None, 0, if boot == 2 { 20 } else { 0 }, None),
            active.selection,
            active.peer,
        )
        .unwrap();
        let mut startup =
            Owner::attach(Gateway::new(radio, Gap::default()), media, Some(active)).unwrap();
        let mut owner = startup
            .open_local(volume, &mut pages, &mut d, &mut statuses, &mut p)
            .unwrap();
        assert_eq!(owner.boot(), boot);
        let mut wrote = false;
        for now in 0..8 {
            let result = owner
                .local_cycle(
                    now,
                    Buffer::Scratch(&mut bytes),
                    atomfast_gateway::runtime::LocalProfile {
                        first_dictionary: route.first_dictionary,
                        event_dictionary: route.event_dictionary,
                        targets: route.targets,
                    },
                    &mut d,
                    &mut statuses,
                    &mut p,
                )
                .unwrap();
            if let Cycle::Reading(_, atomfast_gateway::raw_writer::Receipt::Written) = result {
                wrote = true;
                break;
            }
        }
        assert!(wrote);
        if boot == 66 {
            // The mock releases on its next poll. A live session may not be
            // mistaken for a completed restart drain.
            assert!(!owner.drain_for_restart());
            assert!(matches!(
                owner.turn(10, Buffer::Scratch(&mut bytes), &mut p),
                Ok(Output::Link(Step::Radio(Action::Released)))
            ));
            assert!(owner.drain_for_restart());
        }

        assert_eq!(owner.local_records(), boot as u32);
        assert_eq!(owner.source_room(), 64 - index as usize);
        if index >= 63 {
            let response = owner.station_post("/api/connect", request, access, &mut bytes, &mut p);
            assert_eq!(response.json, br#"{"error":"catalog_full"}"#);
            assert_eq!(response.status, 409);
            assert!(owner.active() == Some(active));
        }
        if index == 64 {
            assert_eq!(
                owner
                    .station_post("/api/wifi/reset", b"", access, &mut bytes, &mut p)
                    .status,
                409
            );
            assert_eq!(
                owner.post(11, MANUAL, req, access.command).body(),
                br#"{"error":"catalog_full"}"#
            );
            assert!(owner.active() == Some(active));
        }
        let mut media = Media::new(&mut c).unwrap();
        let mut store = Store::mount(&mut media, flash::FMT, flash::ID, &mut p, |root| {
            registration::last(root, flash::ID, 1) == Some(boot)
        })
        .unwrap();
        // Boot clocks are independent. The prior coverage boundary and
        // the first new packet must be separate events joined by sequence.
        let start_seq = initial_events + 2 * (boot - 2) + 1;
        let begin = store
            .event(start_seq, &mut d, &mut statuses, &mut p)
            .unwrap();
        let close = store
            .event(start_seq + 1, &mut d, &mut statuses, &mut p)
            .unwrap();
        let wide = |row: &[u8], offset: usize| {
            u64::from_le_bytes(row[offset..offset + 8].try_into().unwrap())
        };
        assert_eq!(
            (begin[64], begin[141], wide(&begin, 24), wide(&begin, 152)),
            (9, 5, boot - 1, boot - 1)
        );
        assert_eq!((wide(&begin, 80), wide(&begin, 32)), (last_mono, last_mono));
        assert_eq!(
            (close[64], close[141], wide(&close, 24), wide(&close, 152)),
            (11, 22, boot, boot)
        );
        assert_eq!(wide(&close, 160), start_seq);
        assert_eq!(wide(&close, 80), 0);
        assert_eq!(&begin[184..], &[0; 8]);
        assert_eq!(&close[184..], &[0; 8]);
        assert_eq!(store.diagnostics(&mut p).unwrap().open_seq, 0);
        assert_eq!(registration::last(&d, flash::ID, 8), Some(start_seq + 1));
        last_mono = wide(&close, 88);
        assert_eq!(last_mono, wide(&close, 32));
        if boot == 2 {
            assert!(last_mono < first.mono_us);
        }
        assert!(store.source(1, &mut p).unwrap() == original);
        let latest = store.source(2, &mut p).unwrap();
        assert_eq!(latest.config_revision, reset.generation);
        assert_eq!(latest.source_id, original.source_id);
        assert_eq!(latest.dictionary_revision, original.dictionary_revision + 1);
        let current = store.source(index, &mut p).unwrap();
        assert_eq!(current.source_id, source);
        assert_eq!(current.device, active.peer.unwrap().device());
        assert_eq!(current.config_revision, active.generation);
        assert_eq!(
            current.dictionary_revision,
            original.dictionary_revision + u64::from(index) - 1
        );
        assert!(store.source(index + 1, &mut p).is_err());
        use atomfast_gateway::{afm_store::Error as StoreError, catalog::Source};
        for wrong in [
            Source {
                device: latest.device + 1,
                ..latest
            },
            Source {
                source_id: latest.source_id + 1,
                ..latest
            },
            Source {
                source_revision: latest.source_revision + 1,
                ..latest
            },
        ] {
            assert_eq!(
                store.local_revision(wrong, route.event_dictionary, &mut d, &mut p),
                Err(StoreError::Conflict)
            );
        }
        assert_eq!(
            store.local_revision(latest, latest.dictionary_revision, &mut d, &mut p),
            Err(StoreError::Conflict)
        );
        store.read_page(((boot - 1) / 21) as u16, &mut p).unwrap();
        let i = 64 + (boot as usize - 1) % 21 * 192;
        let raw = atomfast_core::raw::decode(&p[i..i + 192]).unwrap();
        assert_eq!(
            (
                raw.meta.seq,
                raw.meta.boot,
                raw.meta.dictionary_index,
                raw.meta.config_revision
            ),
            (boot, boot, index, active.generation)
        );
    }
}

#[test]
fn network_commit_reports_only_durable_results() {
    fn attempt(cut: usize, limit: usize) -> (usize, u16) {
        use atomfast_gateway::{
            http::Access,
            runtime::Owner,
            wifi_record::{self, Saved},
        };
        let (gateway, _) = setup();
        let mut c = flash::Chip {
            cut,
            limit,
            ..Default::default()
        };
        use atomfast_gateway::{
            afm_store::{status, Store, DESCRIPTOR},
            placement::{PageSummary, PAGES},
            registration,
        };
        let binding = status::Binding {
            target: [2; 24],
            database_generation: 1,
            revision: 1,
            medium: [3; 16],
        };
        let mut pages = vec![PageSummary::default(); PAGES];
        let mut statuses = [0; PAGE];
        let mut d = [0; DESCRIPTOR];
        assert!(status::initialize(&mut d, binding));
        assert!(registration::initialize(&mut d, flash::ID));
        assert!(atomfast_gateway::catalog::initialize(&mut d));
        let mut media = Media::new(&mut c).unwrap();
        Store::provision(&mut media, flash::FMT, flash::ID, &d, &mut [0; PAGE]).unwrap();
        let mut startup = Owner::attach(gateway, media, None).unwrap();
        let mut owner = startup
            .open(
                flash::FMT,
                flash::ID,
                binding,
                &mut pages,
                &mut d,
                &mut statuses,
                &mut [0; PAGE],
                |_| true,
                |_| false,
            )
            .unwrap();
        assert_eq!(owner.boot(), 1);
        let mut p = [0; PAGE];
        let mut work = [0; wifi_record::END];
        let response = owner.station_post(
            "/api/connect",
            br#"{"ssid":"example","pass":"12345678"}"#,
            Access {
                authorized: true,
                command: USER,
            },
            &mut work,
            &mut p,
        );
        let mut media = Media::new(&mut c).unwrap();
        let result = settings::load(&mut media, &mut p, Some(&mut work));
        if response.status == 200 {
            assert_eq!(result.unwrap().unwrap().generation, 1);
            assert!(
                matches!(wifi_record::decode(&work),Some(Saved::Pending(v)) if v.ssid()==b"example"&&v.passphrase_len()==8)
            );
        } else {
            assert!(matches!(result, Err(settings::Error::Uncertain) | Ok(None)));
        }
        (c.n, response.status)
    }
    let (last, status) = attempt(0, 0);
    assert_eq!(status, 200);
    for cut in last - 3..=last {
        assert_eq!(attempt(cut, 27).1, 503);
    }
    assert_eq!(attempt(last, PAGE).1, 200);
}

#[test]
fn live_commands_follow_durable_samples_and_preserve_pause() {
    live_scenario(1)
}
#[test]
fn timed_measurement_finishes_without_next_packet() {
    live_scenario(2)
}
#[test]
fn disconnect_stops_the_attempt_and_waits_for_source() {
    live_scenario(3)
}
#[test]
fn reboot_keeps_raw_and_measurement_together() {
    live_scenario(4)
}

#[test]
fn reboot_keeps_final_target_packet_with_completed_attempt() {
    live_scenario(5)
}

// Capture both sides of the first publication containing raw sequence 2.
struct Trace<'a>(&'a mut flash::Chip, &'a mut Vec<flash::Chip>, u8);
impl atomfast_gateway::media::Flash for Trace<'_> {
    type Error = ();
    fn check_s1(&mut self, n: u32, p: atomfast_gateway::media::Partition) -> Result<(), ()> {
        self.0.check_s1(n, p)
    }
    fn read(
        &mut self,
        p: atomfast_gateway::media::Partition,
        o: u32,
        b: &mut [u8],
    ) -> Result<(), ()> {
        self.0.read(p, o, b)
    }
    fn erase_sector(&mut self, p: atomfast_gateway::media::Partition, o: u32) -> Result<(), ()> {
        if self.1.len() < 2 && matches!(p.base+o, x if x==7675*4096 || x==7676*4096) {
            self.1.clear();
            self.1.push(self.0.clone());
        }
        self.0.erase_sector(p, o)
    }
    fn program(
        &mut self,
        p: atomfast_gateway::media::Partition,
        o: u32,
        b: &[u8],
    ) -> Result<(), ()> {
        self.0.program(p, o, b)?;
        if self.2 == 17
            && self.1.len() >= 3
            && ((self.1.len() == 3 && b.starts_with(b"M1PC") && b[40..48] != [0; 8])
                || (self.1.len() == 4 && b.starts_with(b"M1MJ"))
                || (self.1.len() == 5 && b.starts_with(b"M1RT")))
        {
            self.1.push(self.0.clone());
        }
        if self.2 == 15 && self.1.len() == 3 && b.starts_with(b"M1MJ") {
            // Diagnostic was logged but updating measurement coverage failed.
            self.2 = 0;
            return Err(());
        }
        if self.2 == 9 && b.starts_with(b"M1MJ") && b[40..48] == 1u64.to_le_bytes() {
            // Interrupt record prepared, index write failed before publication.
            self.2 = 0;
            return Err(());
        }
        if self.1.len() == 1
            && matches!(p.base+o, x if x==7675*4096 || x==7676*4096)
            && atomfast_gateway::registration::last(b[64..].try_into().unwrap(), flash::ID, 1)
                == Some(2)
        {
            if self.2 == 8 {
                // Unknown outcome: root programmed but hardware reports failure.
                self.2 = 0;
                return Err(());
            }
            let mut torn = self.0.clone();
            torn.pages.get_mut(&(p.base + o)).unwrap()[2048..].fill(255);
            self.1.push(self.0.clone());
            self.1.push(torn);
        }
        Ok(())
    }
}
// Force the measurement deadline past u64::MAX while keeping raw arrivals ordered.
fn offset(scenario: u8) -> u64 {
    if matches!(scenario, 6 | 7 | 9 | 10) {
        u64::MAX - 30_000_000
    } else {
        0
    }
}
#[test]
fn isolation_packet_deadline_overflow() {
    live_scenario(6)
}
#[test]
fn isolation_idle_deadline_overflow() {
    live_scenario(7)
}
#[test]
fn isolation_uncertain_raw_publication_is_fatal() {
    live_scenario(8)
}
#[test]
fn isolation_interrupt_storage_failure_is_fatal() {
    live_scenario(9)
}
#[test]
fn isolation_waiting_deadline_has_no_phantom_attempt() {
    live_scenario(10)
}
#[test]
fn coverage_queue_loss_with_regular_arrivals() {
    live_scenario(11)
}
#[test]
fn coverage_bad_payload_with_regular_arrivals() {
    live_scenario(12)
}
#[test]
fn coverage_foreign_payload_does_not_invalidate() {
    live_scenario(13)
}
#[test]
fn coverage_overflow_discovered_at_deadline() {
    live_scenario(14)
}
#[test]
fn coverage_no_ack_on_checkpoint_failure() {
    live_scenario(15)
}
#[test]
fn history_pair_87_after_reboot() {
    live_scenario(16)
}
#[test]
fn late_reading_gap_survives_cut_at_raw_publication() {
    live_scenario(21)
}
fn live_scenario(scenario: u8) {
    exercise_live(scenario, false)
}
#[test]
fn journal_save_idempotent_after_reboot() {
    exercise_live(16, true)
}
fn exercise_live(scenario: u8, save_history: bool) {
    use atomfast_gateway::{
        afm_store::{measure_store::checkpoint::MAX_SEGMENTS, status::Binding, Store, DESCRIPTOR},
        http::Access,
        placement::{PageSummary, PAGES},
        runtime::{Buffer, Cycle, LocalProfile, Owner},
        volume::Volume,
        wifi_record,
    };
    let t = Task::restore(
        Mock(None, 0, scenario, None),
        Selection {
            revision: 0,
            device: None,
        },
        None,
    )
    .unwrap();
    let mut chip = flash::Chip::default();
    let mut pages = vec![PageSummary::default(); PAGES];
    let mut trail = vec![atomfast_core::measurement::Segment::default(); MAX_SEGMENTS];
    let (mut d, mut m, mut p) = ([0; DESCRIPTOR], [0; PAGE], [0; PAGE]);
    let volume = Volume {
        accounting_area: Some([21; 24]),
        board: [2; 6],
        instance: flash::ID,
        binding: Binding {
            target: [0; 24],
            database_generation: 0,
            revision: 1,
            medium: [3; 16],
        },
    };
    let mut snapshots = Vec::new();
    let mut media = Media::new(Trace(
        &mut chip,
        &mut snapshots,
        if save_history { 17 } else { scenario },
    ))
    .unwrap();
    volume.prepare(&mut media, &mut d, &mut p).unwrap();
    let mut startup = Owner::attach(Gateway::new(t, Gap::default()), media, None).unwrap();
    let mut owner = startup
        .open_local(volume, &mut pages, &mut d, &mut m, &mut p)
        .unwrap();
    assert!(owner.attach_segments(&mut trail));
    let mut bytes = wifi_record::initial();
    let profile = LocalProfile {
        first_dictionary: 1,
        event_dictionary: 2,
        targets: [97965, 0, 0],
    };
    let access = Access {
        authorized: true,
        command: USER,
    };
    let mut buf = [0; 128];
    let start = "/api/meas/start";
    let req: &[u8] = if scenario == 16 {
        br#"{"n":2,"t_s":10}"#
    } else if matches!(scenario, 11..=15) {
        br#"{"n":1,"t_s":10,"lost_max":60,"retry_invalid":false}"#
    } else if scenario == 10 {
        br#"{"start_mode":"delay","delay_s":1,"n":1,"t_s":10}"#
    } else if scenario == 5 {
        br#"{"stop_mode":"sigma","eps_pct":20,"t_min_s":1}"#
    } else {
        br#"{"n":1,"t_s":10}"#
    };
    let id = br#"{"id":1}"#;
    macro_rules! post {
        ($now:expr,$path:expr,$body:expr,$auth:expr) => {
            owner
                .measurement_post($now, $path, $body, $auth, &mut d, &mut m, &mut p, &mut buf)
                .status
        };
    }
    assert_eq!(post!(0, start, req, access), 409);
    assert_eq!(
        owner
            .post(1, MANUAL, br#"{"addr":"010203040506","atype":0}"#, USER)
            .status,
        200
    );
    for i in 2..10 {
        let b = if owner.active().is_some() {
            Buffer::Scratch(&mut bytes)
        } else {
            Buffer::Initial(&mut bytes)
        };
        if matches!(
            owner
                .local_cycle(i, b, profile, &mut d, &mut m, &mut p)
                .unwrap(),
            Cycle::Reading(..)
        ) {
            break;
        }
    }
    let now = offset(scenario) + 21_000_014;
    if scenario == 21 {
        assert!(matches!(
            owner
                .local_cycle(
                    now + 7_000_000,
                    Buffer::Scratch(&mut bytes),
                    profile,
                    &mut d,
                    &mut m,
                    &mut p
                )
                .unwrap(),
            Cycle::Reading(..)
        ));
        drop(owner);
        drop(startup);
        assert_eq!(snapshots.len(), 3);
        for (n, copy) in snapshots
            .iter_mut()
            .chain(core::iter::once(&mut chip))
            .enumerate()
        {
            let mut media = Media::new(copy).unwrap();
            let mut store =
                Store::mount(&mut media, flash::FMT, flash::ID, &mut p, |_| true).unwrap();
            let gap = store.diagnostics(&mut p).unwrap();
            let published = matches!(n, 1 | 3);
            let root = store.active_descriptor(&mut p).unwrap();
            assert_eq!(
                atomfast_gateway::registration::last(root, flash::ID, 1),
                Some(1 + u64::from(published))
            );
            let last = atomfast_gateway::registration::last(root, flash::ID, 8).unwrap();
            if n != 3 {
                assert_eq!(
                    (gap.open_boot, gap.begin_us, gap.open_seq),
                    (1, 27_000_013, last),
                    "cut {n}"
                );
            } else {
                assert_eq!(gap.open_seq, 0);
            }
            let opening = last - u64::from(n == 3);
            assert_eq!(store.uncertain(), n == 2, "cut {n}");
            assert!(opening > 0);
            drop(store);
            let j = atomfast_gateway::cold::Journal::open(
                &mut media,
                flash::FMT,
                flash::ID,
                volume.binding,
                &mut pages,
                &mut d,
                &mut m,
                &mut p,
                |_| true,
                |_| true,
            );
            if n == 2 {
                // A torn root must inhibit writes even when a prior root is readable.
                assert!(matches!(
                    j,
                    Err(atomfast_gateway::placement::Failure::Storage(
                        atomfast_gateway::afm_store::Error::Uncertain
                    ))
                ));
                continue;
            }
            drop(j.unwrap());
            let mut store =
                Store::mount(&mut media, flash::FMT, flash::ID, &mut p, |_| true).unwrap();
            let start = store.event(opening, &mut d, &mut m, &mut p).unwrap();
            assert_eq!((start[64], start[141]), (5, 5));
            let wide = |row: &[u8], k: usize| u64::from_le_bytes(row[k..k + 8].try_into().unwrap());
            assert_eq!(wide(&start, 80), 27_000_013);
            let recovered = store.diagnostics(&mut p).unwrap();
            assert_eq!(recovered.open_seq, opening + if published { 2 } else { 0 });
            if published {
                let end = store.event(opening + 1, &mut d, &mut m, &mut p).unwrap();
                assert_eq!((end[64], end[141], wide(&end, 160)), (11, 23, opening));
                assert_eq!((wide(&end, 80), wide(&end, 88)), (27_000_013, 28_000_013));
            }
        }
        return;
    }
    if scenario == 1 {
        let mut reply = [0; 128];
        assert_eq!(
            owner
                .time_post(
                    now,
                    br#"{"epoch_ms":1700000000000,"manual":true}"#,
                    access,
                    &mut d,
                    &mut p,
                    &mut reply
                )
                .status,
            200
        );
    }
    assert_eq!(
        post!(
            now,
            start,
            req,
            Access {
                authorized: false,
                ..access
            }
        ),
        401
    );
    assert_eq!(
        post!(
            now,
            start,
            req,
            Access {
                command: Context {
                    csrf_verified: false,
                    ..USER
                },
                ..access
            }
        ),
        403
    );
    macro_rules! runs {
        () => {{
            let mut dst = [0; 4096];
            let mut index = vec![0; atomfast_gateway::settings::CAPACITY];
            let resp = owner.measurement_results(
                now,
                "/api/meas",
                &[],
                access,
                &mut d,
                &mut m,
                &mut p,
                &mut index,
                &mut dst,
            );
            assert_eq!(resp.status, 200);
            serde_json::from_slice::<serde_json::Value>(resp.json).unwrap()
        }};
    }
    if scenario == 16 {
        let v = runs!();
        assert_eq!(v["active_id"], 0);
        assert!(v["now_utc"].is_null());
        assert!(v["runs"].as_array().unwrap().is_empty());
    }
    assert_eq!(post!(now, start, req, access), 200);
    assert_eq!(post!(now, start, req, access), 409);
    assert_eq!(
        owner
            .measure_state()
            .unwrap()
            .progress
            .unwrap_or_default()
            .packets,
        0
    );
    assert_eq!(
        owner.post(now, FORGET, br#"{"confirm":true}"#, USER).status,
        409
    );
    if scenario == 16 {
        let v = runs!();
        assert_eq!(v["active_id"], 1);
        assert_eq!(v["runs"][0]["res_n"], 0);
        assert_eq!(v["runs"][0]["id"], 1);
        let mut dst = [0; 4096];
        let mut index = vec![0; atomfast_gateway::settings::CAPACITY];
        let result = owner.measurement_results(
            now,
            "/api/meas/results",
            &[],
            access,
            &mut d,
            &mut m,
            &mut p,
            &mut index,
            &mut dst,
        );
        assert_eq!(result.status, 200);
        let mut pending = None;
        for i in 1..=11 {
            owner
                .local_cycle(
                    now + i * 2_000_000,
                    Buffer::Scratch(&mut bytes),
                    profile,
                    &mut d,
                    &mut m,
                    &mut p,
                )
                .unwrap();

            if i == 6 {
                // Row 1 is durable. The first packet of window 2 has arrived.
                assert_eq!(
                    owner
                        .results_step(
                            now,
                            &mut pending,
                            "/api/meas/results",
                            &[],
                            access,
                            &mut d,
                            &mut m,
                            &mut p,
                            &mut index,
                            &mut dst
                        )
                        .unwrap(),
                    None
                );
            }
        }
        // The same page has grown and moved during subsequent radio turns.
        // A live query with implicit id still refers to its original run.
        let used = owner
            .results_step(
                now,
                &mut pending,
                "/api/meas/results",
                &[],
                access,
                &mut d,
                &mut m,
                &mut p,
                &mut index,
                &mut dst,
            )
            .unwrap()
            .unwrap();
        let prior: serde_json::Value = serde_json::from_slice(&dst[..used]).unwrap();
        assert_eq!(prior["run"]["res_n"], 1);
        assert_eq!(prior["sum"]["counts"], 190);
        assert_eq!(prior["live"]["npk"], 1);
        assert_eq!(prior["rows"][0]["i"], 1);
        assert!(!owner.measuring());
        let v = runs!();
        assert_eq!(v["runs"][0]["state"], "COMPLETE");
        let t = now + 22_000_000;
        let set = br#"{"epoch_ms":1700000000000,"manual":true}"#;
        let calendar = br#"{"start_mode":"at","start_at":1700000004,"n":1,"t_s":10}"#;
        let mut response = [0; 128];
        let no_csrf = Access {
            command: Context {
                csrf_verified: false,
                ..USER
            },
            ..access
        };
        assert_eq!(
            owner
                .time_post(t, set, no_csrf, &mut d, &mut p, &mut response)
                .status,
            403
        );
        assert_eq!(
            owner
                .time_post(t, b"{}", access, &mut d, &mut p, &mut response)
                .status,
            400
        );
        assert_eq!(post!(t, start, calendar, access), 409);
        let ok = owner.time_post(t, set, access, &mut d, &mut p, &mut response);
        assert_eq!(ok.status, 200);
        assert_eq!(
            ok.json,
            br#"{"ok":true,"accepted":true,"source":"manual","sntp":false}"#
        );
        let auto = owner.time_post(
            t,
            br#"{"epoch_ms":1700000005999}"#,
            access,
            &mut d,
            &mut p,
            &mut response,
        );
        assert_eq!(
            auto.json,
            br#"{"ok":true,"accepted":false,"source":"manual","sntp":false}"#
        );
        assert_eq!(post!(t + 1, start, calendar, access), 200);
        let resp = owner.measurement_results(
            t + 1,
            "/api/meas",
            &[],
            access,
            &mut d,
            &mut m,
            &mut p,
            &mut index,
            &mut dst,
        );
        let v: serde_json::Value = serde_json::from_slice(resp.json).unwrap();
        assert_eq!(v["time_quality"], "browser");
        assert_eq!(v["time_source"], "manual");
        assert_eq!(v["now_utc"], 1700000000);
        assert_eq!(v["runs"][1]["state"], "WAIT");

        assert_eq!(v["active_id"], 2);
        assert_eq!(v["runs"][1]["res_n"], 0);
        let mut between = None;
        let mut frozen_response = vec![0; 4096];
        let path = "/api/meas/journal?from=1700000000&to=1700000004";
        for i in 12..=19 {
            owner
                .local_cycle(
                    now + i * 2_000_000,
                    Buffer::Scratch(&mut bytes),
                    profile,
                    &mut d,
                    &mut m,
                    &mut p,
                )
                .unwrap();
            // Capture precedes the poll by one microsecond, including at the UTC deadline.
            if i == 12 || i == 13 {
                assert_eq!(
                    owner.measure_state().unwrap().phase,
                    atomfast_core::measurement::Phase::Calendar
                );
            }
            if i == 14 {
                assert!(owner
                    .journal_step(
                        t + 6_000_000,
                        &mut between,
                        path,
                        &[],
                        access,
                        &mut d,
                        &mut p,
                        &mut frozen_response
                    )
                    .is_none());
                assert_eq!(
                    owner.measure_state().unwrap().phase,
                    atomfast_core::measurement::Phase::Active
                );
            }
            if i == 15 {
                let (code, length) = owner
                    .journal_step(
                        t + 8_000_000,
                        &mut between,
                        path,
                        &[],
                        access,
                        &mut d,
                        &mut p,
                        &mut frozen_response,
                    )
                    .unwrap();
                assert_eq!(code, 200);
                let mut job = None;
                let mut tmp = vec![0; 4096];
                let at = t + 8_000_000;
                macro_rules! preview {
                    ($uri:expr,$access:expr) => {
                        owner.journal_step(
                            at,
                            &mut job,
                            $uri,
                            &[],
                            $access,
                            &mut d,
                            &mut p,
                            &mut tmp,
                        )
                    };
                }
                assert_eq!(
                    preview!(
                        path,
                        atomfast_gateway::http::Access {
                            authorized: false,
                            ..access
                        }
                    )
                    .unwrap()
                    .0,
                    401
                );
                assert_eq!(
                    preview!("/api/meas/journal?from=1&to=1", access).unwrap().0,
                    400
                );
                assert_eq!(
                    preview!("/api/meas/journal?from=1&to=2&from=0", access)
                        .unwrap()
                        .0,
                    400
                );
                assert!(preview!(path, access).is_none());
                let (code, n) = preview!(path, access).unwrap();
                let json = serde_json::from_slice::<serde_json::Value>(&tmp[..n]).unwrap();
                assert_eq!(code, 200, "{json}");
                assert_eq!(json["res"]["npk"], 2);
                assert_eq!(json["res"]["t_ms"], 4000);
                assert_eq!(json["token"].as_str().unwrap().len(), 64);
                assert_eq!(&frozen_response[..length], &tmp[..n]);
                assert!(preview!(path, access).is_none());
                // Moving UTC back across the start must not reset the active window.
                assert_eq!(
                    owner
                        .time_post(t + 8_000_001, set, access, &mut d, &mut p, &mut response)
                        .status,
                    200
                );
                assert_eq!(preview!(path, access).unwrap().0, 409);
                assert!(core::str::from_utf8(&tmp[..32])
                    .unwrap_or("")
                    .contains("changed"));
                let (code, n) = owner
                    .journal_step(
                        at + 5_000_000,
                        &mut job,
                        path,
                        &[],
                        access,
                        &mut d,
                        &mut p,
                        &mut tmp,
                    )
                    .unwrap();
                assert_eq!(code, 409);
                assert!(core::str::from_utf8(&tmp[..n])
                    .unwrap()
                    .contains("ambiguous"));
            }
        }
        assert!(!owner.measuring());
        let mut command = Vec::new();
        let mut digest = String::new();
        let name = "Замер \"R\" \\ 1\n";
        if save_history {
            for i in 20..=22 {
                owner
                    .local_cycle(
                        now + i * 2_000_000,
                        Buffer::Scratch(&mut bytes),
                        profile,
                        &mut d,
                        &mut m,
                        &mut p,
                    )
                    .unwrap();
            }
            let at = t + 22_000_000;
            let path = "/api/meas/journal?from=1700000009&to=1700000013";
            let mut job = None;
            let mut tmp = vec![0; 4096];
            let mut read =
                || owner.journal_step(at, &mut job, path, &[], access, &mut d, &mut p, &mut tmp);
            assert!(read().is_none());
            let (status, n) = read().unwrap();
            let json: serde_json::Value = serde_json::from_slice(&tmp[..n]).unwrap();
            assert_eq!(status, 200, "{json}");
            assert_eq!(json["res"]["npk"], 2);
            assert_eq!(json["from"], 1700000009);
            assert_eq!(json["to"], 1700000013);
            assert_eq!(json["res"]["lost"], 0);
            assert_eq!(json["res"]["cps"].as_f64(), Some(19.0));
            assert_eq!(json["gaps"], 0);
            assert_eq!(json["input_versions_sha256"].as_str().unwrap().len(), 64);
            digest.push_str(json["input_versions_sha256"].as_str().unwrap());
            let make = |token: &str| {
                serde_json::to_vec(&serde_json::json!({"command_id":77,"name":name,"from":1700000009,"to":1700000013,"token":token})).unwrap()
            };
            command = make(json["token"].as_str().unwrap());
            macro_rules! save {
                ($body:expr,$auth:expr) => {
                    owner.journal_save_step(
                        at, &mut job, $body, $auth, &mut d, &mut m, &mut p, &mut tmp,
                    )
                };
            }
            assert_eq!(save!(&command, no_csrf).unwrap().0, 403);
            assert_eq!(save!(b"{}", access).unwrap().0, 400);
            let wrong = make(&"0".repeat(64));
            assert!(save!(&wrong, access).is_none());
            assert_eq!(save!(&wrong, access).unwrap().0, 409);
            assert!(save!(&command, access).is_none());
            let at = at + 2_000_000;
            assert!(matches!(
                owner
                    .local_cycle(
                        at,
                        Buffer::Scratch(&mut bytes),
                        profile,
                        &mut d,
                        &mut m,
                        &mut p
                    )
                    .unwrap(),
                Cycle::Reading(..)
            ));
            let (status, n) = owner
                .journal_save_step(
                    at, &mut job, &command, access, &mut d, &mut m, &mut p, &mut tmp,
                )
                .unwrap();
            assert_eq!(status, 200, "{}", String::from_utf8_lossy(&tmp[..n]));
            assert_eq!(&tmp[..n], br#"{"ok":true,"id":3}"#);
            assert_eq!(save!(&command, access), Some((200, n)));
            assert_eq!(save!(&wrong, access).unwrap().0, 409);
            for n in 1..=126 {
                let response =
                    owner.time_post(at + n * 1_000_000, set, access, &mut d, &mut p, &mut tmp);
                assert_eq!(response.status, 200);
            }
        }
        let active = owner.active().unwrap();
        drop(owner);
        drop(startup);
        if save_history {
            assert_eq!(snapshots.len(), 6);
            // Make the stored plan one second longer without changing the
            // attempt. All linked page checksums are deliberately consistent.
            {
                fn reseal(p: &mut [u8; 4096]) -> [u8; 4] {
                    let crc = atomfast_core::afm::page_crc(p).to_le_bytes();
                    p[60..64].copy_from_slice(&crc);
                    crc
                }
                let mut bad = snapshots[5].clone();
                let page = bad
                    .pages
                    .values_mut()
                    .find(|p| &p[..4] == b"M1PC" && p[40] != 0)
                    .unwrap();
                let i = page[40].trailing_zeros() as usize;
                let at = 64 + 80 * i + 32;
                assert_eq!(&page[at..at + 8], &1700000013u64.to_le_bytes());
                page[at..at + 8].copy_from_slice(&1700000014u64.to_le_bytes());
                let crc = reseal(page);
                let map = bad
                    .pages
                    .values_mut()
                    .find(|p| &p[..4] == b"M1MJ" && p[40] == 4)
                    .unwrap();
                map[3885..3889].copy_from_slice(&crc);
                let crc = reseal(map);
                let root = bad
                    .pages
                    .values_mut()
                    .filter(|p| &p[..4] == b"M1RT")
                    .max_by_key(|p| u64::from_le_bytes(p[32..40].try_into().unwrap()))
                    .unwrap();
                root[4092..].copy_from_slice(&crc);
                reseal(root);
                let before = bad.n;
                let medium = Media::new(&mut bad).unwrap();
                let radio = Task::restore(Mock::default(), active.selection, active.peer).unwrap();
                let mut restart =
                    Owner::attach(Gateway::new(radio, Gap::default()), medium, Some(active))
                        .unwrap();
                assert!(restart
                    .open_local(volume, &mut pages, &mut d, &mut m, &mut p)
                    .is_err());
                drop(restart);
                assert_eq!(bad.n, before);
            }
            for (i, copy) in snapshots.iter_mut().skip(3).enumerate() {
                let medium = Media::new(copy).unwrap();
                let radio = Task::restore(Mock::default(), active.selection, active.peer).unwrap();
                let mut restart =
                    Owner::attach(Gateway::new(radio, Gap::default()), medium, Some(active))
                        .unwrap();
                let mut restored = restart
                    .open_local(volume, &mut pages, &mut d, &mut m, &mut p)
                    .unwrap();
                let response = restored.measurement_results(
                    1,
                    "/api/meas/results?id=3",
                    &[],
                    access,
                    &mut d,
                    &mut m,
                    &mut p,
                    &mut index,
                    &mut dst,
                );
                assert_eq!(response.status, if i == 2 { 200 } else { 404 });
                let mut resumed = None;
                let (status, n) = restored
                    .journal_save_step(
                        1,
                        &mut resumed,
                        &command,
                        access,
                        &mut d,
                        &mut m,
                        &mut p,
                        &mut dst,
                    )
                    .unwrap();
                if i == 2 {
                    assert_eq!(status, 200);
                    assert_eq!(&dst[..n], br#"{"ok":true,"id":3}"#);
                } else {
                    assert_eq!(status, 409)
                }
            }
        }
        let media = Media::new(&mut chip).unwrap();
        let radio = Task::restore(Mock::default(), active.selection, active.peer).unwrap();
        let mut boot =
            Owner::attach(Gateway::new(radio, Gap::default()), media, Some(active)).unwrap();
        let mut owner = boot
            .open_local(volume, &mut pages, &mut d, &mut m, &mut p)
            .unwrap();
        if save_history {
            let mut job = None;
            let (status, n) = owner
                .journal_save_step(
                    1, &mut job, &command, access, &mut d, &mut m, &mut p, &mut dst,
                )
                .unwrap();
            assert_eq!(status, 200);
            assert_eq!(&dst[..n], br#"{"ok":true,"id":3}"#);
            let r = owner.measurement_results(
                1,
                "/api/meas/results?id=3",
                &[],
                access,
                &mut d,
                &mut m,
                &mut p,
                &mut index,
                &mut dst,
            );
            assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(r.json));
            let value: serde_json::Value = serde_json::from_slice(r.json).unwrap();
            assert_eq!(value["rows"].as_array().unwrap().len(), 1);
            let row = &value["rows"][0];
            assert_eq!(row["npk"], 2);
            assert_eq!(row["counts"], 76);
            assert_eq!(row["end_utc_us"], 1700000013000000i64);
            assert_eq!(row["t0_utc_us"], 1700000009000000i64);
            assert_eq!(row["stop_reason"], "history_end");
            assert_eq!(value["run"]["input_versions_sha256"], digest);
            assert_eq!(value["run"]["history_stream"], 1);
            assert_eq!(value["run"]["input_reverified"], false);
            assert_eq!(value["run"]["from"], 1700000009);
            assert_eq!(value["run"]["to"], 1700000013);
            assert_eq!(value["run"]["name"], name);
            assert_eq!(row.get("t0_clock_revision"), Some(&serde_json::Value::Null));
            let mut output = vec![0; 32768];
            let reply = owner.time_log(access, &mut d, &mut p, &mut output);
            let epochs: serde_json::Value = serde_json::from_slice(reply.json).unwrap();
            assert_eq!(epochs["dropped"], 2);
            let live = owner.measurement_results(
                1,
                "/api/meas/results?id=2",
                &[],
                access,
                &mut d,
                &mut m,
                &mut p,
                &mut index,
                &mut dst,
            );
            let live: serde_json::Value = serde_json::from_slice(live.json).unwrap();
            assert_eq!(live["rows"][0]["t0_utc_us"], 1700000005999999i64);
            assert_eq!(live["rows"][0]["time_jump"], true);
            assert_eq!(
                live["rows"][0].get("t0_clock_revision"),
                Some(&serde_json::Value::Null)
            );
            let csv = owner.measurement_results(
                1,
                "/api/meas/results.csv?id=3",
                &[],
                access,
                &mut d,
                &mut m,
                &mut p,
                &mut index,
                &mut dst,
            );
            assert_eq!(csv.status, 200);
            let line = core::str::from_utf8(csv.json)
                .unwrap()
                .lines()
                .nth(1)
                .unwrap();
            assert!(line.contains(",1,time,"), "{line}");
            assert!(line.contains("2023-11-14T22:13:29"), "{line}");
            return;
        }
        assert!(owner.measure_state().is_none());
        for (path, expected) in [
            ("/api/v1/readings", None),
            ("/api/v1/readings?before=3", Some(2)),
            ("/api/v1/readings?before=1", Some(0)),
        ] {
            let mut job = None;
            let mut out = vec![0; 49152];
            let mut found = false;
            for _ in 0..640 {
                if let Some(n) = owner
                    .readings_step(&mut job, path, access, &mut p, &mut out)
                    .unwrap()
                {
                    let v: serde_json::Value = serde_json::from_slice(&out[..n]).unwrap();
                    let rows = v["rows"].as_array().unwrap();
                    assert_eq!(v["evicted"], serde_json::json!([]));
                    if let Some(k) = expected {
                        assert_eq!(rows.len(), k)
                    } else {
                        assert!(rows.len() >= 15);
                        assert!(rows.iter().any(|r| r["utc_us"].is_null()));
                        assert!(rows.iter().any(|r| r["utc_us"].is_string()));
                    }
                    for (i, r) in rows.iter().enumerate() {
                        assert_eq!(r["seq"], (i + 1).to_string());
                        assert_eq!(r["pulses_2s"], 38);
                        assert_eq!(r["battery_pct"], 64);
                    }
                    found = true;
                    break;
                }
            }
            assert!(found)
        }
        let list = owner.measurement_results(
            now,
            "/api/meas",
            &[],
            access,
            &mut d,
            &mut m,
            &mut p,
            &mut index,
            &mut dst,
        );
        assert_eq!(list.status, 200);
        let v: serde_json::Value = serde_json::from_slice(list.json).unwrap();
        assert_eq!(v["active_id"], 0);
        assert_eq!(v["runs"].as_array().unwrap().len(), 2);
        assert_eq!(v["time_ok"], false);
        assert!(v["now_utc"].is_null());
        assert_eq!(v["runs"][1]["id"], 2);
        assert_eq!(v["runs"][1]["valid_pulses"], 190);
        assert_eq!(v["runs"][1]["res_n"], 1);
        assert_eq!(v["runs"][0]["res_n"], 2);
        assert_eq!(v["runs"][0]["n_valid"], 2);
        assert_eq!(v["runs"][0]["valid_pulses"], 380);
        assert!(v["runs"][0]["state"].is_null());
        let events = owner.time_log(access, &mut d, &mut p, &mut dst);
        let history: serde_json::Value = serde_json::from_slice(events.json).unwrap();
        assert_eq!(history["dropped"], 0);
        assert_eq!(history["changes"].as_array().unwrap().len(), 2);
        assert_eq!(history["changes"][1]["revision"], 2);
        assert_eq!(history["changes"][1]["mono_us"], t + 8_000_001);
        assert_eq!(history["changes"][0]["source"], "manual");
        let second = owner.measurement_results(
            now,
            "/api/meas/results?id=2",
            &[],
            access,
            &mut d,
            &mut m,
            &mut p,
            &mut index,
            &mut dst,
        );
        let v: serde_json::Value = serde_json::from_slice(second.json).unwrap();
        assert_eq!(v["rows"][0]["time_quality"], "browser");
        assert_eq!(v["rows"][0]["end_utc_us"], 1700000007999998i64);
        assert_eq!(v["rows"][0]["t0_utc_us"], 1700000005999999i64);
        assert_eq!(v["rows"][0]["t0_clock_revision"], 1);
        assert_eq!(v["rows"][0]["time_jump"], true);
        let export = owner.measurement_results(
            now,
            "/api/meas/results.csv?id=2",
            &[],
            access,
            &mut d,
            &mut m,
            &mut p,
            &mut index,
            &mut dst,
        );
        assert!(std::str::from_utf8(export.json)
            .unwrap()
            .contains("1,2023-11-14T22:13:25Z,10.000,190,"));
        // Selection uses the exact end of the attempt, not the rounded start.
        for (path, rows) in [
            (
                "/api/meas/results.csv?id=2&from_us=1700000007999998&to_us=1700000007999999",
                2,
            ),
            (
                "/api/meas/results.csv?id=2&from_us=1700000007999997&to_us=1700000007999998",
                1,
            ),
            ("/api/meas/results.csv?id=1&first=3&last=4", 1),
        ] {
            let reply = owner.measurement_results(
                now,
                path,
                &[],
                access,
                &mut d,
                &mut m,
                &mut p,
                &mut index,
                &mut dst,
            );
            assert_eq!(reply.status, 200, "{path}");
            assert_eq!(
                std::str::from_utf8(reply.json).unwrap().lines().count(),
                rows
            );
        }
        let path = "/api/meas/results?id=1&limit=1";
        let result = owner.measurement_results(
            now,
            path,
            &[],
            access,
            &mut d,
            &mut m,
            &mut p,
            &mut index,
            &mut dst,
        );
        assert_eq!(result.status, 200);
        let v: serde_json::Value = serde_json::from_slice(result.json).unwrap();
        assert_eq!(v["from_idx"], 1);
        assert_eq!(v["rows"].as_array().unwrap().len(), 1);
        assert_eq!(v["rows"][0]["i"], 2);
        assert_eq!(v["rows"][0]["counts"], 190);
        assert_eq!(v["rows"][0]["t_ms"], 10000);
        assert_eq!(v["rows"][0]["time_quality"], "unknown");
        assert!(v["rows"][0]["end_utc_us"].is_null());
        assert_eq!(v["sum"]["counts"], 380);
        assert_eq!(v["sum"]["n_valid"], 2);
        assert_eq!(v["sum"]["packets"], 10);
        assert_eq!(v["sum"]["mean_cps"].as_f64(), Some(19.0));
        assert_eq!(v["sum"]["pooled_cps"].as_f64(), Some(19.0));
        assert_eq!(v["sum"]["sd_cps"].as_f64(), Some(0.0));
        assert_eq!(v["sum"]["chi2_ndf"].as_f64(), Some(0.0));
        assert!(
            (v["sum"]["pooled_sigma"].as_f64().unwrap() - 380.0f64.sqrt() / 20.0).abs() < 1e-12
        );
        assert!(v["live"].is_null());
        let csv = owner.measurement_results(
            now,
            "/api/meas/results.csv?id=1",
            &[],
            access,
            &mut d,
            &mut m,
            &mut p,
            &mut index,
            &mut dst,
        );
        assert_eq!(csv.status, 422);
        let refused: serde_json::Value = serde_json::from_slice(csv.json).unwrap();
        assert_eq!(refused["error"], "start_utc_unproven");
        assert_eq!(refused["seq"], 1);
        assert_eq!(refused["series"], 1);
        assert_eq!(refused["alternative"], "full Rust CSV");
        let url = refused["url"].as_str().unwrap();
        assert_eq!(url, "/api/meas/results.v1.csv?id=1");
        let full = owner.measurement_results(
            now,
            url,
            &[],
            access,
            &mut d,
            &mut m,
            &mut p,
            &mut index,
            &mut dst,
        );
        assert_eq!(full.status, 200);
        let text = std::str::from_utf8(full.json).unwrap();
        assert_eq!(text.matches("\r\n").count(), 3);
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0],"version,instance,stream,seq,revision,boot,mono_us,utc_us,time_quality,source,kind,series,result,attempt,live_us,total_pulses,packets,missing,cps,sigma_cps,rate_usvh,sigma_usvh,epsilon_pct,valid,reason");
        for (i, line) in lines[1..].iter().enumerate() {
            let v: Vec<_> = line.split(',').collect();
            assert_eq!(v.len(), 25);
            assert_eq!(v[1].len(), 48);
            assert_eq!(v[3].parse::<usize>().unwrap(), i + 1);
            assert_eq!(&v[7..9], &["", "unknown"]);
            assert_eq!(v[10], "measurement");
            assert_eq!(&v[14..18], &["10000000", "190", "5", "0"]);
            assert_eq!(&v[23..], &["1", "duration"]);
        }
        let expected = full.json.to_vec();
        let mut part = vec![0; 512];
        let mut assembled = Vec::new();
        let mut state = None;
        let mut chunks = 0;
        for _ in 0..24 {
            let n = owner
                .results_part(
                    now,
                    &mut state,
                    url,
                    &[],
                    access,
                    &mut d,
                    &mut m,
                    &mut p,
                    &mut index,
                    &mut part,
                    true,
                )
                .map_err(|e| e.status)
                .unwrap();
            if let Some(n) = n {
                assert_eq!(
                    state.as_ref().unwrap().file_info(n),
                    Some((1, expected.len(), 0))
                );
                assembled.extend_from_slice(&part[..n]);
                chunks += 1;
                part.fill(0xa5);
                if assembled.len() == expected.len() {
                    break;
                }
            }
        }
        assert_eq!(chunks, 3);
        assert_eq!(assembled, expected);
        let mut selected = None;
        for _ in 0..24 {
            if let Some(n) = owner
                .results_part(
                    now,
                    &mut selected,
                    "/api/meas/results.v1.csv?id=1&from_us=0&to_us=1",
                    &[],
                    access,
                    &mut d,
                    &mut m,
                    &mut p,
                    &mut index,
                    &mut part,
                    true,
                )
                .map_err(|e| e.status)
                .unwrap()
            {
                assert_eq!(selected.as_ref().unwrap().file_info(n), Some((1, n, 2)));
                assert_eq!(std::str::from_utf8(&part[..n]).unwrap().lines().count(), 1);
                break;
            }
        }
        assert!(selected.as_ref().unwrap().file_info(0).unwrap().2 == 2);
        for (path, count) in [
            ("/api/meas/results.v1.csv?id=1&unknown=1", 3),
            ("/api/meas/results.v1.csv?id=1&first=2&last=2", 2),
            ("/api/meas/results.v1.csv?id=1&first=1&last=2&boot=9999", 1),
        ] {
            let reply = owner.measurement_results(
                now,
                path,
                &[],
                access,
                &mut d,
                &mut m,
                &mut p,
                &mut index,
                &mut dst,
            );
            assert_eq!(reply.status, 200);
            let text = std::str::from_utf8(reply.json).unwrap();
            assert_eq!(text.lines().count(), count);
            if count == 2 {
                assert_eq!(text.lines().nth(1).unwrap().split(',').nth(3), Some("2"))
            }
        }
        let scoped = owner.measurement_results(
            now,
            "/api/meas/results.csv?id=1&first=2&last=2",
            &[],
            access,
            &mut d,
            &mut m,
            &mut p,
            &mut index,
            &mut dst,
        );
        assert_eq!(scoped.status, 422);
        let reason: serde_json::Value = serde_json::from_slice(scoped.json).unwrap();
        assert_eq!(
            reason["url"],
            "/api/meas/results.v1.csv?id=1&first=2&last=2"
        );
        assert_eq!(reason["seq"], 2);
        for (path, status) in [
            ("/api/meas/results.csv?id=3", 404),
            ("/api/meas/results.csv?id=1&limit=1", 400),
            ("/api/meas/results?id=1&limit=0", 400),
            ("/api/meas/results?id=3", 404),
            ("/api/meas/results", 404),
        ] {
            assert_eq!(
                owner
                    .measurement_results(
                        now,
                        path,
                        &[],
                        access,
                        &mut d,
                        &mut m,
                        &mut p,
                        &mut index,
                        &mut dst
                    )
                    .status,
                status
            );
        }
        assert_eq!(
            owner
                .measurement_results(
                    now,
                    path,
                    &[],
                    Access {
                        authorized: false,
                        ..access
                    },
                    &mut d,
                    &mut m,
                    &mut p,
                    &mut index,
                    &mut dst
                )
                .status,
            401
        );
        let short = owner.measurement_results(
            now,
            path,
            &[],
            access,
            &mut d,
            &mut m,
            &mut p,
            &mut index,
            &mut dst[..100],
        );
        assert_eq!(short.status, 503);
        assert!(!short.json.starts_with(br#"{"ok":true"#));
        return;
    }
    if matches!(scenario, 11..=15) {
        if scenario == 15 {
            use atomfast_gateway::runtime::{CycleError, MeasureError};
            assert!(matches!(
                owner.local_cycle(
                    now + 2_000_000,
                    Buffer::Scratch(&mut bytes),
                    profile,
                    &mut d,
                    &mut m,
                    &mut p
                ),
                Ok(Cycle::Reading(3, _))
            ));
            let failure = owner.local_cycle(
                now + 3_000_000,
                Buffer::Scratch(&mut bytes),
                profile,
                &mut d,
                &mut m,
                &mut p,
            );
            assert!(
                matches!(failure, Err(CycleError::Measure(MeasureError::Storage(_)))),
                "{failure:?}"
            );
            assert!(owner.handoff(4).is_some());
            drop(owner);
            drop(startup);
            let mut media = Media::new(&mut chip).unwrap();
            let recovered = atomfast_gateway::cold::Journal::open(
                &mut media,
                flash::FMT,
                flash::ID,
                volume.binding,
                &mut pages,
                &mut d,
                &mut m,
                &mut p,
                |_| true,
                |_| true,
            )
            .unwrap();
            drop(recovered);
            let mut store =
                Store::mount(&mut media, flash::FMT, flash::ID, &mut p, |_| true).unwrap();
            assert_eq!(store.diagnostics(&mut p).unwrap().callbacks, 3);
            let row = store.measurement_row(1, &mut d, &mut m, &mut p).unwrap().2;
            assert_eq!((row[61], row[80], row[120]), (0, 6, 1));
            return;
        }
        let times = if scenario == 14 {
            [2, 4, 6, 8, 10, 10, 11]
        } else {
            [2, 3, 4, 6, 8, 10, 11]
        };
        let mut diagnostics = 0;
        for seconds in times {
            let cycle = owner
                .local_cycle(
                    now + seconds * 1_000_000,
                    Buffer::Scratch(&mut bytes),
                    profile,
                    &mut d,
                    &mut m,
                    &mut p,
                )
                .unwrap();
            if matches!(cycle, Cycle::Diagnostic(_)) {
                diagnostics += 1
            }
        }
        assert_eq!(diagnostics, 1);
        let state = owner.measure_state().unwrap();
        assert_eq!(state.phase, atomfast_core::measurement::Phase::Complete);
        let valid = scenario == 13;
        assert_eq!(state.total.packets, if valid { 5 } else { 0 });
        drop(owner);
        drop(startup);
        let mut media = Media::new(&mut chip).unwrap();
        let mut store = Store::mount(&mut media, flash::FMT, flash::ID, &mut p, |_| true).unwrap();
        let row = store.measurement_row(1, &mut d, &mut m, &mut p).unwrap().2;
        assert_eq!(
            atomfast_gateway::registration::last(&d, flash::ID, 1),
            Some(6)
        );
        assert_eq!(
            (row[61], row[84] & 4, row[120]),
            (u8::from(valid), if valid { 0 } else { 4 }, 5)
        );
        assert_eq!(&row[128..136], &[0; 8]);
        let diag = store.diagnostics(&mut p).unwrap();
        assert_eq!(
            diag.callbacks,
            if matches!(scenario, 11 | 14) { 3 } else { 0 }
        );
        return;
    }
    if matches!(scenario, 8 | 9) {
        use atomfast_gateway::runtime::{CycleError, MeasureError};
        let result = owner.local_cycle(
            now + 2_000_000,
            Buffer::Scratch(&mut bytes),
            profile,
            &mut d,
            &mut m,
            &mut p,
        );
        if scenario == 8 {
            assert!(matches!(result, Err(CycleError::Append(_))), "{result:?}");
            assert!(owner.handoff(3).is_some());
        } else {
            assert!(
                matches!(result, Err(CycleError::Measure(MeasureError::Storage(_)))),
                "{result:?}"
            );
        }
        assert!(owner.measuring());
        assert_eq!(
            owner
                .measure_state()
                .unwrap()
                .progress
                .unwrap_or_default()
                .packets,
            0
        );
        drop(owner);
        drop(startup);
        let mut media = Media::new(&mut chip).unwrap();
        let mut store = Store::mount(&mut media, flash::FMT, flash::ID, &mut p, |_| true).unwrap();
        assert_eq!(
            atomfast_gateway::registration::last(
                store.active_descriptor(&mut p).unwrap(),
                flash::ID,
                1
            ),
            Some(if scenario == 8 { 2 } else { 1 })
        );
        return;
    }
    if matches!(scenario, 6 | 7 | 10) {
        for i in 1..=2 {
            let cycle = owner
                .local_cycle(
                    now + i * 2_000_000,
                    Buffer::Scratch(&mut bytes),
                    profile,
                    &mut d,
                    &mut m,
                    &mut p,
                )
                .unwrap();
            if i == 1 && scenario == 7 {
                assert!(matches!(cycle, Cycle::Control(_)))
            } else {
                assert!(matches!(cycle, Cycle::Reading(..)))
            }
            assert!(!owner.measuring());
            let state = owner.measure_state().unwrap();
            assert_eq!(state.phase, atomfast_core::measurement::Phase::Interrupted);
            assert_eq!(state.total.packets, 0);
        }
        drop(owner);
        drop(startup);
        if scenario != 7 {
            assert_eq!(snapshots.len(), 3);
            for (n, snapshot) in snapshots.iter_mut().take(2).enumerate() {
                let mut media = Media::new(snapshot).unwrap();
                let mut store =
                    Store::mount(&mut media, flash::FMT, flash::ID, &mut p, |_| true).unwrap();
                let root = store.active_descriptor(&mut p).unwrap();
                assert_eq!(
                    atomfast_gateway::registration::last(root, flash::ID, 1),
                    Some(1 + n as u64)
                );
                assert_eq!(
                    atomfast_gateway::registration::last(root, flash::ID, 4),
                    Some(if scenario == 10 { 0 } else { n as u64 })
                );
            }
        }
        let mut media = Media::new(&mut chip).unwrap();
        let mut store = Store::mount(&mut media, flash::FMT, flash::ID, &mut p, |_| true).unwrap();
        if scenario == 10 {
            let root = store.active_descriptor(&mut p).unwrap();
            assert_eq!(
                atomfast_gateway::registration::last(root, flash::ID, 1),
                Some(3)
            );
            assert_eq!(
                atomfast_gateway::registration::last(root, flash::ID, 4),
                Some(0)
            );
            return;
        }
        let row = store.measurement_row(1, &mut d, &mut m, &mut p).unwrap().2;
        assert_eq!((row[80], row[61], row[120]), (6, 0, 0));
        assert_eq!(
            atomfast_gateway::registration::last(&d, flash::ID, 1),
            Some(if scenario == 6 { 3 } else { 2 })
        );
        return;
    }
    if scenario != 1 {
        let count = if scenario == 2 { 5 } else { 1 };
        for i in 1..=count {
            let r = owner
                .local_cycle(
                    now + i * 2_000_000,
                    Buffer::Scratch(&mut bytes),
                    profile,
                    &mut d,
                    &mut m,
                    &mut p,
                )
                .unwrap();
            assert!(matches!(r, Cycle::Reading(..)))
        }
        if matches!(scenario, 4 | 5) {
            drop(owner);
            drop(startup);
            assert_eq!(snapshots.len(), 3);
            // A torn root must not grant write access or expose the new raw slot.
            let mut torn = snapshots.pop().unwrap();
            let mut media = Media::new(&mut torn).unwrap();
            let mut store =
                Store::mount(&mut media, flash::FMT, flash::ID, &mut p, |_| true).unwrap();
            assert!(store.uncertain());
            assert_eq!(
                atomfast_gateway::registration::last(
                    store.active_descriptor(&mut p).unwrap(),
                    flash::ID,
                    1
                ),
                Some(1)
            );
            drop(store);
            let writes = torn.n;
            let mut media = Media::new(&mut torn).unwrap();
            assert!(atomfast_gateway::cold::Journal::open(
                &mut media,
                flash::FMT,
                flash::ID,
                volume.binding,
                &mut pages,
                &mut d,
                &mut m,
                &mut p,
                |_| true,
                |_| true
            )
            .is_err());
            assert_eq!(torn.n, writes);
            for (i, mut snapshot) in snapshots.into_iter().enumerate() {
                let mut media = Media::new(&mut snapshot).unwrap();
                let recovered = atomfast_gateway::cold::Journal::open(
                    &mut media,
                    flash::FMT,
                    flash::ID,
                    volume.binding,
                    &mut pages,
                    &mut d,
                    &mut m,
                    &mut p,
                    |_| true,
                    |_| true,
                )
                .unwrap();
                drop(recovered);
                let mut store =
                    Store::mount(&mut media, flash::FMT, flash::ID, &mut p, |_| true).unwrap();
                let row = store.measurement_row(1, &mut d, &mut m, &mut p).unwrap().2;
                assert_eq!(
                    atomfast_gateway::registration::last(&d, flash::ID, 1),
                    Some(1 + i as u64)
                );
                assert_eq!(
                    (row[80], row[120], row[112]),
                    (
                        if scenario == 5 && i == 1 { 2 } else { 6 },
                        i as u8,
                        38 * i as u8
                    )
                );
            }
            return;
        }
        let _ = owner
            .local_cycle(
                now + count * 2_000_000 + 1,
                Buffer::Scratch(&mut bytes),
                profile,
                &mut d,
                &mut m,
                &mut p,
            )
            .unwrap();
        let state = owner.measure_state().unwrap();
        use atomfast_core::measurement::Phase;
        if scenario == 2 {
            assert_eq!(state.phase, Phase::Complete);
            assert_eq!(state.total.pulses, 190);
            assert_eq!(state.total.packets, 5)
        } else {
            assert!(matches!(state.phase, Phase::Absent(_)));
            assert_eq!(state.attempt, 2);
            assert_eq!(state.total.packets, 0);
        }
        drop(owner);
        drop(startup);
        let mut media = Media::new(&mut chip).unwrap();
        let mut store = Store::mount(&mut media, flash::FMT, flash::ID, &mut p, |_| true).unwrap();
        let r = store.measurement_row(1, &mut d, &mut m, &mut p).unwrap().2;
        assert_eq!(
            (r[80], r[61], r[120]),
            if scenario == 2 { (4, 1, 5) } else { (7, 0, 1) }
        );
        return;
    }
    for i in 1..=3 {
        let at = now + i * 2_000_000;
        assert!(matches!(
            owner
                .local_cycle(
                    at,
                    Buffer::Scratch(&mut bytes),
                    profile,
                    &mut d,
                    &mut m,
                    &mut p
                )
                .unwrap(),
            Cycle::Reading(..)
        ));
        let counts = owner.measure_state().unwrap().progress.unwrap();
        assert_eq!(counts.packets, if i == 3 { 2 } else { 1 });
        if i == 1 {
            assert_eq!(post!(at + 1, "/api/meas/pause", id, access), 200);
            assert_eq!(post!(at + 2, "/api/meas/pause", id, access), 409);
        } else if i == 2 {
            assert_eq!(post!(at + 1, "/api/meas/resume", id, access), 200);
        }
    }
    assert_eq!(post!(now + 6_000_001, "/api/meas/stop", id, access), 200);
    assert_eq!(post!(now + 6_000_002, "/api/meas/stop", id, access), 409);
    assert!(!owner.measuring());
    if scenario == 1 {
        let mut dst = vec![0; 32768];
        let mut index = vec![0; atomfast_gateway::settings::CAPACITY];
        let csv = owner.measurement_results(
            now + 6_000_003,
            "/api/meas/results.csv?id=1",
            &[],
            access,
            &mut d,
            &mut m,
            &mut p,
            &mut index,
            &mut dst,
        );
        let text = std::str::from_utf8(csv.json).unwrap();
        assert_eq!(csv.status, 200, "{text}");
        let fields: Vec<_> = text.lines().nth(1).unwrap().split(',').collect();
        assert_eq!(&fields[..4], &["1", "2023-11-14T22:13:20Z", "6.000", "76"]);
        assert_eq!(&fields[11..], &["1", "2", "0", "1", "2", "4"]);
    }
    drop(owner);
    drop(startup);
    let mut media = Media::new(&mut chip).unwrap();
    let mut store = Store::mount(&mut media, flash::FMT, flash::ID, &mut p, |_| true).unwrap();
    let (_, _, r) = store.measurement_row(1, &mut d, &mut m, &mut p).unwrap();
    assert_eq!((r[80], r[84] & 1, r[112], r[120], r[248]), (5, 1, 76, 2, 2));
    assert_eq!(
        store.measurement_row(2, &mut d, &mut m, &mut p).unwrap().0,
        6
    );
    assert_eq!(
        atomfast_gateway::registration::last(&d, flash::ID, 1),
        Some(4)
    );
}

fn grant(scope: atomfast_core::pg::grant::Scope) -> atomfast_core::pg::grant::Grant {
    use atomfast_core::pg::{self, grant::Lookup};
    let lookup = Lookup::new(scope, [6; 24], 1).unwrap();
    let mut buf = [0; pg::EXTRA];
    let query = lookup.encode(&mut buf).unwrap();
    let off = query.len() - pg::END.len();
    let mut b = b"1\0\0\0\x042\0\0\0\x04D\0\0\0\xa2\0\x01\0\0\0\x98".to_vec();
    b.extend_from_slice(&query[off - 96..off]);
    b.extend_from_slice(&[7; 48]);
    b.extend_from_slice(&99u64.to_le_bytes());
    b.extend_from_slice(b"C\0\0\0\x0dSELECT 1\0Z\0\0\0\x05I");
    lookup.reply(2, &b).unwrap().unwrap()
}
#[test]
fn first_binding_is_atomic_and_cannot_replace_a_recipient() {
    use atomfast_core::pg::grant::Scope;
    use atomfast_gateway::{
        afm_store::{status::Binding, DESCRIPTOR},
        placement::{PageSummary, PAGES},
        runtime::Owner,
        volume::Volume,
    };
    let mut pages = vec![PageSummary::default(); PAGES];
    let (mut d, mut m, mut p) = ([0; DESCRIPTOR], [0; PAGE], [0; PAGE]);
    let volume = Volume {
        accounting_area: Some([21; 24]),
        board: [2; 6],
        instance: flash::ID,
        binding: Binding {
            target: [0; 24],
            database_generation: 0,
            revision: 1,
            medium: [3; 16],
        },
    };
    let mut seed = flash::Chip::default();
    volume
        .prepare(&mut Media::new(&mut seed).unwrap(), &mut d, &mut p)
        .unwrap();
    let scope = Scope {
        worker: 0,
        instance: flash::ID,
        target: [7; 24],
        generation: 2,
        revision: 1,
    };
    let mut base = seed.clone();
    {
        let mut boot = Owner::attach(setup().0, Media::new(&mut base).unwrap(), None).unwrap();
        let mut owner = boot
            .open_local(volume, &mut pages, &mut d, &mut m, &mut p)
            .unwrap();
        for (bad, tick) in [
            (Scope { worker: 1, ..scope }, 2),
            (
                Scope {
                    instance: [4; 24],
                    ..scope
                },
                2,
            ),
            (
                Scope {
                    target: [0; 24],
                    ..scope
                },
                2,
            ),
            (
                Scope {
                    generation: 0,
                    ..scope
                },
                2,
            ),
            (
                Scope {
                    revision: 0,
                    ..scope
                },
                2,
            ),
            (scope, 100),
        ] {
            assert!(owner
                .first_binding(grant(bad), || Some(tick), &mut d, &mut p)
                .is_err());
        }
        assert!(owner.grant_scope(0).is_none());
    }
    let mut ok = seed.clone();
    {
        let mut boot = Owner::attach(setup().0, Media::new(&mut ok).unwrap(), None).unwrap();
        let mut owner = boot
            .open_local(volume, &mut pages, &mut d, &mut m, &mut p)
            .unwrap();
        owner
            .first_binding(grant(scope), || Some(2), &mut d, &mut p)
            .unwrap();
        assert!(owner.grant_scope(0) == Some(scope));
        assert!(owner
            .first_binding(
                grant(Scope {
                    target: [8; 24],
                    revision: 2,
                    ..scope
                }),
                || Some(2),
                &mut d,
                &mut p
            )
            .is_err());
    }
    assert_eq!(ok.n, base.n + 2);
    for op in 1..=2 {
        for len in [0, 40, 140, 2051, PAGE] {
            let mut c = seed.clone();
            c.cut = base.n + op;
            c.limit = len;
            {
                let mut boot = Owner::attach(setup().0, Media::new(&mut c).unwrap(), None).unwrap();
                let mut owner = boot
                    .open_local(volume, &mut pages, &mut d, &mut m, &mut p)
                    .unwrap();
                assert!(owner
                    .first_binding(grant(scope), || Some(2), &mut d, &mut p)
                    .is_err());
                assert!(owner.grant_scope(0).is_none());
            }
            assert_eq!(c.n, c.cut);
            c.cut = 0;
            let mut media = Media::new(&mut c).unwrap();
            assert!(Volume::load(&mut media, &mut p).unwrap() == volume);
            let mut boot = Owner::attach(setup().0, media, None).unwrap();
            let result = boot.open_local(volume, &mut pages, &mut d, &mut m, &mut p);
            if (op == 1 && len != 0) || (op == 2 && len != PAGE) {
                assert!(result.is_err(), "op {op} len {len}");
            } else {
                let owner = result.unwrap();
                assert!(owner.grant_scope(0) == (op == 2).then_some(scope));
            }
        }
    }
}

#[test]
fn wall_log_visibility_depends_on_the_published_root() {
    use atomfast_gateway::{
        afm_store::{status::Binding, DESCRIPTOR},
        http::Access,
        placement::{PageSummary, PAGES},
        runtime::Owner,
        volume::Volume,
    };
    let mut pages = vec![PageSummary::default(); PAGES];
    let (mut d, mut m, mut p) = ([0; DESCRIPTOR], [0; PAGE], [0; PAGE]);
    let volume = Volume {
        accounting_area: Some([21; 24]),
        board: [2; 6],
        instance: flash::ID,
        binding: Binding {
            target: [0; 24],
            database_generation: 0,
            revision: 1,
            medium: [3; 16],
        },
    };
    let mut seed = flash::Chip::default();
    volume
        .prepare(&mut Media::new(&mut seed).unwrap(), &mut d, &mut p)
        .unwrap();
    let access = Access {
        authorized: true,
        command: USER,
    };
    let mut dst = [0; 1024];
    let set = br#"{"epoch_ms":1700000000000,"manual":true}"#;
    let mut baseline = seed.clone();
    {
        let media = Media::new(&mut baseline).unwrap();
        let mut boot = Owner::attach(setup().0, media, None).unwrap();
        let mut owner = boot
            .open_local(volume, &mut pages, &mut d, &mut m, &mut p)
            .unwrap();
        assert_eq!(
            owner
                .time_post(1, set, access, &mut d, &mut p, &mut dst)
                .status,
            200
        );
    }
    for operation in 1..=4 {
        for bytes in [0, 100, PAGE] {
            let mut chip = seed.clone();
            chip.cut = baseline.n + operation;
            chip.limit = bytes;
            {
                let media = Media::new(&mut chip).unwrap();
                let mut boot = Owner::attach(setup().0, media, None).unwrap();
                let mut owner = boot
                    .open_local(volume, &mut pages, &mut d, &mut m, &mut p)
                    .unwrap();
                assert_eq!(
                    owner
                        .time_post(1, set, access, &mut d, &mut p, &mut dst)
                        .status,
                    200
                );
                assert_eq!(
                    owner
                        .time_post(2, set, access, &mut d, &mut p, &mut dst)
                        .status,
                    503
                );
            }
            assert_eq!(chip.n, chip.cut);
            chip.cut = 0;
            let media = Media::new(&mut chip).unwrap();
            let mut boot = Owner::attach(setup().0, media, None).unwrap();
            let result = boot.open_local(volume, &mut pages, &mut d, &mut m, &mut p);
            let damaged = operation == 3 && bytes != 0 || operation == 4 && bytes != PAGE;
            if damaged {
                assert!(result.is_err(), "operation {operation}, bytes {bytes}");
                continue;
            }
            let mut owner = result.unwrap();
            let log = owner.time_log(access, &mut d, &mut p, &mut dst);
            let v: serde_json::Value = serde_json::from_slice(log.json).unwrap();
            let n = if operation == 4 && bytes == PAGE {
                2
            } else {
                1
            };
            assert_eq!(v["changes"].as_array().unwrap().len(), n);
            assert_eq!(v["changes"][0]["mono_us"], 1);
        }
    }
}

#[test]
fn delivery_restarts_at_verify_and_waits_for_complete_transport() {
    delivery_case(DeliveryCase::Recovery);
}
#[test]
fn periodic_multiple_batches_do_not_resend_witnessed_rows() {
    delivery_case(DeliveryCase::Periodic);
}
#[test]
fn settings_change_sends_second_description_before_new_rows() {
    delivery_case(DeliveryCase::Changed);
}
#[test]
fn concurrent_claims_share_one_pass_and_complete_out_of_order() {
    delivery_case(DeliveryCase::Dual);
}
#[test]
fn raw_arrivals_share_both_channels_with_a_frozen_backlog() {
    delivery_case(DeliveryCase::Mixed);
}
#[test]
fn raw_burst_during_connection_setup_gets_reserved_slots() {
    delivery_case(DeliveryCase::Burst);
}
#[test]
fn pending_retry_survives_probe_only_and_new_arrivals() {
    for (period, jitter) in [(10, 0), (3600, 255)] {
        delivery_case(DeliveryCase::Retry(period, jitter));
    }
}
#[test]
fn stored_backlog_is_not_witnessed_and_claims_are_disjoint() {
    delivery_case(DeliveryCase::Stored);
}
#[test]
fn first_binding_preserves_backlog_after_reboot() {
    delivery_case(DeliveryCase::First);
}
#[test]
#[ignore = "fills all 97965 slots after a witnessed delivery, run in release"]
fn witnessed_full_s1() {
    delivery_case(DeliveryCase::Full);
}
#[test]
#[ignore = "fills all 97965 slots after an unwitnessed stored reply, run in release"]
fn stored_full_s1() {
    delivery_case(DeliveryCase::StoredFull);
}
#[derive(Clone, Copy, PartialEq)]
enum DeliveryCase {
    StoredFull,
    Full,
    First,
    Stored,
    Retry(u16, u8),
    Recovery,
    EventRecovery,
    Periodic,
    Changed,
    Dual,
    Mixed,
    Burst,
}
#[test]
fn event_description_survives_reset() {
    delivery_case(DeliveryCase::EventRecovery);
}
fn delivery_case(case: DeliveryCase) {
    use DeliveryCase::*;
    let many = !matches!(case, Recovery | EventRecovery | Full | StoredFull);
    let changed = case == Changed;
    let dual = matches!(case, Dual | Mixed | Burst);
    let mixed = case == Mixed;
    let burst = case == Burst;
    use atomfast_core::{
        batch::Raw,
        exchange::{Attempt, Operation, Outcome, HEADER, ROW},
    };
    use atomfast_gateway::{
        afm_store::{
            batch::{BootBuffers, Scratch},
            status::{Binding, Patch, Status},
            DESCRIPTOR,
        },
        cold::dispatch::{Channel, Reception, Route},
        placement::{PageSummary, PAGES},
        runtime::{Buffer, Cycle, LocalProfile, Owner},
        volume::Volume,
        wifi_record,
    };
    let mut chip = flash::Chip::default();
    let mut pages = vec![PageSummary::default(); PAGES];
    let (mut d, mut m, mut p) = ([0; DESCRIPTOR], [0; PAGE], [0; PAGE]);
    let mut pair = [[0; PAGE]; 2];
    let mut patches = std::array::from_fn(|_| Patch {
        slot: 0,
        expected: Status::EMPTY,
        next: Status::EMPTY,
    });
    macro_rules! work {
        () => {
            Scratch {
                descriptor: &mut d,
                page: &mut p,
                pair: &mut pair,
                patches: &mut patches,
            }
        };
    }
    let volume = Volume {
        accounting_area: Some([21; 24]),
        board: [2; 6],
        instance: flash::ID,
        binding: Binding {
            target: if case == First { [0; 24] } else { [1; 24] },
            database_generation: if case == First { 0 } else { 3 },
            revision: 1,
            medium: [3; 16],
        },
    };
    let new_attempt = |id: u8, g| Attempt {
        target: volume.binding.target,
        database_generation: 3,
        binding_revision: 1,
        worker: 0,
        session: [id; 24],
        attempt: [id + 10; 24],
        grant: [id + 20; 24],
        batch_generation: g,
    };
    let mut head = [0; 512];
    macro_rules! pg_status {
        ($owner:expr) => {{
            use atomfast_gateway::http::{Access, Method};
            let mut out = [0; 768];
            let r = $owner.pg_command(
                Method::Get,
                "/api/pg/status",
                b"",
                Access {
                    authorized: true,
                    command: USER,
                },
                &mut [0; 1024],
                &mut p,
                &mut out,
            );
            assert_eq!(r.status, 200);
            serde_json::from_slice::<serde_json::Value>(r.json).unwrap()
        }};
    }
    let (active, old, original) = {
        let mut media = Media::new(&mut chip).unwrap();
        volume.prepare(&mut media, &mut d, &mut p).unwrap();
        let gateway = if many {
            let task = Task::restore(
                Mock(
                    None,
                    0,
                    if mixed || burst || matches!(case, Retry(..)) {
                        18
                    } else {
                        17
                    },
                    None,
                ),
                Selection {
                    revision: 0,
                    device: None,
                },
                None,
            )
            .unwrap();
            Gateway::new(task, Gap::default())
        } else {
            setup().0
        };
        let mut boot = Owner::attach(gateway, media, None).unwrap();
        let mut owner = boot
            .open_local(volume, &mut pages, &mut d, &mut m, &mut p)
            .unwrap();
        for worker in 0..2 {
            if case == First {
                assert!(owner.grant_scope(worker).is_none());
                continue;
            }
            let site = owner.grant_scope(worker).unwrap();
            assert_eq!(site.worker, worker);
            assert_eq!(site.instance, volume.instance);
            assert_eq!(site.target, volume.binding.target);
            assert_eq!(site.generation, volume.binding.database_generation);
            assert_eq!(site.revision, volume.binding.revision);
        }
        assert!(owner.grant_scope(2).is_none());
        assert_eq!(
            owner
                .post(1, MANUAL, br#"{"addr":"010203040506","atype":0}"#, USER)
                .status,
            200
        );
        let mut bytes = wifi_record::initial();
        let profile = LocalProfile {
            first_dictionary: 1,
            event_dictionary: 2,
            targets: [97965, 0, 0],
        };
        let mut revision = None;
        let backlog = if mixed { 160 } else { 96 };
        for i in 2..190 {
            if changed && revision.is_none() && owner.local_records() == 13 {
                use atomfast_gateway::http::{Access, Method};
                let old = owner.active().unwrap().generation;
                assert_eq!(
                    owner
                        .pg_config(
                            Method::Post,
                            br#"{"interval_s":17}"#,
                            Access {
                                authorized: true,
                                command: USER
                            },
                            &mut [0; 1024],
                            &mut p,
                            &mut [0; 768]
                        )
                        .status,
                    200
                );
                revision = Some(owner.active().unwrap().generation);
                assert_eq!(revision, Some(old + 1));
            }
            let b = if owner.active().is_some() {
                Buffer::Scratch(&mut bytes)
            } else {
                Buffer::Initial(&mut bytes)
            };
            if matches!(
                owner
                    .local_cycle(i, b, profile, &mut d, &mut m, &mut p)
                    .unwrap(),
                Cycle::Reading(..)
            ) && (!many || owner.local_records() == backlog)
            {
                break;
            }
        }
        assert_eq!(owner.local_records(), if many { backlog } else { 1 });
        if case == First {
            let site = atomfast_core::pg::grant::Scope {
                worker: 0,
                instance: volume.instance,
                target: [1; 24],
                generation: 3,
                revision: 1,
            };
            assert!(owner
                .first_binding(grant(site), || None, &mut d, &mut p)
                .is_err());
            assert!(owner.grant_scope(0).is_none());
            use atomfast_gateway::{
                http::{Access, Method},
                pg_control::{Action, ResultCode},
            };
            let access = Access {
                authorized: true,
                command: USER,
            };
            let mut scratch = [0; 1024];
            let mut dst = [0; 768];
            macro_rules! connect {
                ($body:expr,$code:expr) => {{
                    let result = owner.pg_command(
                        Method::Post,
                        "/api/pg/connect",
                        $body,
                        access,
                        &mut scratch,
                        &mut p,
                        &mut dst,
                    );
                    assert_eq!(result.status, $code);
                }};
            }
            let config=br#"{"mode":2,"host":"site.test","db":"samples","port":5432,"user":"sender","pass":"demo-key","send_raw":true}"#;
            assert_eq!(
                owner
                    .pg_config(Method::Post, config, access, &mut scratch, &mut p, &mut dst)
                    .status,
                200
            );
            let request = |g: u64| {
                serde_json::to_vec(&serde_json::json!({"generation":g.to_string(),"host":"site.test","port":5432,"db":"samples","user":"sender"})).unwrap()
            };
            let g = owner.active().unwrap().generation;
            assert!(owner.pg_probe_ready(owner.boot(), g));
            assert!(owner.pg_take().is_none());
            connect!(b"{}", 400);
            connect!(&request(g + 1), 409);
            connect!(&request(g), 202);
            connect!(&request(g), 409);
            let stale = owner.pg_take().unwrap();
            assert_eq!(stale.action(), Action::Connect);
            assert_eq!(
                owner
                    .pg_config(
                        Method::Post,
                        br#"{"interval_s":71}"#,
                        access,
                        &mut scratch,
                        &mut p,
                        &mut dst
                    )
                    .status,
                200
            );
            assert!(!owner.pg_current(stale));
            assert!(owner
                .pg_bind(stale, grant(site), || Some(3), &mut d, &mut p)
                .is_err());
            assert!(owner.grant_scope(0).is_none());
            let g = owner.active().unwrap().generation;
            assert!(owner.pg_probe_ready(owner.boot(), g));
            connect!(&request(g), 202);
            let ticket = owner.pg_take().unwrap();
            assert!(!owner.pg_finish(ticket, ResultCode::Ok, 1, 0));
            owner
                .pg_bind(ticket, grant(site), || Some(3), &mut d, &mut p)
                .unwrap();
            assert!(owner.pg_finish(ticket, ResultCode::Ok, 1, 0));
            assert_eq!(pg_status!(owner)["bound"], true);
            connect!(&request(g), 409);
            let active = owner.active().unwrap();
            let radio = Task::restore(Mock::default(), active.selection, active.peer).unwrap();
            let mut boot = Owner::attach(
                Gateway::new(radio, Gap::default()),
                Media::new(&mut chip).unwrap(),
                Some(active),
            )
            .unwrap();
            let mut owner = boot
                .open_local(volume, &mut pages, &mut d, &mut m, &mut p)
                .unwrap();
            assert!(owner.grant_scope(0) == Some(site));
            assert_eq!(owner.local_records(), 96);
            assert_eq!(pg_status!(owner)["raw_unconfirmed"], 96);
            assert_eq!(
                pg_status!(owner)["raw_states"],
                serde_json::json!([96, 0, 0, 0, 0, 0, 0])
            );
            assert_eq!(pg_status!(owner)["raw_stored"], 0);
            owner.raw_profile(&mut p).unwrap();
            let mut ch = Channel::new(0, Route::Postgres).unwrap();
            let a = Attempt {
                target: site.target,
                ..new_attempt(1, owner.next_delivery_generation().unwrap())
            };
            assert_eq!(
                owner
                    .start_delivery(&mut ch, a, || Some(a), |_| true, work!())
                    .unwrap(),
                64
            );
            return;
        }
        if case == Stored {
            let current = owner.grant_scope(0).unwrap();
            let next = atomfast_core::pg::grant::Scope {
                target: [7; 24],
                generation: 5,
                revision: 2,
                ..current
            };
            assert!(owner
                .change_recipient(current, next, grant(next), || Some(3), &mut d, &mut p)
                .is_err());
            assert!(owner.grant_scope(0) == Some(current));
            {
                use atomfast_gateway::http::{Access, Method};
                let access = Access {
                    authorized: true,
                    command: USER,
                };
                let mut scratch = [0; 1024];
                let mut dst = [0; 768];
                let g = owner.active().unwrap().generation;
                assert!(!owner.pg_check_destination(0));
                assert!(owner.pg_probe_ready(owner.boot(), g));
                let t = owner.pg_take().unwrap();
                assert!(owner.pg_conflict(t, next, 1, 1));
                let detail = owner.pg_command(
                    Method::Get,
                    "/api/pg/conflict",
                    b"",
                    access,
                    &mut scratch,
                    &mut p,
                    &mut dst,
                );
                let data: serde_json::Value = serde_json::from_slice(detail.json).unwrap();
                let confirm = serde_json::to_vec(&serde_json::json!({"key":data["key"]})).unwrap();
                let result = owner.pg_command(
                    Method::Post,
                    "/api/pg/confirm",
                    &confirm,
                    access,
                    &mut scratch,
                    &mut p,
                    &mut dst,
                );
                assert_eq!(result.status, 409);
                assert_eq!(
                    serde_json::from_slice::<serde_json::Value>(result.json).unwrap()["err"],
                    "debt"
                );
                assert!(owner.grant_scope(0) == Some(current));
            }
            let mut pending = Vec::new();
            let mut seen = std::collections::BTreeSet::new();
            let mut second = None;
            // Worker 1 visits 84 positions, then continues at offset 84
            // while worker 0 still holds positions 0..64.
            for (id, worker, count, stored, unconfirmed) in [
                (1, 0, 64, 0, 96),
                (2, 1, 20, 0, 96),
                (3, 1, 12, 20, 96),
                (4, 0, 64, 32, 96),
                (5, 1, 20, 12, 96),
                (6, 1, 12, 0, 76),
            ] {
                let mut ch = if id % 3 == 0 {
                    second.take().unwrap()
                } else {
                    Channel::new(worker, Route::Postgres).unwrap()
                };
                let a = Attempt {
                    worker,
                    ..new_attempt(id, owner.next_delivery_generation().unwrap())
                };
                let n = owner
                    .start_delivery(&mut ch, a, || Some(a), |_| true, work!())
                    .unwrap();
                assert_eq!(n, count);
                let frames = owner
                    .delivery_request(&mut ch, Some(&a), "test.invalid", &mut head)
                    .unwrap();
                let mut body = a.response_header(n).unwrap().to_vec();
                for (index, row) in frames[1][HEADER..]
                    .chunks_exact(atomfast_core::batch::WIDTH)
                    .enumerate()
                {
                    let raw = Raw::decode(row).unwrap();
                    if id <= 3 {
                        assert_eq!(raw.position.operation, Operation::Insert);
                        assert!(seen.insert(*raw.slot));
                    } else {
                        assert_eq!(raw.position.operation, Operation::Verify);
                        assert!(seen.remove(raw.slot));
                    }
                    body.extend_from_slice(&raw.position.identity());
                    body.extend_from_slice(&[if id <= 3 { 1 } else { 2 }, 0]);
                    body.extend_from_slice(&(index as u32).to_le_bytes());
                }
                let mut envelope = b"2\0\0\0\x04D".to_vec();
                envelope.extend_from_slice(&((body.len() + 10) as u32).to_be_bytes());
                envelope.extend_from_slice(&[0, 1]);
                envelope.extend_from_slice(&(body.len() as u32).to_be_bytes());
                envelope.extend_from_slice(&body);
                envelope.extend_from_slice(b"C\0\0\0\x09CALL\0Z\0\0\0\x05I");
                pending.push((ch, a, envelope));
                let status = pg_status!(owner);
                assert_eq!(status["raw_unconfirmed"], unconfirmed);
                assert_eq!(status["raw_stored"], stored);
                if worker == 1 {
                    while let Some((mut ch, a, reply)) = pending.pop() {
                        assert_eq!(
                            owner
                                .receive_delivery(&mut ch, a, Some(&reply), || Some(a), work!())
                                .unwrap(),
                            Reception::Processed
                        );
                        let status = pg_status!(owner);
                        let (stored, unconfirmed) = match (id, a.worker) {
                            (2, 1) => (20, 96),
                            (3, 1) => (32, 96),
                            (3, 0) => (96, 96),
                            (5, 1) => (12, 76),
                            (6, 1) => (0, 64),
                            (6, 0) => (0, 0),
                            _ => unreachable!(),
                        };
                        assert_eq!(status["raw_stored"], stored);
                        assert_eq!(status["raw_unconfirmed"], unconfirmed);
                        if id % 3 == 2 {
                            second = Some(ch);
                            break;
                        }
                    }
                }
            }
            assert!(seen.is_empty());
            let active = owner.active().unwrap();
            let seed = chip.clone();
            macro_rules! reattach {
                ($c:expr) => {{
                    let radio =
                        Task::restore(Mock::default(), active.selection, active.peer).unwrap();
                    Owner::attach(
                        Gateway::new(radio, Gap::default()),
                        Media::new($c).unwrap(),
                        Some(active),
                    )
                    .unwrap()
                }};
            }
            let mut baseline = seed.clone();
            {
                let mut boot = reattach!(&mut baseline);
                boot.open_local(volume, &mut pages, &mut d, &mut m, &mut p)
                    .unwrap();
            }
            // Stage the inactive event map before switching the root.
            for op in 1..=4 {
                for bytes in [0, 39, 154, 2048, PAGE] {
                    let mut cut = seed.clone();
                    cut.cut = baseline.n + op;
                    cut.limit = bytes;
                    {
                        let mut boot = reattach!(&mut cut);
                        let mut run = boot
                            .open_local(volume, &mut pages, &mut d, &mut m, &mut p)
                            .unwrap();
                        assert!(run
                            .change_recipient(
                                current,
                                next,
                                grant(next),
                                || Some(3),
                                &mut d,
                                &mut p
                            )
                            .is_err());
                        assert!(run.grant_scope(0) == Some(current));
                    }
                    assert_eq!(cut.n, cut.cut);
                    cut.cut = 0;
                    let mut boot = reattach!(&mut cut);
                    let result = boot.open_local(volume, &mut pages, &mut d, &mut m, &mut p);
                    match (op, bytes) {
                        (1 | 2, _) | (3, 0) | (4, PAGE) => {
                            let mut run = result.unwrap();
                            assert_eq!(run.local_records(), 96);
                            assert!(
                                run.grant_scope(0) == Some(if op < 4 { current } else { next })
                            );
                            assert_eq!(
                                pg_status!(run)["raw_unconfirmed"],
                                if op < 4 { 0 } else { 96 }
                            );
                        }
                        _ => assert!(result.is_err(), "op {op} bytes {bytes}"),
                    }
                }
            }
            let mut boot = reattach!(&mut chip);
            let mut owner = boot
                .open_local(volume, &mut pages, &mut d, &mut m, &mut p)
                .unwrap();
            for wrong in [
                current,
                atomfast_core::pg::grant::Scope { worker: 1, ..next },
                atomfast_core::pg::grant::Scope {
                    generation: 6,
                    ..next
                },
                atomfast_core::pg::grant::Scope {
                    revision: 3,
                    ..next
                },
            ] {
                assert!(owner
                    .change_recipient(current, next, grant(wrong), || Some(3), &mut d, &mut p)
                    .is_err());
            }
            assert!(owner
                .change_recipient(current, next, grant(next), || None, &mut d, &mut p)
                .is_err());
            use atomfast_gateway::{
                cold::dispatch::FlushBuffers,
                http::{Access, Method},
                pg_control::{Action, ResultCode},
            };
            let access = Access {
                authorized: true,
                command: USER,
            };
            let mut workbuf = [0; 1024];
            let mut reply = [0; 768];
            let config=br#"{"mode":2,"host":"second.test","db":"samples","user":"writer","pass":"demo-key","send_raw":true}"#;
            assert_eq!(
                owner
                    .pg_config(
                        Method::Post,
                        config,
                        access,
                        &mut workbuf,
                        &mut p,
                        &mut reply
                    )
                    .status,
                200
            );
            let g = owner.active().unwrap().generation;
            let boot_id = owner.boot();
            let mut cache = [[0; 1024]; 2];
            let mut buffers = FlushBuffers::new(&mut cache);
            let prior = owner
                .prepare_flush(&mut buffers, &mut p, 64, 32768, 1)
                .unwrap();
            macro_rules! choose {
                ($method:ident,$path:literal,$body:expr,$status:expr) => {{
                    let r = owner.pg_command(
                        Method::$method,
                        concat!("/api/pg/", $path),
                        $body,
                        access,
                        &mut workbuf,
                        &mut p,
                        &mut reply,
                    );
                    assert_eq!(r.status, $status);
                    serde_json::from_slice::<serde_json::Value>(r.json).unwrap()
                }};
            }
            assert!(!owner.pg_check_destination(1));
            assert!(owner.pg_probe_ready(boot_id, g));
            let check = owner.pg_take().unwrap();
            assert!(owner.pg_conflict(check, next, 1, 2));
            let key = choose!(Get, "conflict", b"", 200)["key"].clone();
            let body = serde_json::to_vec(&serde_json::json!({"key":key})).unwrap();
            assert!(owner.pg_probe_ready(boot_id, g));
            choose!(Post, "confirm", br#"{"key":"old"}"#, 409);
            choose!(Post, "confirm", &body, 202);
            choose!(Post, "confirm", &body, 409);
            let t = owner.pg_take().unwrap();
            assert_eq!(t.action(), Action::Connect);
            assert!(owner.pg_switch_target(t) == Some(next));
            assert!(!owner.pg_finish(t, ResultCode::Ok, 1, 0));
            assert!(owner
                .pg_bind(t, grant(current), || Some(4), &mut d, &mut p)
                .is_err());
            assert!(owner.pg_finish_at(t, ResultCode::Conflict, 1, 0, 3, 0));
            assert!(owner.grant_scope(0) == Some(current));
            assert!(owner.pg_probe_ready(boot_id, g));
            choose!(Post, "test", b"{}", 202);
            let check = owner.pg_take().unwrap();
            assert!(owner.pg_conflict(check, next, 1, 4));
            assert!(owner.pg_probe_ready(boot_id, g));
            choose!(Post, "confirm", &body, 409);
            let key = choose!(Get, "conflict", b"", 200)["key"].clone();
            let body = serde_json::to_vec(&serde_json::json!({"key":key})).unwrap();
            choose!(Post, "confirm", &body, 202);
            let t = owner.pg_take().unwrap();
            let stale = new_attempt(9, owner.next_delivery_generation().unwrap());
            let mut report = vec![0; 49152];
            let mut job = None;
            macro_rules! read_history {
                () => {
                    owner.readings_step(&mut job, "/api/v1/readings", access, &mut p, &mut report)
                };
            }
            for state in [5, 3] {
                let mut done = false;
                for _ in 0..640 {
                    if let Some(n) = read_history!().unwrap() {
                        let response: serde_json::Value =
                            serde_json::from_slice(&report[..n]).unwrap();
                        let rows = response["rows"].as_array().unwrap();
                        assert_eq!(rows.len(), 64);
                        assert!(rows.iter().all(|r| r["delivery"] == state));
                        assert_eq!(
                            response["binding_revision"],
                            if state == 5 {
                                current.revision
                            } else {
                                next.revision
                            }
                            .to_string()
                        );
                        done = true;
                        break;
                    }
                }
                assert!(done);
                if state == 5 {
                    job = None;
                    assert_eq!(read_history!(), Ok(None));
                    owner
                        .pg_bind(t, grant(next), || Some(5), &mut d, &mut p)
                        .unwrap();
                    assert_eq!(read_history!(), Err(409));
                    job = None;
                }
            }
            assert!(owner.pg_finish_at(t, ResultCode::Ok, 1, 0, 6, 0));
            assert_eq!(pg_status!(owner)["switched"], key);
            buffers = prior.into_buffers();
            assert!(owner
                .prepare_flush(&mut buffers, &mut p, 64, 32768, 7)
                .is_some());
            choose!(Post, "confirm", &body, 409);
            assert!(owner.grant_scope(0) == Some(next));
            assert_eq!(pg_status!(owner)["raw_unconfirmed"], 96);
            assert_eq!(
                pg_status!(owner)["raw_states"],
                serde_json::json!([0, 0, 96, 0, 0, 0, 0])
            );
            assert_eq!(pg_status!(owner)["raw_stored"], 0);
            let mut ch = Channel::new(0, Route::Postgres).unwrap();
            assert!(owner
                .start_delivery(&mut ch, stale, || Some(stale), |_| true, work!())
                .is_err());
            let active = owner.active().unwrap();
            let radio = Task::restore(Mock::default(), active.selection, active.peer).unwrap();
            let mut boot = Owner::attach(
                Gateway::new(radio, Gap::default()),
                Media::new(&mut chip).unwrap(),
                Some(active),
            )
            .unwrap();
            let mut owner = boot
                .open_local(volume, &mut pages, &mut d, &mut m, &mut p)
                .unwrap();
            assert!(owner.grant_scope(0) == Some(next));
            assert_eq!(pg_status!(owner)["raw_unconfirmed"], 96);
            assert_eq!(
                pg_status!(owner)["raw_states"],
                serde_json::json!([0, 0, 96, 0, 0, 0, 0])
            );
            let mut ch = Channel::new(0, Route::Postgres).unwrap();
            let a = Attempt {
                target: next.target,
                database_generation: next.generation,
                binding_revision: next.revision,
                ..new_attempt(10, owner.next_delivery_generation().unwrap())
            };
            // Publish a new batch after the first eight statuses were rendered.
            report.fill(0);
            let mut reading = None;
            let path = "/api/v1/readings?before=65";
            for _ in 0..640 {
                assert_eq!(
                    owner.readings_step(&mut reading, path, access, &mut p, &mut report),
                    Ok(None)
                );
                if report[0] == b'{' {
                    break;
                }
            }
            assert_eq!(report[0], b'{');
            assert_eq!(
                owner
                    .start_delivery(&mut ch, a, || Some(a), |_| true, work!())
                    .unwrap(),
                64
            );
            let frames = owner
                .delivery_request(&mut ch, Some(&a), "test.invalid", &mut head)
                .unwrap();
            let mut claimed = Vec::new();
            for row in frames[1][HEADER..].chunks_exact(atomfast_core::batch::WIDTH) {
                let frame = Raw::decode(row).unwrap();
                claimed.push(frame.position.seq);
                assert_eq!(
                    Raw::decode(row).unwrap().position.operation,
                    Operation::Verify
                );
            }
            assert!(claimed.iter().any(|&v| v <= 8));
            for _ in 0..16 {
                if let Some(n) = owner
                    .readings_step(&mut reading, path, access, &mut p, &mut report)
                    .unwrap()
                {
                    let reply: serde_json::Value = serde_json::from_slice(&report[..n]).unwrap();
                    let rows = reply["rows"].as_array().unwrap();
                    assert_eq!(rows.len(), 64);
                    for (i, row) in rows.iter().enumerate() {
                        assert_eq!(
                            row["delivery"],
                            if claimed.contains(&(i as u64 + 1)) {
                                2
                            } else {
                                3
                            }
                        );
                    }
                    return;
                }
            }
            panic!("delivery snapshot did not finish");
        }
        if let Retry(period, jitter) = case {
            use atomfast_gateway::pg_control::ResultCode;
            let g = owner.active().unwrap().generation;
            let boot = owner.boot();
            assert!(owner.pg_worker(boot, g, true));
            owner.pg_poll(200, period, || jitter);
            let mut ticket = owner.pg_take().unwrap();
            let mut now = 1000;
            for (i, ms) in [1000u64, 5000, 30000, 120000, 120000]
                .into_iter()
                .enumerate()
            {
                assert!(owner.pg_finish_at(ticket, ResultCode::Network, 1, 0, now, jitter));
                let due = now + (ms + if jitter == 0 { 0 } else { ms / 8 }) * 1000;
                let status = pg_status!(owner);
                assert_eq!(status["raw_unconfirmed"], owner.local_records());
                assert_eq!(status["retry_at_us"], due);
                assert_eq!(status["auto_blocked"], false);
                if i == 0 {
                    assert!(owner.pg_probe_ready(boot, g));
                    owner.pg_poll(due, period, || panic!());
                    assert!(owner.pg_take().is_none());
                    assert!(owner.pg_worker(boot, g, true));
                    now = due + 1;
                } else {
                    assert!(owner.pg_worker(boot, g, true));
                    let before = owner.local_records();
                    owner
                        .local_cycle(
                            now + 1,
                            Buffer::Scratch(&mut bytes),
                            profile,
                            &mut d,
                            &mut m,
                            &mut p,
                        )
                        .unwrap();
                    assert!(owner.local_records() > before);
                    owner.pg_poll(due - 1, period, || panic!());
                    assert!(owner.pg_take().is_none());
                    now = due;
                }
                owner.pg_poll(now, period, || jitter);
                ticket = owner
                    .pg_take()
                    .expect("retry must survive a probe-only poll");
            }
            assert!(owner.pg_finish_at(ticket, ResultCode::Auth, 1, 0, now + 1, jitter));
            assert!(owner.pg_worker(boot, g, true));
            let status = pg_status!(owner);
            assert_eq!(status["auto_blocked"], true);
            assert!(status["retry_at_us"].is_null());
            owner.pg_poll(now + 4_000_000_000, period, || panic!());
            assert!(owner.pg_take().is_none());
            return;
        }
        // This record is still unsent. After the witness below it must not be selected again.
        let restored = owner.raw_profile(&mut p).unwrap();
        assert_eq!(restored.first.dictionary_revision, 1);
        let mut buf = [0; 1024];
        let mut wire = [0; 2048];
        let stale = new_attempt(30, owner.next_delivery_generation().unwrap());
        let mut storage = [[0; 1024]; 2];
        let deps = owner.dependencies(1, &mut storage, &mut p).unwrap();
        let mut channel = Channel::new(0, Route::Postgres).unwrap();
        // A failed handoff must close the durable claim before the next request.
        let mut queued = atomfast_gateway::cold::dispatch::Flush::new(deps, 10, 4096).unwrap();
        let lost = new_attempt(29, owner.next_delivery_generation().unwrap());
        let packet = owner
            .flush_request(&mut queued, lost, || Some(lost), work!())
            .unwrap()
            .unwrap();
        assert_eq!(packet.binding, volume.binding);
        assert_eq!(queued.pending(), Some(lost));
        assert!(owner
            .flush_request(&mut queued, stale, || Some(stale), work!())
            .is_err());
        assert_eq!(
            owner
                .flush_reply(&mut queued, lost, None, || None, work!())
                .unwrap(),
            Reception::Lost
        );
        assert!(queued.pending().is_none());
        let bad = new_attempt(28, owner.next_delivery_generation().unwrap());
        let packet = owner
            .flush_request(&mut queued, bad, || Some(bad), work!())
            .unwrap()
            .unwrap();
        let count = usize::from(packet.bytes[123]);
        let mut malformed = b"2\0\0\0\x04D".to_vec();
        let size = HEADER + count * ROW;
        malformed.extend_from_slice(&((size + 10) as u32).to_be_bytes());
        malformed.extend_from_slice(&[0, 1]);
        malformed.extend_from_slice(&(size as u32).to_be_bytes());
        malformed.extend_from_slice(&bad.response_header(count).unwrap());
        malformed.resize(malformed.len() + count * ROW, 0);
        malformed.extend_from_slice(b"C\0\0\0\x09CALL\0Z\0\0\0\x05I");
        assert_eq!(
            owner
                .flush_reply(&mut queued, bad, Some(&malformed), || Some(bad), work!())
                .unwrap(),
            Reception::Lost
        );
        let mut deps = queued.into_dependencies().unwrap();
        use ManifestStatus::{Send, Verify, Waiting};
        for (id, kind, state, result) in [
            (31, 7, Verify, Some([8, 8])),
            (32, 7, Send, None), // The insert may have committed.
            (33, 7, Verify, Some([1, 0])),
            (34, 8, Verify, Some([8, 8])),
            (35, 8, Send, Some([3, 3])),
            (36, 8, Waiting, Some([2, 0])),
        ] {
            assert_eq!(deps.next(), Some((kind, state)));
            let a = new_attempt(id, owner.next_delivery_generation().unwrap());
            assert!(owner
                .start_confirmed_delivery(&mut channel, &deps, a, || Some(a), work!())
                .is_err());
            let n = owner
                .begin_dependencies(&mut deps, a, || Some(a), &mut wire, work!())
                .unwrap();
            let obj = restored.object(restored.first, kind, &mut buf).unwrap();
            let count = obj.count();
            assert_eq!(n, HEADER + count * WIDTH);
            let mut answer = vec![0; HEADER + count * ROW];
            answer[..HEADER].copy_from_slice(&a.response_header(count).unwrap());
            for (i, row) in answer[HEADER..].chunks_exact_mut(ROW).enumerate() {
                let op = if state == Send {
                    Operation::Insert
                } else {
                    Operation::Verify
                };
                let part = obj.part(i as u32, op).unwrap();
                let k = HEADER + i * WIDTH;
                assert_eq!(wire[k..k + WIDTH], part.encode());
                row[..58].copy_from_slice(&part.identity());
                row[58..60].copy_from_slice(&result.unwrap_or([1, 0]));
                row[60..].copy_from_slice(&(i as u32).to_le_bytes());
            }
            assert!(owner
                .complete_dependencies(&mut deps, stale, &wire[..n], None, || None, work!())
                .is_err());
            owner
                .complete_dependencies(
                    &mut deps,
                    a,
                    &wire[..n],
                    result.map(|_| answer.as_slice()),
                    || Some(a),
                    work!(),
                )
                .unwrap();
        }
        assert_eq!(deps.next(), None);
        assert!(deps.confirmed(restored.first));
        let mut other_source = restored.first;
        other_source.config_revision += 1;
        assert!(!deps.confirmed(other_source));
        if many {
            use atomfast_gateway::pg_control::{Action, ResultCode};
            let g = owner.active().unwrap().generation;
            assert!(owner.pg_worker(owner.boot(), g, true));
            owner.pg_poll(0, 10, || 0);
            let t = owner.pg_take().unwrap();
            assert_eq!(t.action(), Action::Flush);
            let (size, limit) = if mixed || burst {
                (64, 32768)
            } else {
                (10, 4096)
            };
            let mut q = atomfast_gateway::cold::dispatch::Flush::new(deps, size, limit).unwrap();
            let mut seen = std::collections::BTreeSet::new();
            if burst {
                owner.freeze_delivery(&mut q, &mut p).unwrap();
                for now in 200..300 {
                    owner
                        .local_cycle(
                            now,
                            Buffer::Scratch(&mut bytes),
                            profile,
                            &mut d,
                            &mut m,
                            &mut p,
                        )
                        .unwrap();
                    if owner.local_records() == 176 {
                        break;
                    }
                }
                assert_eq!(owner.local_records(), 176);
                // Failure before a durable claim must preserve both queues.
                let a = new_attempt(80, owner.next_delivery_generation().unwrap());
                assert!(owner.flush_request(&mut q, a, || None, work!()).is_err());
                assert!(q.pending().is_none());
            }
            if dual {
                let mut nonce = 0;
                let mut batches = 0;
                while q.more() {
                    let mut replies = Vec::new();
                    for worker in 0..2 {
                        nonce += 1;
                        assert!(nonce < 20);
                        let a = Attempt {
                            worker,
                            attempt: [nonce; 24],
                            ..new_attempt(62 + worker, owner.next_delivery_generation().unwrap())
                        };
                        let Some(packet) =
                            owner.flush_request(&mut q, a, || Some(a), work!()).unwrap()
                        else {
                            continue;
                        };
                        batches += 1;
                        assert_eq!(packet.bytes[122], worker);
                        let n = usize::from(packet.bytes[123]);
                        if burst {
                            let seq: Vec<_> = packet.bytes[HEADER..]
                                .chunks_exact(atomfast_core::batch::WIDTH)
                                .map(|row| Raw::decode(row).unwrap().position.seq)
                                .collect();
                            let expected: Vec<u64> = match batches {
                                1 => (97..=116).chain(1..=44).collect(),
                                2 => (117..=136).chain(45..=88).collect(),
                                3 => (137..=156).chain(89..=96).chain(157..=176).collect(),
                                _ => panic!("unexpected extra batch"),
                            };
                            assert_eq!(seq, expected);
                        }
                        if mixed {
                            let seq: Vec<_> = packet.bytes[HEADER..]
                                .chunks_exact(atomfast_core::batch::WIDTH)
                                .map(|row| Raw::decode(row).unwrap().position.seq)
                                .collect();
                            let expected: Vec<u64> = match batches {
                                1 => (1..=64).collect(),
                                2 => (161..=180).chain(65..=108).collect(),
                                3 => (181..=200).chain(109..=152).collect(),
                                4 => (201..=205).chain(153..=160).collect(),
                                5 => vec![206],
                                _ => panic!("unexpected extra batch"),
                            };
                            assert_eq!(seq, expected);
                            if matches!(batches, 1 | 4) {
                                let target = if batches == 1 { 205 } else { 206 };
                                for now in (200 * batches)..(200 * batches + 70) {
                                    owner
                                        .local_cycle(
                                            now,
                                            Buffer::Scratch(&mut bytes),
                                            profile,
                                            &mut d,
                                            &mut m,
                                            &mut p,
                                        )
                                        .unwrap();
                                    if owner.local_records() == target {
                                        break;
                                    }
                                }
                                assert_eq!(owner.local_records(), target);
                            }
                        }
                        let mut body = a.response_header(n).unwrap().to_vec();
                        for (i, row) in packet.bytes[HEADER..]
                            .chunks_exact(atomfast_core::batch::WIDTH)
                            .enumerate()
                        {
                            let r = Raw::decode(row).unwrap();
                            assert_eq!(r.position.operation, Operation::Insert);
                            assert!(seen.insert(r.position.identity()));
                            body.extend_from_slice(&r.position.identity());
                            body.extend_from_slice(&[2, 0]);
                            body.extend_from_slice(&(i as u32).to_le_bytes());
                        }
                        let mut answer = b"2\0\0\0\x04D".to_vec();
                        answer.extend_from_slice(&((body.len() + 10) as u32).to_be_bytes());
                        answer.extend_from_slice(&[0, 1]);
                        answer.extend_from_slice(&(body.len() as u32).to_be_bytes());
                        answer.extend_from_slice(&body);
                        answer.extend_from_slice(b"C\0\0\0\x09CALL\0Z\0\0\0\x05I");
                        replies.push((a, answer));
                        assert!(!q.restart(10, 4096));
                        assert!(owner.flush_request(&mut q, a, || Some(a), work!()).is_err());
                    }
                    if batches == 2 {
                        assert_eq!(replies.len(), 2);
                    }
                    for (a, answer) in replies.into_iter().rev() {
                        let wrong = Attempt {
                            worker: a.worker ^ 1,
                            ..a
                        };
                        assert_eq!(
                            owner
                                .flush_reply(&mut q, wrong, Some(&answer), || Some(wrong), work!())
                                .unwrap(),
                            Reception::Stale
                        );
                        assert_eq!(
                            owner
                                .flush_reply(&mut q, a, Some(&answer), || Some(a), work!())
                                .unwrap(),
                            Reception::Processed
                        );
                    }
                    assert!(q.pending().is_none());
                }
                if burst {
                    assert_eq!(batches, 3);
                    assert_eq!(seen.len(), 176);
                    assert!(owner.pg_finish_at(t, ResultCode::Ok, 1000, 176, 1_000_000, 0));
                    owner.pg_poll(11_000_000, 10, || 0);
                    assert!(owner.pg_take().is_none());
                    return;
                }
                if mixed {
                    assert_eq!(batches, 5);
                    assert_eq!(seen.len(), 206);
                    assert!(owner.pg_finish_at(t, ResultCode::Ok, 1000, 206, 1_000_000, 0));
                    owner.pg_poll(11_000_000, 10, || 0);
                    assert!(owner.pg_take().is_none());
                    return;
                }
                assert_eq!(batches, 10);
                assert_eq!(seen.len(), 96);
                assert!(owner.pg_finish_at(t, ResultCode::Ok, 1000, 96, 1_000_000, 0));
                owner.pg_poll(11_000_000, 10, || 0);
                assert!(owner.pg_take().is_none());
                return;
            }
            let mut sizes = Vec::new();
            let mut verified = false;
            for id in 1..=16 {
                if !q.more() {
                    break;
                }
                let a = Attempt {
                    attempt: [id; 24],
                    ..new_attempt(62, owner.next_delivery_generation().unwrap())
                };
                let Some(packet) = owner.flush_request(&mut q, a, || Some(a), work!()).unwrap()
                else {
                    continue;
                };
                let count = usize::from(packet.bytes[123]);
                let mut body = a.response_header(count).unwrap().to_vec();
                let raw = q.raw_pending();
                if !raw {
                    assert!(changed && !verified);
                    assert_eq!(seen.len(), 13);
                    let mut second = restored.first;
                    second.config_revision = revision.unwrap();
                    second.dictionary_revision = 3;
                    let object = restored.object(second, 8, &mut buf).unwrap();
                    assert_eq!(object.count(), count);
                    for j in 0..count {
                        let part = object.part(j as u32, Operation::Verify).unwrap();
                        let k = HEADER + j * WIDTH;
                        assert_eq!(packet.bytes[k..k + WIDTH], part.encode());
                        body.extend_from_slice(&part.identity());
                        body.extend_from_slice(&[2, 0]);
                        body.extend_from_slice(&(j as u32).to_le_bytes());
                    }
                    verified = true;
                } else {
                    sizes.push(count);
                    for (i, row) in packet.bytes[HEADER..]
                        .chunks_exact(atomfast_core::batch::WIDTH)
                        .enumerate()
                    {
                        let r = Raw::decode(row).unwrap();
                        assert_eq!(r.position.operation, Operation::Insert);
                        if changed {
                            let config = u64::from_le_bytes(r.slot[48..56].try_into().unwrap());
                            assert_eq!(r.dictionary_revision, if verified { 3 } else { 1 });
                            assert_eq!(
                                config,
                                if verified {
                                    revision.unwrap()
                                } else {
                                    restored.first.config_revision
                                }
                            );
                        }
                        assert!(seen.insert(r.position.identity()));
                        body.extend_from_slice(&r.position.identity());
                        body.extend_from_slice(&[2, 0]);
                        body.extend_from_slice(&(i as u32).to_le_bytes());
                    }
                }
                let mut envelope = b"2\0\0\0\x04D".to_vec();
                envelope.extend_from_slice(&((body.len() + 10) as u32).to_be_bytes());
                envelope.extend_from_slice(&[0, 1]);
                envelope.extend_from_slice(&(body.len() as u32).to_be_bytes());
                envelope.extend_from_slice(&body);
                envelope.extend_from_slice(b"C\0\0\0\x09CALL\0Z\0\0\0\x05I");
                if raw && count > 1 {
                    // A missing dependency at one index must never mask a
                    // revoked grant at another. This probe does not apply the reply.
                    let mut mixed = envelope.clone();
                    let first = 16 + HEADER + 58;
                    mixed[first..first + 2].copy_from_slice(&[3, 3]);
                    assert_eq!(q.raw_receipts(&mixed), Some((count as u64 - 1, false)));
                    mixed[first + ROW..first + ROW + 2].copy_from_slice(&[6, 6]);
                    assert_eq!(q.raw_receipts(&mixed), None);
                }
                assert_eq!(
                    q.raw_receipts(&envelope),
                    raw.then_some((count as u64, true))
                );
                assert_eq!(
                    owner
                        .flush_reply(&mut q, a, Some(&envelope), || Some(a), work!())
                        .unwrap(),
                    Reception::Processed
                );
            }
            if changed {
                assert!(verified);
                assert_eq!(sizes, [10, 3, 10, 10, 10, 10, 10, 10, 10, 10, 3]);
            } else {
                assert_eq!(sizes, [10, 10, 10, 10, 10, 10, 10, 10, 10, 6]);
            }
            assert_eq!(seen.len(), 96);
            assert!(!q.more());
            assert!(owner.pg_finish_at(t, ResultCode::Ok, 1000, 96, 1_000_000, 0));
            owner.pg_poll(11_000_000, 10, || 0);
            assert!(owner.pg_take().is_none());
            assert_eq!(owner.local_records(), 96);
            assert_eq!(pg_status!(owner)["raw_unconfirmed"], 0);
            return;
        }
        assert_eq!(Channel::raw_limit(1000, 32768), Some(64));
        assert_eq!(Channel::raw_limit(10, 4096), Some(10));
        assert_eq!(Channel::raw_limit(64, 4096), Some(22));
        assert_eq!(Channel::raw_limit(64, HEADER + 176 - 1), None);
        assert_eq!(Channel::raw_limit(0, 4096), None);
        let mut ch = Channel::new(0, Route::Http).unwrap();
        let mut a = new_attempt(1, owner.next_delivery_generation().unwrap());
        a.attempt =
            atomfast_core::loss::attempt_id(volume.accounting_area.unwrap(), a.batch_generation)
                .unwrap();
        assert!(owner
            .start_delivery(&mut ch, a, || None, |_| true, work!())
            .is_err());
        assert_eq!(
            owner
                .start_confirmed_delivery(&mut ch, &deps, a, || Some(a), work!())
                .unwrap(),
            1
        );
        let frames = owner
            .delivery_request(&mut ch, Some(&a), "test.invalid", &mut head)
            .unwrap();
        assert!(frames[0].starts_with(b"POST /v1/batches "));
        let r = Raw::decode(&frames[1][HEADER..]).unwrap();
        assert_eq!(r.position.operation, Operation::Insert);
        let orig = *r.slot;
        assert_eq!(
            owner
                .receive_delivery(
                    &mut ch,
                    a,
                    Some(b"HTTP/1.1 200 OK\r\n"),
                    || Some(a),
                    work!()
                )
                .unwrap(),
            Reception::Pending
        );
        (owner.active().unwrap(), a, orig)
    };
    use atomfast_gateway::media::{Flash, Partition};
    struct ReadFault<'a>(&'a mut flash::Chip, &'a Cell<bool>);
    impl Flash for ReadFault<'_> {
        type Error = ();
        fn check_s1(&mut self, n: u32, p: Partition) -> Result<(), ()> {
            self.0.check_s1(n, p)
        }
        fn read(&mut self, p: Partition, o: u32, b: &mut [u8]) -> Result<(), ()> {
            if self.1.replace(false) {
                return Err(());
            }
            self.0.read(p, o, b)
        }
        fn erase_sector(&mut self, p: Partition, o: u32) -> Result<(), ()> {
            self.0.erase_sector(p, o)
        }
        fn program(&mut self, p: Partition, o: u32, b: &[u8]) -> Result<(), ()> {
            self.0.program(p, o, b)
        }
    }
    // Erase volatile scratch before remount. Both halves must come from flash.
    pair.fill([0; PAGE]);
    let fault = Cell::new(false);
    let radio = Task::restore(Mock::default(), active.selection, active.peer).unwrap();
    let mut boot = Owner::attach(
        Gateway::new(radio, Gap::default()),
        Media::new(ReadFault(&mut chip, &fault)).unwrap(),
        Some(active),
    )
    .unwrap();
    let mut owner = boot
        .open_local_with_delivery(
            volume,
            &mut pages,
            &mut d,
            &mut m,
            &mut p,
            Some(BootBuffers {
                pair: &mut pair,
                patches: &mut patches,
            }),
        )
        .unwrap();
    for part in &pair {
        let persisted = part[64 + 72..64 + 96].try_into().unwrap();
        assert_eq!(persisted, old.attempt);
        assert_eq!(
            atomfast_core::loss::attempt_number(volume.accounting_area.unwrap(), persisted),
            Some(old.batch_generation)
        );
    }
    let profile = owner.raw_profile(&mut p).unwrap();
    assert_eq!(profile.board, volume.board);
    assert_eq!(profile.instance, volume.instance);
    assert_eq!(profile.first.device, 0x010203040506);
    {
        use atomfast_gateway::pg_control::{Action, ResultCode};
        let generation = owner.active().unwrap().generation;
        let boot = owner.boot();
        assert!(owner.pg_worker(boot, generation, true));
        owner.pg_poll(0, 3600, || 0);
        let t = owner.pg_take().unwrap();
        assert_eq!(t.action(), Action::Flush);
        owner.pg_poll(1, 3600, || panic!());
        assert!(owner.pg_take().is_none());
        assert!(owner.pg_finish_at(t, ResultCode::Network, 1, 0, 1_000, 0));
        assert!(owner.pg_worker(boot, generation, true));
        owner.pg_poll(1_000_999, 3600, || panic!());
        assert!(owner.pg_take().is_none());
        owner.pg_poll(1_001_000, 3600, || panic!());
        let t = owner.pg_take().unwrap();
        assert!(owner.pg_finish_at(t, ResultCode::Ok, 3, 0, 1_004_000, 0));
    }

    let mut manifest = [0u8; 1024];
    let object = profile.object(profile.first, 7, &mut manifest).unwrap();
    let mut data = Vec::new();
    for i in 0..object.count() {
        data.extend_from_slice(object.part(i as u32, Operation::Insert).unwrap().payload());
    }
    let parsed: serde_json::Value = serde_json::from_slice(&data).unwrap();
    assert_eq!(parsed["origin_board"]["id"], "020202020202");
    assert_eq!(parsed["accounting_area"], "15".repeat(24));
    assert_eq!(parsed["accounting_index"], "1");
    assert!(data.starts_with(br#"{"accounting_area":""#));
    let mut legacy = profile;
    legacy.accounting_area = None;
    let mut legacy_buf = [0; 1024];
    let prior = legacy.object(profile.first, 7, &mut legacy_buf).unwrap();
    let old_bytes: Vec<_> = (0..prior.count())
        .flat_map(|i| {
            prior
                .part(i as u32, Operation::Insert)
                .unwrap()
                .payload()
                .to_vec()
        })
        .collect();
    assert!(old_bytes.starts_with(br#"{"channels":"#));
    assert_eq!(
        &data[data.iter().position(|&x| x == b'[').unwrap()..],
        &old_bytes[br#"{"channels":"#.len()..]
    );
    for invalid in [profile.instance, [0; 24], [255; 24]] {
        legacy.accounting_area = Some(invalid);
        assert!(legacy.object(profile.first, 7, &mut legacy_buf).is_none());
    }
    assert_eq!(parsed["detector"]["id"], "010203040506");
    // The interrupted raw insert is still local. On a fresh connection
    // verify both manifests, then the original reading, without reinserting it.
    let mut storage = [[0; 1024]; 2];
    let mut slot = atomfast_gateway::cold::dispatch::FlushBuffers::new(&mut storage);
    let initial = pg_status!(owner);
    assert_eq!(initial["raw_unconfirmed"], 1);
    assert_eq!(initial["raw_stored"], 0);
    assert_eq!(
        initial["raw_states"],
        serde_json::json!([0, 0, 1, 0, 0, 0, 0])
    );
    assert_eq!(initial["prepare_error"], "");
    assert!(initial["prepare_retry_at_us"].is_null());
    fault.set(true);
    assert!(owner
        .prepare_flush(&mut slot, &mut p, 10, 4096, 42)
        .is_none());
    assert!(!fault.get());
    let failed = pg_status!(owner);
    assert_eq!(failed["prepare_error"], "storage");
    assert_eq!(failed["prepare_retry_at_us"], 1_000_042);
    for key in [
        "sessions",
        "failed",
        "err",
        "raw_unconfirmed",
        "retry_at_us",
    ] {
        assert_eq!(failed[key], initial[key]);
    }
    fault.set(true);
    assert!(owner
        .prepare_flush(&mut slot, &mut p, 10, 4096, 1_000_041)
        .is_none());
    assert!(fault.get(), "read before retry deadline");
    assert!(owner
        .prepare_flush(&mut slot, &mut p, 10, 4096, 1_000_042)
        .is_none());
    assert!(!fault.get(), "no second read");
    assert_eq!(pg_status!(owner)["prepare_retry_at_us"], 2_000_042);
    assert!(owner
        .prepare_flush(&mut slot, &mut p, 9, 4096, 2_000_042)
        .is_none());
    let invalid = pg_status!(owner);
    assert_eq!(invalid["prepare_error"], "limits");
    assert!(invalid["prepare_retry_at_us"].is_null());
    let mut q = owner
        .prepare_flush(&mut slot, &mut p, 10, 4096, 2_000_042)
        .unwrap();
    assert!(owner
        .prepare_flush(&mut slot, &mut p, 10, 4096, 3_000_042)
        .is_none());
    let recovered = pg_status!(owner);
    assert_eq!(recovered["prepare_error"], "");
    assert!(recovered["prepare_retry_at_us"].is_null());
    assert_eq!(recovered["raw_unconfirmed"], 1);
    for (i, kind) in [7, 8, 1].into_iter().enumerate() {
        let a = Attempt {
            attempt: [50 + i as u8; 24],
            ..new_attempt(49, owner.next_delivery_generation().unwrap())
        };
        assert!(q.more());
        let packet = owner
            .flush_request(&mut q, a, || Some(a), work!())
            .unwrap()
            .unwrap();
        assert_eq!(q.pending(), Some(a));
        assert!(!q.restart(10, 4096));
        assert_eq!(q.raw_pending(), kind == 1);
        let count = usize::from(packet.bytes[123]);
        let mut body = a.response_header(count).unwrap().to_vec();
        let mut bytes = [0; 1024];
        if kind == 1 {
            let r = Raw::decode(&packet.bytes[HEADER..]).unwrap();
            assert_eq!(r.position.operation, Operation::Verify);
            assert_eq!(*r.slot, original);
            body.extend_from_slice(&r.position.identity());
            body.extend_from_slice(&[1, 0, 0, 0, 0, 0]);
        } else {
            let obj = profile.object(profile.first, kind, &mut bytes).unwrap();
            assert_eq!(obj.count(), count);
            for j in 0..count {
                let part = obj.part(j as u32, Operation::Verify).unwrap();
                let k = HEADER + j * WIDTH;
                assert_eq!(packet.bytes[k..k + WIDTH], part.encode());
                body.extend_from_slice(&part.identity());
                body.extend_from_slice(&[1, 0]);
                body.extend_from_slice(&(j as u32).to_le_bytes());
            }
        }
        let mut envelope = b"2\0\0\0\x04D".to_vec();
        envelope.extend_from_slice(&((body.len() + 10) as u32).to_be_bytes());
        envelope.extend_from_slice(&[0, 1]);
        envelope.extend_from_slice(&(body.len() as u32).to_be_bytes());
        envelope.extend_from_slice(&body);
        envelope.extend_from_slice(b"C\0\0\0\x09CALL\0Z\0\0\0\x05I");
        assert_eq!(q.raw_receipts(&envelope), (kind == 1).then_some((0, true)));
        assert_eq!(
            owner
                .flush_reply(&mut q, a, Some(&envelope), || Some(a), work!())
                .unwrap(),
            Reception::Processed
        );
        assert!(q.pending().is_none());
    }
    assert!(!q.more());
    assert!(q.restart(10, 4096));
    assert!(q.more());
    assert_eq!(
        q.into_dependencies().unwrap().next(),
        Some((7, ManifestStatus::Verify))
    );
    assert_eq!(owner.local_records(), 1);
    let stored = pg_status!(owner);
    assert_eq!(stored["raw_stored"], 1);
    assert_eq!(stored["raw_unconfirmed"], 1);
    // Restore from flash before any independent witness is available.
    let active = owner.active().unwrap();
    let radio = Task::restore(
        if matches!(case, Full | StoredFull) {
            Mock(None, 0, 19, None)
        } else {
            Mock::default()
        },
        active.selection,
        active.peer,
    )
    .unwrap();
    let mut boot = Owner::attach(
        Gateway::new(radio, Gap::default()),
        Media::new(ReadFault(&mut chip, &fault)).unwrap(),
        Some(active),
    )
    .unwrap();
    let mut owner = boot
        .open_local_with_delivery(
            volume,
            &mut pages,
            &mut d,
            &mut m,
            &mut p,
            Some(BootBuffers {
                pair: &mut pair,
                patches: &mut patches,
            }),
        )
        .unwrap();
    let restored = pg_status!(owner);
    assert_eq!(restored["raw_stored"], 1);
    assert_eq!(
        restored["raw_states"],
        serde_json::json!([0, 0, 0, 1, 0, 0, 0])
    );
    assert_eq!(restored["raw_unconfirmed"], 1);
    let recovered =
        atomfast_core::loss::attempt_number(volume.accounting_area.unwrap(), old.attempt).unwrap();
    assert_eq!(recovered, old.batch_generation);
    assert!(owner.next_delivery_generation().unwrap() > recovered);
    if case != StoredFull {
        for id in 2..=5 {
            let mut ch = Channel::new(
                0,
                if id == 2 {
                    Route::Postgres
                } else {
                    Route::Http
                },
            )
            .unwrap();
            let a = new_attempt(id, owner.next_delivery_generation().unwrap());
            let n = owner
                .start_delivery(&mut ch, a, || Some(a), |_| true, work!())
                .unwrap();
            if id == 5 {
                assert_eq!(n, 0);
                break;
            }
            let in_flight = pg_status!(owner);
            assert_eq!(in_flight["raw_stored"], 0);
            assert_eq!(
                in_flight["raw_states"],
                serde_json::json!([0, 1, 0, 0, 0, 0, 0])
            );
            assert_eq!(in_flight["raw_unconfirmed"], 1);
            assert_eq!(n, 1);
            let frames = owner
                .delivery_request(&mut ch, Some(&a), "test.invalid", &mut head)
                .unwrap();
            let r = Raw::decode(&frames[1][HEADER..]).unwrap();
            assert_eq!(r.position.operation, Operation::Verify);
            assert_eq!(*r.slot, original);
            let mut body = [0; HEADER + ROW];
            body[..HEADER].copy_from_slice(&a.response_header(1).unwrap());
            body[HEADER..HEADER + 58].copy_from_slice(&r.position.identity());
            let mut transport = Vec::new();
            if id == 2 {
                assert_eq!(frames[0][0], b'B');
                assert_eq!(frames[2], atomfast_core::pg::END);
                body[HEADER + 58] = Outcome::Stored as u8;
                transport.extend_from_slice(b"2\0\0\0\x04D");
                transport.extend_from_slice(&((10 + body.len()) as u32).to_be_bytes());
                transport.extend_from_slice(&[0, 1]);
                transport.extend_from_slice(&(body.len() as u32).to_be_bytes());
                transport.extend_from_slice(&body);
                transport.extend_from_slice(b"C\0\0\0\x09CALL\0Z\0\0\0\x05I");
            } else {
                body[HEADER + 58] = Outcome::Witnessed as u8;
                transport.extend_from_slice(b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 192\r\n\r\n");
                transport.extend_from_slice(&body);
            }
            let mut rx = [0; atomfast_gateway::batch_http::RESPONSE];
            let route = if id == 2 {
                Route::Postgres
            } else {
                Route::Http
            };
            let (transport, decoded) = fragmented(a, route, frames, &transport, &mut rx);
            assert_eq!(decoded, body);
            assert_eq!(
                owner
                    .receive_delivery(&mut ch, old, None, || Some(a), work!())
                    .unwrap(),
                Reception::Stale
            );
            assert_eq!(
                owner
                    .receive_delivery(
                        &mut ch,
                        a,
                        Some(&transport[..transport.len() - 1]),
                        || Some(a),
                        work!()
                    )
                    .unwrap(),
                Reception::Pending
            );
            // Lose authorization at the last check before publishing the applied
            // result, after the response itself has been durably recorded.
            let before = owner.next_delivery_generation().unwrap();
            let mut checks = 0;
            let result = owner
                .receive_delivery(
                    &mut ch,
                    a,
                    Some(transport),
                    || {
                        checks += 1;
                        (id != 3 || checks < 6).then_some(a)
                    },
                    work!(),
                )
                .unwrap();
            if id == 3 {
                assert_eq!(checks, 6);
                assert_eq!(result, Reception::Lost);
            } else {
                assert_eq!(result, Reception::Processed);
            }
            let after = pg_status!(owner);
            assert_eq!(after["raw_stored"], u32::from(id == 2));
            assert_eq!(after["raw_unconfirmed"], u32::from(id != 4));
            assert_eq!(
                after["raw_states"],
                serde_json::json!([
                    0,
                    0,
                    u32::from(id == 3),
                    u32::from(id == 2),
                    u32::from(id == 4),
                    0,
                    0
                ])
            );
            assert_eq!(owner.next_delivery_generation(), Some(before + 3));
            assert_eq!(
                owner
                    .receive_delivery(&mut ch, a, Some(transport), || Some(a), work!())
                    .unwrap(),
                Reception::Stale
            );
        }
        assert_eq!(owner.local_records(), 1);

        assert_eq!(pg_status!(owner)["raw_unconfirmed"], 0);
        owner.pg_poll(3_600_000_000, 3600, || 0);
        assert!(
            owner.pg_take().is_none(),
            "witnessed rows must not wake the sender"
        );
    }
    if matches!(case, Full | StoredFull) {
        let mut bytes = wifi_record::initial();
        let profile = LocalProfile {
            first_dictionary: 1,
            event_dictionary: 2,
            targets: [97965, 0, 0],
        };
        let mut tick = 1;
        for expected in if case == StoredFull {
            ["1", "2"]
        } else {
            ["0", "1"]
        } {
            loop {
                tick += 1;
                assert!(tick < 98000);
                let full = owner.local_records() == 97965;
                if matches!(
                    owner
                        .local_cycle(
                            tick,
                            Buffer::Scratch(&mut bytes),
                            profile,
                            &mut d,
                            &mut m,
                            &mut p
                        )
                        .unwrap(),
                    Cycle::Reading(..)
                ) && full
                {
                    break;
                }
            }
            let report = pg_status!(owner);
            assert_eq!(report["raw_unconfirmed"], 97965);
            assert_eq!(
                report["raw_states"],
                serde_json::json!([97965, 0, 0, 0, 0, 0, 0])
            );
            let mut out = [0; 768];
            let summary = owner.loss_summary(
                atomfast_gateway::http::Access {
                    authorized: true,
                    command: USER,
                },
                &mut d,
                &mut p,
                &mut out,
            );
            assert_eq!(summary.status, 200);
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(summary.json).unwrap()["raw"],
                expected
            );
        }
        if case == StoredFull {
            use atomfast_core::fragment::{Fragment, WIDTH};
            use atomfast_gateway::afm_store::loss_store::export::Access;
            let area = volume.accounting_area.unwrap();
            let access = Access {
                epoch: 9,
                eligible: 1,
                debt: 1,
                dependencies: 0,
                full_due: false,
                dictionary: 1,
            };
            for _ in 2..88 {
                tick += 1;
                assert!(matches!(
                    owner
                        .local_cycle(
                            tick,
                            Buffer::Scratch(&mut bytes),
                            profile,
                            &mut d,
                            &mut m,
                            &mut p
                        )
                        .unwrap(),
                    Cycle::Reading(..)
                ));
            }
            let envelope_for = |a: Attempt, wire: &[u8], code: u8| {
                let n = wire.len();
                let mut reply = a.response_header((n - HEADER) / WIDTH).unwrap().to_vec();
                for (i, b) in wire[HEADER..n].chunks_exact(WIDTH).enumerate().rev() {
                    let mut r = [0; 64];
                    r[..58].copy_from_slice(&Fragment::decode(b).unwrap().identity());
                    let fault = code;
                    let code = if (11..=13).contains(&fault) {
                        if fault == 13 && i == 43 {
                            4
                        } else {
                            1
                        }
                    } else if code == 10 {
                        if i != 1 {
                            1
                        } else {
                            8
                        }
                    } else {
                        code
                    };
                    r[58] = if code == 9 { 1 } else { code };
                    r[59] = if code > 2 && code != 9 { code } else { 0 };
                    r[60..].copy_from_slice(&(i as u32).to_le_bytes());
                    if fault == 11 && i == 0 {
                        r[60] = 1;
                    }
                    if fault == 12 && i == 32 {
                        r[28] ^= 1;
                    }
                    reply.extend(r);
                }
                let mut envelope = b"2\0\0\0\x04D".to_vec();
                envelope.extend_from_slice(&((reply.len() + 10) as u32).to_be_bytes());
                envelope.extend_from_slice(&[0, 1]);
                envelope.extend_from_slice(&(reply.len() as u32).to_be_bytes());
                envelope.extend_from_slice(&reply);
                envelope.extend_from_slice(b"C\0\0\0\x09CALL\0Z\0\0\0\x05I");
                if code == 5 {
                    envelope.pop();
                }
                envelope
            };
            let mut buffers = [[0; 2944]; 2];
            let mut pass = owner
                .open_loss_pass(area, access, false, &mut buffers, &mut d, &mut p)
                .unwrap();
            while !owner
                .prepare_loss_pass(&mut pass, Some(access), &mut d, &mut p)
                .unwrap()
            {}
            // Reverse completion of two VERIFY requests, then reboot with
            // both INSERT claims outstanding on different grants.
            for (kind, op) in [(17, 3), (16, 3), (16, 1)] {
                let mut pending = Vec::new();
                for worker in 0..if kind == 17 { 1 } else { 2 } {
                    let g = owner.next_delivery_generation().unwrap();
                    let a = Attempt {
                        worker,
                        attempt: atomfast_core::loss::attempt_id(area, g).unwrap(),
                        ..new_attempt(7 + worker, g)
                    };
                    if worker == 1 {
                        let duplicate = Attempt { worker: 0, ..a };
                        assert!(owner
                            .loss_request(
                                &mut pass,
                                duplicate,
                                || Some((duplicate, access)),
                                work!()
                            )
                            .is_err());
                        assert_eq!(owner.next_delivery_generation(), Some(g));
                    }
                    let packet = owner
                        .loss_request(&mut pass, a, || Some((a, access)), work!())
                        .expect("independent range");
                    assert_eq!(
                        (packet.bytes[HEADER + 44], packet.bytes[HEADER + 45]),
                        (kind, op)
                    );
                    if kind == 16 {
                        let first = 1 + 44 * u64::from(worker);
                        let ids: Vec<_> = packet.bytes[HEADER..]
                            .chunks_exact(WIDTH)
                            .map(|b| Fragment::decode(b).unwrap().key().id)
                            .collect();
                        assert_eq!(ids, (first..first + 44).collect::<Vec<_>>());
                    }
                    pending.push((a, packet.bytes));
                }
                if op == 1 {
                    break;
                }
                for (a, wire) in pending.into_iter().rev() {
                    let envelope = envelope_for(a, &wire, if kind == 17 { 1 } else { 8 });
                    assert_eq!(
                        owner
                            .loss_reply(
                                &mut pass,
                                a,
                                Some(&envelope),
                                || Some((a, access)),
                                work!()
                            )
                            .unwrap(),
                        Reception::Processed
                    );
                    if a.worker == 1 {
                        assert_eq!(pass.pending().unwrap().worker, 0);
                    }
                }
            }
            let before = owner.local_loss_debt(&mut d, &mut p).unwrap().pinned;
            assert_ne!(before, 0);
            let active = owner.active().unwrap();
            let radio = Task::restore(Mock::default(), active.selection, active.peer).unwrap();
            struct CountReads<'a>(&'a mut flash::Chip, &'a Cell<(usize, usize)>);
            impl Flash for CountReads<'_> {
                type Error = ();
                fn check_s1(&mut self, n: u32, p: Partition) -> Result<(), ()> {
                    self.0.check_s1(n, p)
                }
                fn read(&mut self, p: Partition, o: u32, b: &mut [u8]) -> Result<(), ()> {
                    let (calls, bytes) = self.1.get();
                    self.1.set((calls + 1, bytes + b.len()));
                    self.0.read(p, o, b)
                }
                fn erase_sector(&mut self, p: Partition, o: u32) -> Result<(), ()> {
                    self.0.erase_sector(p, o)
                }
                fn program(&mut self, p: Partition, o: u32, b: &[u8]) -> Result<(), ()> {
                    self.0.program(p, o, b)
                }
            }
            let reads = Cell::new((0, 0));
            let mut boot = Owner::attach(
                Gateway::new(radio, Gap::default()),
                Media::new(CountReads(&mut chip, &reads)).unwrap(),
                Some(active),
            )
            .unwrap();
            let mut owner = boot
                .open_local_with_delivery(
                    volume,
                    &mut pages,
                    &mut d,
                    &mut m,
                    &mut p,
                    Some(BootBuffers {
                        pair: &mut pair,
                        patches: &mut patches,
                    }),
                )
                .unwrap();
            assert_eq!(
                owner.local_loss_debt(&mut d, &mut p).unwrap().pinned,
                before
            );
            drop(pass);
            let mut pass = owner
                .open_loss_pass(area, access, true, &mut buffers, &mut d, &mut p)
                .unwrap();
            while !owner
                .prepare_loss_pass(&mut pass, Some(access), &mut d, &mut p)
                .unwrap()
            {}
            for (kind, op, code) in [
                (17, 3, 0),
                (17, 3, 5),
                (17, 3, 9),
                (17, 3, 8),
                (17, 1, 1),
                (16, 3, 11), // repeated index
                (16, 3, 12), // wrong identity on the second page
                (16, 3, 13), // conflict in the final interval
                (16, 3, 10), // first stored, second missing
                (16, 1, 0),  // lose the insertion response
                (16, 3, 1),
                (16, 3, 2),
                (15, 3, 3),
                (15, 3, 2),
            ] {
                let g = owner.next_delivery_generation().unwrap();
                let a = Attempt {
                    attempt: atomfast_core::loss::attempt_id(area, g).unwrap(),
                    ..new_attempt(7, g)
                };
                reads.set((0, 0));
                let packet = owner
                    .loss_request(&mut pass, a, || Some((a, access)), work!())
                    .unwrap();
                assert!(packet.binding == volume.binding);
                let claim = reads.replace((0, 0));
                let wire = packet.bytes;

                assert_eq!(pass.pending(), Some(a));
                assert_eq!((wire[HEADER + 44], wire[HEADER + 45]), (kind, op));
                if kind == 16 {
                    let ids: Vec<_> = wire[HEADER..]
                        .chunks_exact(WIDTH)
                        .map(|b| Fragment::decode(b).unwrap().key().id)
                        .collect();
                    let expected: Vec<u64> = match code {
                        10..=13 => (1..=44).collect(),
                        0 => vec![2],
                        1 => (2..=45).collect(),
                        _ => (46..=88).collect(),
                    };
                    assert_eq!(ids, expected);
                }
                let envelope = envelope_for(a, &wire, code);
                let old = Attempt { worker: 1, ..a };
                assert_eq!(
                    owner
                        .loss_reply(
                            &mut pass,
                            old,
                            Some(&envelope),
                            || Some((old, access)),
                            work!()
                        )
                        .unwrap(),
                    Reception::Stale
                );
                assert_eq!(pass.pending(), Some(a));
                let r = owner
                    .loss_reply(
                        &mut pass,
                        a,
                        (code != 0).then_some(envelope.as_slice()),
                        || (code != 9).then_some((a, access)),
                        work!(),
                    )
                    .unwrap();
                assert_eq!(
                    r,
                    if matches!(code, 0 | 5 | 9 | 11..=13) {
                        Reception::Lost
                    } else {
                        Reception::Processed
                    }
                );
                if kind == 16 {
                    let close = reads.get();
                    eprintln!("detail code={code} claim={claim:?} close={close:?}");
                    if code == 10 {
                        // Fixed 44-detail pass, including claims on both pages.
                        // Require at least 50% fewer calls and bytes on both legs.
                        assert!(claim.0 <= 655 && claim.1 <= 2498560);
                        assert!(close.0 <= 821 && close.1 <= 3117056);
                    }
                }
                assert_eq!(pass.pending(), None);
                assert_eq!(pass.settled(), kind == 15 && code == 2);
                let debt = owner.local_loss_debt(&mut d, &mut p).unwrap();
                assert_eq!(debt.pending, u64::from(kind != 15 || code != 2));
                assert_eq!(debt.pinned == 0, kind == 15 && code == 2);
                if code == 9 {
                    drop(pass);
                    pass = owner
                        .open_loss_pass(area, access, true, &mut buffers, &mut d, &mut p)
                        .unwrap();
                    while !owner
                        .prepare_loss_pass(&mut pass, Some(access), &mut d, &mut p)
                        .unwrap()
                    {}
                    assert_eq!(
                        owner.local_loss_debt(&mut d, &mut p).unwrap().pinned,
                        debt.pinned
                    );
                }
            }
        }
        return;
    }
    use atomfast_core::fragment::WIDTH;
    use atomfast_gateway::manifest::{Status as ManifestStatus, Transfer};
    let mut event_buf = [0; 1024];
    let object = if case == EventRecovery {
        let event = profile.event_source(&mut event_buf).unwrap();
        assert_eq!(event.key().id, 8);
        assert_eq!(event.key().dictionary, 2);
        let data: Vec<_> = (0..event.count())
            .flat_map(|i| {
                event
                    .part(i as u32, Operation::Insert)
                    .unwrap()
                    .payload()
                    .to_vec()
            })
            .collect();
        let v: serde_json::Value = serde_json::from_slice(&data).unwrap();
        assert_eq!(v["kind"], "event");
        assert_eq!(v["accounting_index"], "2");
        assert!(v.get("detector").unwrap().is_null());
        event
    } else {
        object
    };
    let mut t = Transfer::new(volume.binding, object);
    let mut wire = [0; 2048];
    let a = new_attempt(7, owner.next_delivery_generation().unwrap());
    let mut checks = 0;
    assert!(owner
        .reserve_manifest(
            &mut t,
            1,
            a,
            || {
                checks += 1;
                (checks < 3).then_some(a)
            },
            &mut wire,
            work!()
        )
        .is_err());
    assert_eq!(checks, 3);
    assert!(wire.iter().all(|b| *b == 0));
    assert_eq!(owner.next_delivery_generation(), Some(a.batch_generation));
    assert!(owner
        .reserve_manifest(&mut t, 2, a, || Some(a), &mut wire, work!())
        .is_err());
    assert!(wire.iter().all(|b| *b == 0));
    let n = owner
        .reserve_manifest(&mut t, 1, a, || Some(a), &mut wire, work!())
        .unwrap();
    let count = object.count();
    assert_eq!(n, HEADER + count * WIDTH);
    let mut reply = vec![0; HEADER + count * ROW];
    reply[..HEADER].copy_from_slice(&a.response_header(count).unwrap());
    for (i, row) in reply[HEADER..].chunks_exact_mut(ROW).enumerate() {
        let part = object.part(i as u32, Operation::Verify).unwrap();
        let k = HEADER + i * WIDTH;
        assert_eq!(wire[k..k + WIDTH], part.encode());
        row[..58].copy_from_slice(&part.identity());
        row[58..60].copy_from_slice(&[Outcome::NotFound as u8, 8]);
        row[60..].copy_from_slice(&(i as u32).to_le_bytes());
    }
    let mut rx = [0; atomfast_gateway::batch_http::RESPONSE];
    let mut header = [0; 512];
    let h = atomfast_gateway::batch_http::post_header("test.invalid", n, &mut header).unwrap();
    let mut message = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\n\r\n",
        reply.len()
    )
    .into_bytes();
    message.extend_from_slice(&reply);
    let (_, reply) = fragmented(a, Route::Http, [h, &wire[..n], &[]], &message, &mut rx);
    let mut reply = reply.to_vec();
    let mut parallel = Transfer::new(volume.binding, object);
    let second = Attempt {
        worker: 1,
        ..new_attempt(20, owner.next_delivery_generation().unwrap())
    };
    let mut other = [0u8; 2048];
    assert!(owner
        .reserve_manifest(
            &mut parallel,
            1,
            second,
            || Some(second),
            &mut other,
            work!()
        )
        .is_err());
    let before = owner.next_delivery_generation();
    wire[HEADER + 104] ^= 1;
    assert!(owner
        .finish_manifest(&mut t, a, &wire[..n], Some(&reply), || Some(a), work!())
        .is_err());
    assert_eq!(owner.next_delivery_generation(), before);
    wire[HEADER + 104] ^= 1;
    owner
        .finish_manifest(&mut t, a, &wire[..n], Some(&reply), || Some(a), work!())
        .unwrap();
    assert_eq!(t.status(), ManifestStatus::Send);
    assert!(owner
        .finish_manifest(&mut t, a, &wire[..n], Some(&reply), || Some(a), work!())
        .is_err());
    assert_eq!(t.status(), ManifestStatus::Send);

    let send = new_attempt(8, owner.next_delivery_generation().unwrap());
    assert!(send.batch_generation > a.batch_generation);
    assert_eq!(
        owner
            .reserve_manifest(&mut t, 1, send, || Some(send), &mut wire, work!())
            .unwrap(),
        n
    );
    for (i, bytes) in wire[HEADER..n].chunks_exact(WIDTH).enumerate() {
        assert_eq!(
            bytes,
            object.part(i as u32, Operation::Insert).unwrap().encode()
        );
    }

    // Reset after reserving the insert, before any response.
    let active = owner.active().unwrap();
    let radio = Task::restore(Mock::default(), active.selection, active.peer).unwrap();
    let mut boot = Owner::attach(
        Gateway::new(radio, Gap::default()),
        Media::new(&mut chip).unwrap(),
        Some(active),
    )
    .unwrap();
    let mut owner = boot
        .open_local_with_delivery(
            volume,
            &mut pages,
            &mut d,
            &mut m,
            &mut p,
            Some(BootBuffers {
                pair: &mut pair,
                patches: &mut patches,
            }),
        )
        .unwrap();
    assert_eq!(owner.local_records(), 1);
    let restored = owner.raw_profile(&mut p).unwrap();
    let mut buf = [0; 1024];
    let rebuilt = if case == EventRecovery {
        restored.event_source(&mut buf)
    } else {
        restored.object(restored.first, 7, &mut buf)
    }
    .unwrap();
    assert_eq!(rebuilt.digest(), object.digest());
    let mut fresh = Transfer::new(volume.binding, rebuilt);
    assert_eq!(fresh.status(), ManifestStatus::Verify);
    let check = new_attempt(9, owner.next_delivery_generation().unwrap());
    assert!(check.batch_generation > send.batch_generation);
    assert_eq!(
        owner
            .reserve_manifest(&mut fresh, 1, check, || Some(check), &mut wire, work!())
            .unwrap(),
        n
    );
    for (i, bytes) in wire[HEADER..n].chunks_exact(WIDTH).enumerate() {
        assert_eq!(
            bytes,
            object.part(i as u32, Operation::Verify).unwrap().encode()
        );
    }
    reply[..HEADER].copy_from_slice(&check.response_header(count).unwrap());
    for r in reply[HEADER..].chunks_exact_mut(ROW) {
        r[58..60].copy_from_slice(&[2, 0]);
    }
    let mut calls = 0;
    owner
        .finish_manifest(
            &mut fresh,
            check,
            &wire[..n],
            Some(&reply),
            || {
                calls += 1;
                (calls < 4).then_some(check)
            },
            work!(),
        )
        .unwrap();
    assert_eq!(calls, 4);
    assert_eq!(fresh.status(), ManifestStatus::Verify);
    assert!(!fresh.allows(volume.binding, rebuilt));
    let config = restored.object(restored.first, 8, &mut manifest).unwrap();
    let mut settings = Transfer::new(volume.binding, config);
    let a = new_attempt(10, owner.next_delivery_generation().unwrap());
    let len = owner
        .reserve_manifest(&mut settings, 1, a, || Some(a), &mut wire, work!())
        .unwrap();
    owner
        .finish_manifest(&mut settings, a, &wire[..len], None, || None, work!())
        .unwrap();
    assert_eq!(settings.status(), ManifestStatus::Verify);
    use atomfast_core::time::{Anchor, Mark, Segment};
    use atomfast_gateway::{
        afm_store::clock_store::Evidence,
        clock::{Binding as ClockBinding, Boundary, Origin, Quality},
    };
    let boundary = Boundary::boot(flash::ID, 1);
    let evidence = Evidence {
        source_index: 1,
        binding: ClockBinding {
            dictionary_revision: 0x200000001,
            boundary,
            origin: Origin::Ntp,
            quality: Quality::Ntp,
            confirmed: true,
            anchor: Anchor {
                id: 0x300000001,
                revision: 0x400000001,
                at: Mark {
                    mono_us: 50,
                    ..boundary.first
                },
                utc_us: -100,
                valid_from_us: 0,
                valid_to_us: 100,
                segment: Some(Segment {
                    start_us: 0,
                    end_us: 100,
                    jump_epoch: 0,
                }),
                anchor_error_us: Some(2),
                drift_ppm: Some(1),
            },
        },
    };

    let active = owner.active().unwrap();
    {
        let mut media = Media::new(&mut chip).unwrap();
        let mut store = atomfast_gateway::afm_store::Store::mount(
            &mut media,
            flash::FMT,
            flash::ID,
            &mut p,
            |_| true,
        )
        .unwrap();
        if store.staged() {
            store.restore(&mut p).unwrap();
        }
        assert_eq!(
            store
                .save_clock(
                    store.generation(),
                    evidence,
                    (boundary, 100),
                    &mut d,
                    &mut p
                )
                .unwrap(),
            65
        );
    }
    let mut clock_buf = [0; 1024];
    let clock = restored
        .clock_object(restored.first, evidence, &mut clock_buf)
        .unwrap();
    let expected = format!(
        r#"{{"anchor_error_us":"2","boot":"1","boundary_reason":"boot","drift_ppm":"1","id":"12884901889","instance":"{}","jump_epoch":"0","model":"offset_us_v1","mono_us":"50","origin":"ntp","previous_epoch":null,"quality":"ntp","revision":"17179869185","segment_end_us":"100","segment_start_us":"0","type":"clock","utc_us":"-100","valid_from_us":"0","valid_to_us":"100"}}"#,
        flash::ID
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    let mut bytes = Vec::new();
    for i in 0..clock.count() {
        bytes.extend_from_slice(clock.part(i as u32, Operation::Verify).unwrap().payload());
    }
    assert_eq!(bytes, expected.as_bytes());
    assert_eq!(clock.key().kind, 10);
    assert_eq!(clock.key().dictionary, 0x200000001);
    assert!(restored
        .clock_object(restored.first, evidence, &mut [0; 100])
        .is_none());
    for cycle in 0..2 {
        let radio = Task::restore(Mock::default(), active.selection, active.peer).unwrap();
        let mut boot = Owner::attach(
            Gateway::new(radio, Gap::default()),
            Media::new(&mut chip).unwrap(),
            Some(active),
        )
        .unwrap();
        let mut owner = boot
            .open_local_with_delivery(
                volume,
                &mut pages,
                &mut d,
                &mut m,
                &mut p,
                Some(BootBuffers {
                    pair: &mut pair,
                    patches: &mut patches,
                }),
            )
            .unwrap();
        let a = new_attempt(11 + cycle, owner.next_delivery_generation().unwrap());
        let mut forged = evidence;
        forged.binding.anchor.utc_us += 1;
        let mut scratch = [0; 1024];
        let mut bad = Transfer::new(
            volume.binding,
            restored
                .clock_object(restored.first, forged, &mut scratch)
                .unwrap(),
        );
        assert!(owner
            .reserve_manifest(&mut bad, 65, a, || Some(a), &mut wire, work!())
            .is_err());
        let mut tr = Transfer::new(volume.binding, clock);
        let len = owner
            .reserve_manifest(&mut tr, 65, a, || Some(a), &mut wire, work!())
            .unwrap();
        assert_eq!(len, HEADER + clock.count() * WIDTH);
        if cycle == 1 {
            owner
                .finish_manifest(&mut tr, a, &wire[..len], None, || None, work!())
                .unwrap();
        }
    }
    let mut anchor = evidence;
    anchor.binding.dictionary_revision += 1;
    anchor.binding.anchor.id += 1;
    let corrected = {
        let mut media = Media::new(&mut chip).unwrap();
        let mut originals = Vec::new();
        let mut journal = atomfast_gateway::cold::Journal::open(
            &mut media,
            flash::FMT,
            flash::ID,
            volume.binding,
            &mut pages,
            &mut d,
            &mut m,
            &mut p,
            |_| true,
            |s| {
                originals.push(*s);
                true
            },
        )
        .unwrap();
        let first = &originals[0];
        assert_eq!(&first[32..160], &original);
        let end = atomfast_core::raw::decode(first).unwrap().mono_us.max(100) + 1;
        anchor.binding.anchor.segment.as_mut().unwrap().end_us = end;
        anchor.binding.anchor.valid_to_us = end;
        let index = journal
            .save_clock(anchor, (boundary, end), &mut d, &mut p)
            .unwrap();
        let place = journal
            .reserve_raw([97965, 0, 0], &mut d, &mut m, &mut p)
            .unwrap();
        journal
            .refine_raw(
                &place,
                0,
                first,
                index,
                &mut d,
                &mut p,
                |_, _, _, _| true,
                |_| true,
            )
            .unwrap()
    };
    // First interruption before storage, second after the server accepted the row.
    for cycle in 0..4 {
        let radio = Task::restore(Mock::default(), active.selection, active.peer).unwrap();
        let mut boot = Owner::attach(
            Gateway::new(radio, Gap::default()),
            Media::new(&mut chip).unwrap(),
            Some(active),
        )
        .unwrap();
        let mut owner = boot
            .open_local_with_delivery(
                volume,
                &mut pages,
                &mut d,
                &mut m,
                &mut p,
                Some(BootBuffers {
                    pair: &mut pair,
                    patches: &mut patches,
                }),
            )
            .unwrap();

        let deps = owner.dependencies(1, &mut storage, &mut p).unwrap();
        let mut q = atomfast_gateway::cold::dispatch::Flush::new(deps, 10, 4096).unwrap();
        let mut kinds = Vec::new();
        for step in 0..8 {
            let a = new_attempt(
                70 + step + cycle * 10,
                owner.next_delivery_generation().unwrap(),
            );
            let Some(packet) = owner.flush_request(&mut q, a, || Some(a), work!()).unwrap() else {
                if !q.more() {
                    break;
                }
                continue;
            };
            let kind = packet.bytes[HEADER + 44];
            kinds.push(kind);
            let count = usize::from(packet.bytes[123]);
            let mut body = a.response_header(count).unwrap().to_vec();
            if kind == 1 {
                let r = Raw::decode(&packet.bytes[HEADER..]).unwrap();
                assert_eq!(count, 1);
                assert_eq!(*r.slot, corrected[32..160]);
                assert_eq!(r.dictionary_revision, anchor.binding.dictionary_revision);
                assert_eq!(r.position.version, 2);
                if cycle % 2 == 0 {
                    assert_eq!(r.position.operation, Operation::CorrectTime);
                    break;
                }
                assert_eq!(r.position.operation, Operation::Verify);
                body.extend_from_slice(&r.position.identity());
                body.extend_from_slice(if cycle == 1 {
                    &[8, 8, 0, 0, 0, 0]
                } else {
                    &[2, 0, 0, 0, 0, 0]
                });
            } else {
                let mut buf = [0; 1024];
                let obj = if kind == 10 {
                    restored.clock_object(restored.first, anchor, &mut buf)
                } else {
                    restored.object(restored.first, kind, &mut buf)
                }
                .unwrap();
                assert_eq!(count, obj.count());
                for j in 0..count {
                    let part = obj.part(j as u32, Operation::Verify).unwrap();
                    assert_eq!(
                        packet.bytes[HEADER + j * WIDTH..HEADER + (j + 1) * WIDTH],
                        part.encode()
                    );
                    body.extend_from_slice(&part.identity());
                    body.extend_from_slice(&[1, 0]);
                    body.extend_from_slice(&(j as u32).to_le_bytes());
                }
            }
            let mut envelope = b"2\0\0\0\x04D".to_vec();
            envelope.extend_from_slice(&((body.len() + 10) as u32).to_be_bytes());
            envelope.extend_from_slice(&[0, 1]);
            envelope.extend_from_slice(&(body.len() as u32).to_be_bytes());
            envelope.extend_from_slice(&body);
            envelope.extend_from_slice(b"C\0\0\0\x09CALL\0Z\0\0\0\x05I");

            assert_eq!(
                owner
                    .flush_reply(&mut q, a, Some(&envelope), || Some(a), work!())
                    .unwrap(),
                Reception::Processed
            );
        }
        assert_eq!(kinds, [7, 8, 10, 1]);
        if cycle % 2 == 1 {
            assert!(!q.more());
        }
    }
}

fn fragmented<'a>(
    a: atomfast_core::exchange::Attempt,
    route: atomfast_gateway::cold::dispatch::Route,
    frames: [&[u8]; 3],
    answer: &[u8],
    rx: &'a mut [u8; atomfast_gateway::batch_http::RESPONSE],
) -> (&'a [u8], &'a [u8]) {
    use atomfast_core::exchange::Attempt;
    use atomfast_gateway::flight::{Flight, State, Stream};
    struct Link<'b> {
        a: Option<Attempt>,
        ticks: &'b std::cell::Cell<u64>,
        sent: Vec<u8>,
        answer: &'b [u8],
        revoke: bool,
    }
    impl Stream for Link<'_> {
        fn active(&self) -> Option<Attempt> {
            self.a
        }
        fn now_us(&self) -> u64 {
            self.ticks.get()
        }
        fn send(&mut self, b: &[u8]) -> Option<usize> {
            self.ticks.set(self.ticks.get() + 1);
            if self.ticks.get() % 2 == 1 {
                return None;
            }
            let n = b.len().min(13);
            self.sent.extend_from_slice(&b[..n]);
            Some(n)
        }
        fn read(&mut self, b: &mut [u8]) -> Option<usize> {
            self.ticks.set(self.ticks.get() + 1);
            if self.ticks.get() % 2 == 1 {
                return None;
            }
            let n = b.len().min(7).min(self.answer.len());
            b[..n].copy_from_slice(&self.answer[..n]);
            self.answer = &self.answer[n..];
            if self.answer.is_empty() && self.revoke {
                self.a = None
            }
            Some(n)
        }
    }
    let expected = frames.concat();
    let mut buffer = [0; atomfast_gateway::batch_http::RESPONSE];
    for (deadline, revoke) in [(3, false), (10000, true), (10000, false)] {
        let clock = std::cell::Cell::new(0);
        let link = Link {
            a: Some(a),
            ticks: &clock,
            sent: vec![],
            answer,
            revoke,
        };
        let mut flight = Flight::new(link, a, route, frames, &mut buffer, deadline).unwrap();
        let state = loop {
            let prev = clock.get();
            let state = flight.poll();
            assert_eq!(clock.get(), prev + 1);
            if state != State::Pending {
                break state;
            }
        };
        let ticks = clock.get();
        assert_eq!(flight.poll(), state);
        assert_eq!(clock.get(), ticks);
        if deadline == 3 || revoke {
            assert_eq!(state, State::Lost);
            assert!(flight.response().is_none());
            continue;
        }
        assert_eq!(state, State::Complete);
        let (link, wire, body) = flight.response().unwrap();
        assert_eq!(link.sent, expected);
        assert_eq!(wire, answer);
        let offset = body.as_ptr() as usize - wire.as_ptr() as usize;
        rx[..wire.len()].copy_from_slice(wire);
        return (&rx[..wire.len()], &rx[offset..offset + body.len()]);
    }
    unreachable!()
}

#[test]
fn database_config_persists_without_starting_delivery() {
    use atomfast_gateway::{
        http::{Access, Method},
        runtime::Owner,
        wifi_record,
    };
    let (gateway, _) = setup();
    let mut c = flash::Chip {
        cut: 0,
        limit: 0,
        ..Default::default()
    };
    use atomfast_gateway::{
        afm_store::{status, Store, DESCRIPTOR},
        placement::{PageSummary, PAGES},
        registration,
    };
    let binding = status::Binding {
        target: [2; 24],
        database_generation: 1,
        revision: 1,
        medium: [3; 16],
    };
    let mut pages = vec![PageSummary::default(); PAGES];
    let mut statuses = [0; PAGE];
    let mut d = [0; DESCRIPTOR];
    assert!(status::initialize(&mut d, binding));
    assert!(registration::initialize(&mut d, flash::ID));
    assert!(atomfast_gateway::catalog::initialize(&mut d));
    let mut media = Media::new(&mut c).unwrap();
    Store::provision(&mut media, flash::FMT, flash::ID, &d, &mut [0; PAGE]).unwrap();
    let mut startup = Owner::attach(gateway, media, None).unwrap();
    let mut owner = startup
        .open(
            flash::FMT,
            flash::ID,
            binding,
            &mut pages,
            &mut d,
            &mut statuses,
            &mut [0; PAGE],
            |_| true,
            |_| false,
        )
        .unwrap();
    assert_eq!(owner.boot(), 1);
    let mut p = [0; PAGE];

    let mut work = [0; 1024];
    let mut out = [0; 768];
    let access = Access {
        authorized: true,
        command: USER,
    };
    macro_rules! call {
        ($method:ident,$body:expr,$code:expr) => {{
            let response =
                owner.pg_config(Method::$method, $body, access, &mut work, &mut p, &mut out);
            assert_eq!(response.status, $code);
            assert!(work.iter().all(|&v| v == 0));
            let v: serde_json::Value = serde_json::from_slice(response.json).unwrap();
            assert!(!response.json.windows(8).any(|w| w == b"demo-key"));
            v
        }};
    }
    let v = call!(Get, b"", 200);
    assert_eq!(v["interval_s"], 60);
    assert_eq!(v["send_event_source"], false);
    assert_eq!(v["send_losses"], false);
    assert_eq!(v["pg_pass_set"], false);
    assert!(owner.active().is_none());
    for bad in [
        br#"{"interval_s":9}"#.as_slice(),
        br#"{"interval_s":null}"#,
        br#"{"port":0}"#,
        br#"{"send_losses":1}"#,
        br#"{"send_losses":null}"#,
        br#"{"send_losses":true}"#,
        br#"{"send_raw":false,"send_event_source":true,"send_losses":true}"#,
        br#"{"send_event_source":1}"#,
        br#"{"send_event_source":null}"#,
        br#"{"user":"a\u0000b"}"#,
        br#"{"mode":0,"mode":1}"#,
        br#"{"pass":"demo-key","clear_pass":true}"#,
    ] {
        call!(Post, bad, 400);
    }
    assert!(owner.active().is_none());
    let body = br#"{"host":"gateway.test","send_event_source":true,"send_losses":true,"interval_s":10,"pass":"demo-key","user":"a\"b"}"#;
    let mut denied = access;
    denied.command.csrf_verified = false;
    assert_eq!(
        owner
            .pg_config(Method::Post, body, denied, &mut work, &mut p, &mut out)
            .status,
        403
    );
    assert!(owner.active().is_none());
    assert_eq!(call!(Post, body, 200)["persisted"], true);
    let v = call!(Get, b"", 200);
    assert_eq!(v["pg_pass_set"], true);
    assert_eq!(v["user"], "a\"b");
    assert_eq!(v["interval_s"], 10);
    call!(Post, body, 200);
    assert_eq!(owner.active().unwrap().generation, 1);
    assert_eq!(
        owner
            .station_post(
                "/api/connect",
                br#"{"ssid":"example"}"#,
                access,
                &mut work,
                &mut p
            )
            .status,
        200
    );
    assert_eq!(call!(Get, b"", 200)["pg_pass_set"], true);
    assert_eq!(call!(Get, b"", 200)["send_event_source"], true);
    assert_eq!(call!(Get, b"", 200)["send_losses"], true);
    call!(Post, br#"{"send_event_source":false}"#, 200);
    assert_eq!(call!(Get, b"", 200)["send_losses"], false);
    call!(Post, br#"{"send_event_source":true}"#, 200);
    assert_eq!(call!(Get, b"", 200)["send_losses"], false);
    call!(Post, br#"{"send_losses":true}"#, 200);
    assert_eq!(call!(Get, b"", 200)["send_losses"], true);
    call!(Post, br#"{"port":5433}"#, 200);
    assert_eq!(call!(Get, b"", 200)["send_losses"], false);
    assert_eq!(call!(Get, b"", 200)["send_event_source"], false);
    assert_eq!(call!(Get, b"", 200)["pg_pass_set"], false);
    let mut media = Media::new(&mut c).unwrap();
    let active = settings::load(&mut media, &mut p, Some(&mut work))
        .unwrap()
        .unwrap();
    // Three additional persisted changes revoke and explicitly reauthorize loss export.
    assert_eq!(active.generation, 6);
    assert!(
        matches!(wifi_record::decode(&work[..active.len]),Some(wifi_record::Saved::Pending(w)) if w.ssid()==b"example")
    );
    assert!(!work[..active.len].windows(8).any(|w| w == b"demo-key"));
    let (gateway, _) = setup();
    let mut startup = Owner::attach(gateway, media, Some(active)).unwrap();
    let mut owner = startup
        .open(
            flash::FMT,
            flash::ID,
            binding,
            &mut pages,
            &mut d,
            &mut statuses,
            &mut [0; PAGE],
            |_| true,
            |_| false,
        )
        .unwrap();
    assert_eq!(owner.boot(), 2);
    let reply = owner.pg_config(Method::Get, b"", access, &mut work, &mut p, &mut out);
    assert_eq!(reply.status, 200);
    let v: serde_json::Value = serde_json::from_slice(reply.json).unwrap();
    assert_eq!(v["port"], 5433);
    assert_eq!(v["interval_s"], 10);
    assert_eq!(v["pg_pass_set"], false);
    assert_eq!(v["mode"], 0);
    assert!(work.iter().all(|&x| x == 0));
}

#[test]
fn database_commands_are_bound_to_worker_boot_and_settings() {
    database_commands(true);
}
#[test]
fn database_commands_cannot_resume_without_a_binding() {
    database_commands(false);
}
fn database_commands(bound: bool) {
    use atomfast_gateway::{
        http::{Access, Method},
        runtime::Owner,
    };
    let (gateway, _) = setup();
    let mut c = flash::Chip {
        cut: 0,
        limit: 0,
        ..Default::default()
    };
    use atomfast_gateway::{
        afm_store::{status, Store, DESCRIPTOR},
        placement::{PageSummary, PAGES},
        registration,
    };
    let binding = status::Binding {
        target: [if bound { 2 } else { 0 }; 24],
        database_generation: u64::from(bound),
        revision: u64::from(bound),
        medium: [3; 16],
    };
    let mut pages = vec![PageSummary::default(); PAGES];
    let mut statuses = [0; PAGE];
    let mut d = [0; DESCRIPTOR];
    assert!(status::initialize(&mut d, binding));
    assert!(registration::initialize(&mut d, flash::ID));
    assert!(atomfast_gateway::catalog::initialize(&mut d));
    let mut media = Media::new(&mut c).unwrap();
    Store::provision(&mut media, flash::FMT, flash::ID, &d, &mut [0; PAGE]).unwrap();
    let mut startup = Owner::attach(gateway, media, None).unwrap();
    let mut owner = startup
        .open(
            flash::FMT,
            flash::ID,
            binding,
            &mut pages,
            &mut d,
            &mut statuses,
            &mut [0; PAGE],
            |_| true,
            |_| false,
        )
        .unwrap();
    assert_eq!(owner.boot(), 1);
    let mut p = [0; PAGE];

    let mut work = [0; 1024];
    let mut out = [0; 768];
    let access = Access {
        authorized: true,
        command: USER,
    };
    macro_rules! call {
        ($method:ident,$body:expr,$code:expr) => {{
            let response =
                owner.pg_config(Method::$method, $body, access, &mut work, &mut p, &mut out);
            assert_eq!(response.status, $code);
            assert!(work.iter().all(|&v| v == 0));
            let v: serde_json::Value = serde_json::from_slice(response.json).unwrap();
            assert!(!response.json.windows(8).any(|w| w == b"demo-key"));
            v
        }};
    }

    use atomfast_gateway::pg_control::{Action, ResultCode};
    macro_rules! cmd {
        ($method:ident,$path:literal,$body:expr,$status:expr) => {{
            let r = owner.pg_command(
                Method::$method,
                concat!("/api/pg/", $path),
                $body,
                access,
                &mut work,
                &mut p,
                &mut out,
            );
            assert_eq!(r.status, $status);
            assert!(!r.json.windows(8).any(|w| w == b"demo-key"));
            serde_json::from_slice::<serde_json::Value>(r.json).unwrap()
        }};
    }
    let setup_request = |g: &str, db: &str, pass: &str| {
        serde_json::to_vec(&serde_json::json!({
        "setup":{"generation":g,"host":"site.test","port":5432,"db":db,"user":"demo"},"pass":pass
    })).unwrap()
    };
    let initial = call!(Get, b"", 200);
    assert_eq!(initial["generation"], "0");
    if bound {
        assert_eq!(
            call!(Post, &setup_request("0", "samples", "demo-key"), 409)["err"],
            "bound"
        );
    } else {
        assert_eq!(
            call!(Post, &setup_request("00", "samples", "demo-key"), 409)["err"],
            "stale"
        );
        assert_eq!(
            call!(Post, &setup_request("0", "samples", ""), 409)["err"],
            "incomplete"
        );
        call!(Post, &setup_request("0", "samples", "demo-key"), 200);
        let current = call!(Get, b"", 200);
        assert_eq!(current["mode"], 2);
        assert_eq!(current["generation"], "1");
        assert_eq!(current["pg_pass_set"], true);
        assert!(current.get("pass").is_none());
        assert!(owner.pg_take().is_none());
        assert!(owner.grant_scope(0).is_none());
        assert_eq!(
            call!(Post, &setup_request("0", "samples", "other"), 409)["err"],
            "stale"
        );
        assert_eq!(
            call!(Post, &setup_request("1", "elsewhere", ""), 409)["err"],
            "incomplete"
        );
        call!(Post, &setup_request("1", "samples", ""), 200);
        assert_eq!(call!(Get, b"", 200), current);
    }
    if !bound {
        assert!(owner.grant_scope(0).is_none());
        call!(
            Post,
            br#"{"mode":0,"host":"offline.test","user":"a","pass":"demo-key","send_raw":true}"#,
            200
        );
        let before = call!(Get, b"", 200);
        let resume = serde_json::json!({"resume":{"generation":before["generation"],"host":before["host"],"port":before["port"],"db":before["db"],"user":before["user"]}});
        assert_eq!(
            call!(Post, &serde_json::to_vec(&resume).unwrap(), 409)["err"],
            "unbound"
        );
        assert_eq!(call!(Get, b"", 200), before);
        assert!(owner.pg_take().is_none());
        return;
    }
    let v = cmd!(Get, "status", b"", 200);
    assert_eq!(v["inserted"], 0);
    assert_eq!(v["test"]["state"], 0);
    assert!(v["vis"].is_object() && v["v2"].is_object());
    assert_eq!(cmd!(Post, "flush", b"{}", 409)["err"], "disabled");
    assert_eq!(cmd!(Post, "test", b"{}", 409)["err"], "incomplete");
    cmd!(Post, "test", b"{ }", 400);
    call!(
        Post,
        br#"{"mode":2,"host":"gateway.test","user":"tester","pass":"demo-key"}"#,
        200
    );
    cmd!(Post, "flush", b"{}", 503);
    cmd!(Post, "test", b"", 503);
    assert!(owner.pg_take().is_none());
    let g = owner.active().unwrap().generation;
    assert!(!owner.pg_worker(0, g, true));
    assert!(owner.pg_probe_ready(1, g));
    cmd!(Post, "flush", b"{}", 503);
    cmd!(Post, "test", b"{}", 202);
    let probe = owner.pg_take().unwrap();
    assert_eq!(probe.action(), Action::Test);
    assert!(owner.pg_finish(probe, ResultCode::Ok, 2, 0));
    assert!(owner.pg_worker(1, g, true));
    assert_eq!(cmd!(Post, "test", b"{}", 202)["started"], true);
    assert_eq!(cmd!(Get, "status", b"", 200)["test"]["state"], 1);
    assert_eq!(cmd!(Post, "test", b"", 409)["err"], "busy");
    cmd!(Post, "flush", b"{}", 202);
    cmd!(Post, "flush", b"{}", 202);
    let a = owner.pg_take().unwrap();
    assert_eq!(a.action(), Action::Test);
    assert!(owner.pg_take().is_none());
    assert!(!owner.pg_finish(a, ResultCode::Ok, 7, 1));
    assert!(owner.pg_finish(a, ResultCode::Ok, 7, 0));
    let f = owner.pg_take().unwrap();
    assert_eq!(f.action(), Action::Flush);
    assert!(!owner.pg_finish(a, ResultCode::Ok, 7, 0));
    assert!(owner.pg_finish(f, ResultCode::Ok, 11, 3));
    assert!(owner.pg_take().is_none());
    let v = cmd!(Get, "status", b"", 200);
    assert_eq!(v["test"]["ms"], 7);
    assert_eq!(v["inserted"], 3);
    cmd!(Post, "flush", b"", 202);
    let old = owner.pg_take().unwrap();
    call!(Post, br#"{"host":"new.test"}"#, 200);
    assert!(!owner.pg_current(old));
    assert!(!owner.pg_worker(1, g, true));
    assert!(!owner.pg_finish(old, ResultCode::Ok, 1, 9));
    assert_eq!(cmd!(Get, "status", b"", 200)["inserted"], 0);
    assert!(owner.pg_worker(1, g + 1, true));
    cmd!(Post, "flush", b"", 202);
    let t = owner.pg_take().unwrap();
    assert!(owner.pg_finish(t, ResultCode::Network, 8, 0));
    cmd!(Post, "flush", b"", 503);
    assert_eq!(cmd!(Get, "status", b"", 200)["failed"], 1);
    // Disconnect while the previous settings still have a running flush.
    call!(
        Post,
        br#"{"send_raw":true,"pass":"demo-key","interval_s":3600}"#,
        200
    );
    call!(Post, br#"{"mode":0,"clear_pass":true}"#, 200);
    let saved = call!(Get, b"", 200);
    let missing = serde_json::json!({"resume":{"generation":saved["generation"],"host":saved["host"],"port":saved["port"],"db":saved["db"],"user":saved["user"]}});
    assert_eq!(
        call!(Post, &serde_json::to_vec(&missing).unwrap(), 409)["err"],
        "incomplete"
    );
    assert_eq!(call!(Get, b"", 200), saved);
    call!(Post, br#"{"mode":2,"pass":"demo-key"}"#, 200);
    let generation = owner.active().unwrap().generation;
    assert!(owner.pg_worker(1, generation, true));
    cmd!(Post, "flush", b"{}", 202);
    let old = owner.pg_take().unwrap();
    cmd!(Post, "flush", b"{}", 202);
    let mut expected = call!(Get, b"", 200);
    assert_eq!(expected["send_raw"], true);
    assert_eq!(expected["send_event_source"], false);
    assert_eq!(expected["pg_pass_set"], true);
    expected["mode"] = 0.into();
    call!(Post, br#"{"mode":0}"#, 200);
    expected["generation"] = (generation + 1).to_string().into();
    assert_eq!(call!(Get, b"", 200), expected);
    assert!(!owner.pg_current(old));
    assert!(!owner.pg_finish(old, ResultCode::Ok, 1, 1));
    assert!(!owner.pg_worker(1, generation, true));
    assert!(owner.pg_take().is_none());
    cmd!(Post, "flush", b"{}", 409);
    assert_eq!(cmd!(Post, "test", b"{}", 409)["err"], "disabled");
    assert_eq!(cmd!(Get, "status", b"", 200)["inserted"], 0);
    let mut resume = serde_json::json!({"resume":{
        "generation":expected["generation"],"host":expected["host"],
        "port":expected["port"],"db":expected["db"],"user":expected["user"]
    }});
    for (field, wrong) in [
        ("host", serde_json::json!("other.test")),
        ("port", 5433.into()),
        ("db", "other".into()),
        ("user", "other".into()),
        ("generation", "9007199254740993".into()),
    ] {
        let mut changed = resume.clone();
        changed["resume"][field] = wrong;
        assert_eq!(
            call!(Post, &serde_json::to_vec(&changed).unwrap(), 409)["err"],
            "stale"
        );
    }
    let mut mixed = resume.clone();
    mixed["mode"] = 2.into();
    call!(Post, &serde_json::to_vec(&mixed).unwrap(), 400);
    assert_eq!(call!(Get, b"", 200), expected);
    // Even with the same visible address, changed settings cancel consent.
    call!(Post, br#"{"interval_s":3599}"#, 200);
    assert_eq!(
        call!(Post, &serde_json::to_vec(&resume).unwrap(), 409)["err"],
        "stale"
    );
    let mut updated = call!(Get, b"", 200);
    assert_eq!(updated["mode"], 0);
    resume["resume"]["generation"] = updated["generation"].clone();
    let request = serde_json::to_vec(&resume).unwrap();
    let mut denied = access;
    denied.command.csrf_verified = false;
    assert_eq!(
        owner
            .pg_config(Method::Post, &request, denied, &mut work, &mut p, &mut out)
            .status,
        403
    );
    assert_eq!(call!(Get, b"", 200), updated);
    assert_eq!(call!(Post, &request, 200)["persisted"], true);
    updated["mode"] = 2.into();
    updated["generation"] = (generation + 3).to_string().into();
    assert_eq!(call!(Get, b"", 200), updated);
    call!(Post, &request, 409);
    assert!(owner.pg_take().is_none());
    assert_eq!(cmd!(Get, "status", b"", 200)["ready"], false);
    // A bound profile must be checked even when there are no readings.
    let generation = owner.active().unwrap().generation;
    assert!(!owner.pg_check_destination(0));
    assert!(owner.pg_probe_ready(1, generation));
    let check = owner.pg_take().unwrap();
    assert_eq!(check.action(), Action::Test);
    assert!(owner.pg_finish_at(check, ResultCode::Network, 3, 0, 100, 0));
    assert!(!owner.pg_check_destination(1_000_099));
    assert!(owner.pg_probe_ready(1, generation));
    assert!(owner.pg_take().is_none());
    assert!(!owner.pg_check_destination(1_000_100));
    let check = owner.pg_take().unwrap();
    let old_scope = owner.grant_scope(0).unwrap();
    let candidate = atomfast_core::pg::grant::Scope {
        target: [0xab; 24],
        generation: 9007199254740995,
        revision: 2,
        ..old_scope
    };
    assert!(!owner.pg_conflict(check, old_scope, 2, 1_000_101));
    assert!(!owner.pg_conflict(
        check,
        atomfast_core::pg::grant::Scope {
            worker: 1,
            ..candidate
        },
        2,
        1_000_101
    ));
    assert!(owner.pg_conflict(check, candidate, 2, 1_000_101));
    assert!(!owner.pg_conflict(check, candidate, 2, 1_000_101));
    let conflict = cmd!(Get, "conflict", b"", 200);
    assert_eq!(conflict["current"]["target"], "02".repeat(24));
    assert_eq!(conflict["proposed"]["target"], "ab".repeat(24));
    assert_eq!(conflict["proposed"]["generation"], "9007199254740995");
    let cancel = serde_json::to_vec(&serde_json::json!({"key":conflict["key"]})).unwrap();
    cmd!(Post, "cancel", br#"{"key":"old"}"#, 409);
    cmd!(Post, "cancel", br#"{"key":"a","other":1}"#, 400);
    assert_eq!(
        owner
            .pg_command(
                Method::Post,
                "/api/pg/cancel",
                &cancel,
                denied,
                &mut work,
                &mut p,
                &mut out
            )
            .status,
        403
    );
    assert_eq!(cmd!(Get, "conflict", b"", 200), conflict);
    let status = cmd!(Get, "status", b"", 200);
    assert_eq!(status["auto_blocked"], true);
    assert_eq!(status["err"], 13);
    assert!(!owner.pg_check_destination(9_000_000));
    assert!(owner.pg_probe_ready(1, generation));
    assert!(owner.pg_take().is_none());
    cmd!(Post, "flush", b"{}", 503);
    cmd!(Post, "test", b"{}", 202);
    cmd!(Post, "cancel", &cancel, 409);
    let repeat = owner.pg_take().unwrap();
    assert!(owner.pg_conflict(repeat, candidate, 2, 9_000_002));
    let again = cmd!(Get, "conflict", b"", 200);
    assert_ne!(again["key"], conflict["key"]);
    cmd!(Post, "cancel", &cancel, 409);
    let cancel = serde_json::to_vec(&serde_json::json!({"key":again["key"]})).unwrap();
    cmd!(Post, "cancel", &cancel, 200);
    cmd!(Post, "cancel", &cancel, 409);
    cmd!(Get, "conflict", b"", 409);
    assert!(owner.grant_scope(0) == Some(old_scope));
    assert_eq!(owner.active().unwrap().generation, generation);
    assert_eq!(cmd!(Get, "status", b"", 200)["auto_blocked"], true);
    assert!(owner.pg_probe_ready(1, generation));
    cmd!(Post, "test", b"{}", 202);
    let manual = owner.pg_take().unwrap();
    assert!(owner.pg_finish_at(manual, ResultCode::Ok, 1, 0, 9_000_010, 0));
    assert!(owner.pg_check_destination(9_000_011));
    assert_eq!(cmd!(Get, "status", b"", 200)["auto_blocked"], false);
    assert!(owner.pg_take().is_none());
    assert!(owner.pg_worker(1, generation, false));
    assert!(!owner.pg_check_destination(10_000_000));
    assert!(owner.pg_probe_ready(1, generation));
    let previous = owner.pg_take().unwrap();
    let mut edit = serde_json::json!({"setup":{"generation":updated["generation"],"host":"other.test","port":5432,"db":"samples","user":"demo"},"pass":"","bound":true});
    assert_eq!(
        call!(Post, &serde_json::to_vec(&edit).unwrap(), 409)["err"],
        "incomplete"
    );
    edit["pass"] = "changed-key".into();
    call!(Post, &serde_json::to_vec(&edit).unwrap(), 200);
    assert_eq!(
        call!(Post, &serde_json::to_vec(&edit).unwrap(), 409)["err"],
        "stale"
    );
    updated["host"] = "other.test".into();
    updated["db"] = "samples".into();
    updated["user"] = "demo".into();
    updated["port"] = 5432.into();
    assert_eq!(owner.grant_scope(0).unwrap().target, binding.target);
    assert!(!owner.pg_finish_at(previous, ResultCode::Ok, 1, 0, 10_000_003, 0));
    assert!(!owner.pg_check_destination(10_000_004));
    assert!(owner.pg_probe_ready(1, generation + 1));
    assert_eq!(owner.pg_take().unwrap().action(), Action::Test);
    updated["generation"] = (generation + 1).to_string().into();
    let mut media = Media::new(&mut c).unwrap();
    let active = settings::load(&mut media, &mut p, Some(&mut work))
        .unwrap()
        .unwrap();
    let mut startup = Owner::attach(setup().0, media, Some(active)).unwrap();
    let mut restored = startup
        .open(
            flash::FMT,
            flash::ID,
            binding,
            &mut pages,
            &mut d,
            &mut statuses,
            &mut p,
            |_| true,
            |_| false,
        )
        .unwrap();
    assert_eq!(restored.boot(), 2);
    let reply = restored.pg_config(Method::Get, b"", access, &mut work, &mut p, &mut out);
    assert_eq!(reply.status, 200);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(reply.json).unwrap(),
        updated
    );
    assert!(!restored.pg_worker(1, active.generation, true));
    assert!(restored.pg_take().is_none());
    assert!(!restored.pg_check_destination(0));
    assert!(restored.pg_probe_ready(2, active.generation));
    assert_eq!(restored.pg_take().unwrap().action(), Action::Test);
}

#[test]
#[ignore = "fills all 97965 slots, run explicitly in release"]
fn full_s1_history() {
    use atomfast_gateway::{
        afm_store::{status::Binding, DESCRIPTOR},
        http::Access,
        placement::{PageSummary, PAGES},
        runtime::{Buffer, LocalProfile, Owner},
        volume::Volume,
        wifi_record,
    };
    let mut chip = flash::Chip::default();
    let mut pages = vec![PageSummary::default(); PAGES];
    let (mut d, mut m, mut p) = ([0; DESCRIPTOR], [0; PAGE], [0; PAGE]);
    let volume = Volume {
        accounting_area: Some([21; 24]),
        board: [2; 6],
        instance: flash::ID,
        binding: Binding {
            target: [1; 24],
            database_generation: 3,
            revision: 1,
            medium: [3; 16],
        },
    };
    use atomfast_gateway::media::{Flash, Partition};
    // Preserve the preimage of every changed sector during one append. Replay
    // cuts in reverse so no second 97965-row build or full-chip copy is needed.
    struct Trace<'a>(
        &'a mut flash::Chip,
        &'a Cell<bool>,
        &'a mut Vec<(u32, Box<[u8; PAGE]>)>,
    );
    impl Trace<'_> {
        fn before(&mut self, part: Partition, o: u32) {
            if self.1.get() {
                let at = part.base + o;
                self.2.push((
                    at,
                    Box::new(self.0.pages.get(&at).copied().unwrap_or([255; PAGE])),
                ));
            }
        }
    }
    impl Flash for Trace<'_> {
        type Error = ();
        fn check_s1(&mut self, n: u32, part: Partition) -> Result<(), ()> {
            self.0.check_s1(n, part)
        }
        fn read(&mut self, part: Partition, o: u32, b: &mut [u8]) -> Result<(), ()> {
            self.0.read(part, o, b)
        }
        fn erase_sector(&mut self, part: Partition, o: u32) -> Result<(), ()> {
            self.before(part, o);
            self.0.erase_sector(part, o)
        }
        fn program(&mut self, part: Partition, o: u32, b: &[u8]) -> Result<(), ()> {
            self.before(part, o);
            self.0.program(part, o, b)
        }
    }
    let enabled = Cell::new(false);
    let mut writes = Vec::new();
    let mut media = Media::new(Trace(&mut chip, &enabled, &mut writes)).unwrap();
    volume.prepare(&mut media, &mut d, &mut p).unwrap();
    let task = Task::restore(
        Mock(None, 0, 19, None),
        Selection {
            revision: 0,
            device: None,
        },
        None,
    )
    .unwrap();
    let mut boot = Owner::attach(Gateway::new(task, Gap::default()), media, None).unwrap();
    let mut owner = boot
        .open_local(volume, &mut pages, &mut d, &mut m, &mut p)
        .unwrap();
    assert_eq!(
        owner
            .post(1, MANUAL, br#"{"addr":"010203040506","atype":0}"#, USER)
            .status,
        200
    );
    let mut bytes = wifi_record::initial();
    let profile = LocalProfile {
        first_dictionary: 1,
        event_dictionary: 2,
        targets: [97965, 0, 0],
    };
    let mut tick = 1;
    macro_rules! append {
        () => {{
            tick += 1;
            let b = if owner.active().is_some() {
                Buffer::Scratch(&mut bytes)
            } else {
                Buffer::Initial(&mut bytes)
            };
            owner
                .local_cycle(tick, b, profile, &mut d, &mut m, &mut p)
                .unwrap()
        }};
    }
    while owner.local_records() < 97965 {
        assert!(tick < 98000);
        append!();
    }
    let access = Access {
        authorized: true,
        command: USER,
    };
    let (mut recent, mut oldest) = (None, None);
    let (mut out, mut old) = (vec![0; 49152], vec![0; 49152]);
    let first = "/api/v1/readings?before=65";
    let mut paused = None;
    let mut paused_out = vec![0; 49152];
    assert_eq!(
        owner.readings_step(
            &mut paused,
            "/api/v1/readings",
            access,
            &mut p,
            &mut paused_out
        ),
        Ok(None)
    );
    assert_eq!(
        owner.readings_step(&mut oldest, first, access, &mut p, &mut old),
        Ok(None)
    );
    for step in 0..700 {
        if matches!(step, 150 | 350 | 550) {
            append!();
            assert_eq!(owner.local_records(), 97965);
            if step == 350 {
                assert_eq!(
                    owner.readings_step(
                        &mut paused,
                        "/api/v1/readings",
                        access,
                        &mut p,
                        &mut paused_out
                    ),
                    Err(409)
                );
            }
            if step == 150 {
                assert_eq!(
                    owner.readings_step(&mut oldest, first, access, &mut p, &mut old),
                    Err(409)
                );
            }
        }
        if let Some(n) = owner
            .readings_step(&mut recent, "/api/v1/readings", access, &mut p, &mut out)
            .unwrap()
        {
            let reply: serde_json::Value = serde_json::from_slice(&out[..n]).unwrap();
            let rows = reply["rows"].as_array().unwrap();
            assert_eq!(rows.len(), 64);
            assert_eq!(reply["evicted"], serde_json::json!([]));
            for (i, r) in rows.iter().enumerate() {
                assert_eq!(r["seq"], (97902 + i).to_string());
            }
            assert!(step > 550);
            let mut retry = None;
            for _ in 0..900 {
                if let Some(n) = owner
                    .readings_step(&mut retry, first, access, &mut p, &mut old)
                    .unwrap()
                {
                    let r: serde_json::Value = serde_json::from_slice(&old[..n]).unwrap();
                    assert_eq!(r["rows"].as_array().unwrap().len(), 61);
                    assert_eq!(r["evicted"].as_array().unwrap().len(), 3);
                    // The next victim is seq 4. Its batch is still in flight.
                    use atomfast_core::{
                        batch::Raw,
                        exchange::{Attempt, HEADER},
                        loss,
                    };
                    use atomfast_gateway::{
                        afm_store::{
                            batch::Scratch,
                            status::{Patch, State, Status},
                            Store,
                        },
                        cold::dispatch::{Channel, Reception, Route},
                    };
                    let mut pair = [[0; PAGE]; 2];
                    let mut patches = std::array::from_fn(|_| Patch {
                        slot: 0,
                        expected: Status::EMPTY,
                        next: Status::EMPTY,
                    });
                    macro_rules! scratch {
                        () => {
                            Scratch {
                                descriptor: &mut d,
                                page: &mut p,
                                pair: &mut pair,
                                patches: &mut patches,
                            }
                        };
                    }
                    let mut ch = Channel::new(0, Route::Http).unwrap();
                    let g = owner.next_delivery_generation().unwrap();
                    let a = Attempt {
                        target: volume.binding.target,
                        database_generation: 3,
                        binding_revision: 1,
                        worker: 0,
                        session: [8; 24],
                        attempt: loss::attempt_id(volume.accounting_area.unwrap(), g).unwrap(),
                        grant: [9; 24],
                        batch_generation: g,
                    };
                    assert_eq!(
                        owner
                            .start_delivery(&mut ch, a, || Some(a), |_| true, scratch!())
                            .unwrap(),
                        64
                    );
                    let mut head = [0; 512];
                    let frames = owner
                        .delivery_request(&mut ch, Some(&a), "test.invalid", &mut head)
                        .unwrap();
                    let seqs: Vec<_> = frames[1][HEADER..]
                        .chunks_exact(atomfast_core::batch::WIDTH)
                        .map(|r| Raw::decode(r).unwrap().position.seq)
                        .collect();
                    assert!(seqs.contains(&4));
                    let mut late=format!("HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\n\r\n",HEADER+64*64).into_bytes();
                    late.extend_from_slice(&a.response_header(64).unwrap());
                    for row in frames[1][HEADER..].chunks_exact(atomfast_core::batch::WIDTH) {
                        let mut reply = [0; 64];
                        reply[..58].copy_from_slice(&Raw::decode(row).unwrap().position.identity());
                        reply[58] = atomfast_core::exchange::Outcome::Witnessed as u8;
                        late.extend_from_slice(&reply);
                    }
                    enabled.set(true);
                    append!();
                    enabled.set(false);
                    assert_eq!(owner.local_records(), 97965);
                    assert_eq!(
                        owner
                            .receive_delivery(&mut ch, a, Some(&late), || Some(a), scratch!())
                            .unwrap(),
                        Reception::Stale
                    );
                    let report = owner.pg_command(
                        atomfast_gateway::http::Method::Get,
                        "/api/pg/status",
                        b"",
                        access,
                        &mut [0; 1024],
                        &mut p,
                        &mut out,
                    );
                    let state: serde_json::Value = serde_json::from_slice(report.json).unwrap();
                    assert_eq!(
                        state["raw_states"],
                        serde_json::json!([97902, 0, 63, 0, 0, 0, 0])
                    );
                    enabled.set(true);
                    append!();
                    enabled.set(false);
                    assert_eq!(owner.local_records(), 97965);
                    let mut media = Media::new(&mut chip).unwrap();
                    let mut store =
                        Store::mount(&mut media, flash::FMT, flash::ID, &mut p, |_| true).unwrap();
                    assert_eq!(store.losses(&mut d, &mut p).unwrap().lost, 5);
                    let v = store.loss(3, &mut d, &mut p).unwrap();
                    assert_eq!((v.first, v.version, v.attempt), (4, 1, g));
                    assert_ne!(v.flags & loss::OUTCOME_UNKNOWN, 0);
                    let closed = store.loss(4, &mut d, &mut p).unwrap();
                    assert_eq!(
                        (
                            closed.first,
                            closed.version,
                            closed.attempt,
                            closed.context()
                        ),
                        (5, 1, 0, v.context())
                    );
                    for slot in 0..64 {
                        assert_eq!(
                            store
                                .status(volume.binding, slot, false, &mut d, &mut p)
                                .unwrap()
                                .state,
                            if matches!(slot, 3 | 4) {
                                State::Ready
                            } else {
                                State::Unknown
                            }
                        );
                    }
                    assert_eq!(writes.len(), 32);
                    while let Some((at, old)) = writes.pop() {
                        for n in [88, 0] {
                            chip.pages.get_mut(&at).unwrap()[n..].copy_from_slice(&old[n..]);
                            let mut media = Media::new(&mut chip).unwrap();
                            let mut store =
                                Store::mount(&mut media, flash::FMT, flash::ID, &mut p, |_| true)
                                    .unwrap();
                            let published = writes.len() >= 12;
                            let closed = writes.len() >= 28;
                            let step = writes.len() % 16;
                            assert_eq!(
                                store.losses(&mut d, &mut p).unwrap().lost,
                                if closed {
                                    5
                                } else if published {
                                    4
                                } else {
                                    3
                                }
                            );
                            store.read_page(0, &mut p).unwrap();
                            let seq = atomfast_core::raw::decode(&p[64 + 3 * 192..64 + 4 * 192])
                                .unwrap()
                                .meta
                                .seq;
                            assert_eq!(seq, if published { 97969 } else { 4 });
                            let second = atomfast_core::raw::decode(&p[64 + 4 * 192..64 + 5 * 192])
                                .unwrap()
                                .meta
                                .seq;
                            assert_eq!(second, if closed { 97970 } else { 5 });
                            if closed {
                                let loss = store.loss(4, &mut d, &mut p).unwrap();
                                assert_eq!((loss.first, loss.attempt), (5, 0));
                            }
                            // Roots are erased/programmed at steps 11/12 and 15/16.
                            // No status may authorize work with a torn or missing root.
                            let uncertain =
                                matches!(step, 11 | 15) || (n != 0 && matches!(step, 10 | 14));
                            assert_eq!(
                                store.uncertain(),
                                uncertain,
                                "step {} prefix {n}",
                                writes.len() + 1
                            );
                            for slot in [0, 3, 4, 63] {
                                let result =
                                    store.status(volume.binding, slot, false, &mut d, &mut p);
                                if uncertain {
                                    assert_eq!(
                                        result,
                                        Err(atomfast_gateway::afm_store::Error::Uncertain)
                                    );
                                    continue;
                                }
                                let prior = result.unwrap();
                                assert_eq!(
                                    prior.state,
                                    if !published {
                                        State::Sending
                                    } else if slot == 3 || (closed && slot == 4) {
                                        State::Ready
                                    } else {
                                        State::Unknown
                                    }
                                );
                            }
                            if published {
                                assert_eq!(store.loss(3, &mut d, &mut p).unwrap().attempt, g);
                            }
                        }
                    }
                    let mut media = Media::new(&mut chip).unwrap();
                    let mut store =
                        Store::mount(&mut media, flash::FMT, flash::ID, &mut p, |_| true).unwrap();
                    assert_eq!(
                        store
                            .recover_local_batches(volume.binding, scratch!())
                            .unwrap(),
                        1
                    );
                    assert_eq!(
                        store
                            .status(volume.binding, 3, false, &mut d, &mut p)
                            .unwrap()
                            .state,
                        State::Unknown
                    );
                    return;
                }
            }
            panic!("retry timed out");
        }
    }
    panic!("recent history timed out");
}
