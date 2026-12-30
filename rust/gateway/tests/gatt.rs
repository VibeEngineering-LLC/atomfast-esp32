use atomfast_core::{
    decoder::{DecodeError, Session, CHARACTERISTIC, SERVICE},
    ledger::{Arrival, TimeReversed},
};
use atomfast_gateway::{
    config::{BleConfig, Selection},
    gatt::{Client, Command::*, Discovery, Handles, Peer},
};

const PEER: Peer = Peer {
    address: [1, 2, 3, 4, 5, 6],
    address_type: 0,
};
const OTHER: Peer = Peer {
    address_type: 1,
    ..PEER
};
const DATA: [u8; 13] = [
    0, 0xee, 0xee, 0xe1, 0x3c, 7, 0x7a, 0xba, 0x3d, 0x26, 0, 0x40, 0x19,
];

fn start() -> (BleConfig, Client, Session) {
    let mut cfg = BleConfig::restore(Selection {
        revision: 4,
        device: Some(PEER.device()),
    });
    let session = cfg.receiver().begin().unwrap();
    (cfg, Client::new(session, PEER, 0).unwrap(), session)
}
fn discovery() -> Discovery {
    Discovery {
        service: SERVICE,
        characteristic: CHARACTERISTIC,
        range: (1, 20),
        handles: Handles {
            value: 12,
            cccd: 15,
        },
        supports_notify: true,
    }
}
fn register(c: &mut Client, s: Session) {
    assert_eq!(c.opened(s, PEER, 0), Search(SERVICE));
    assert_eq!(c.discovered(s, 0, Some(discovery())), Register(12));
    assert_eq!(c.registered(s, 12, true), WriteWithResponse(15, [1, 0]));
}
#[test]
fn c2_frame_requires_ack_and_live_binding() {
    let (mut cfg, mut c, s) = start();
    register(&mut c, s);
    assert!(c.capture(s, 0, PEER, 1, 12, &DATA).is_none());
    assert_eq!(c.written(cfg.receiver(), s, 1, 15, true, 1), Ignore);
    assert_eq!(c.written(cfg.receiver(), s, 0, 15, true, 1), Ready);
    assert!(c.capture(s, 0, OTHER, 2, 12, &DATA).is_none());
    assert!(c.capture(s, 0, PEER, 2, 15, &DATA).is_none());
    let f = c.capture(s, 0, PEER, 2, 12, &DATA).unwrap();
    let update = c.dispatch(cfg.receiver(), &f).unwrap().unwrap();
    let Arrival::Reading(r, None) = update.arrival else {
        panic!()
    };
    assert_eq!(
        (
            r.value.pulses_2s,
            r.value.cps,
            r.value.battery_pct,
            r.value.temp_c
        ),
        (38, 19.0, Some(64), 25)
    );
    let w = cfg.begin(4, None).unwrap();
    cfg.finish(w, true).unwrap();
    assert_eq!(
        c.dispatch(cfg.receiver(), &f).unwrap().unwrap().arrival,
        Arrival::Rejected(DecodeError::NoSession)
    );
    assert!(cfg.receiver().current().last().is_none());
    assert_eq!(c.ended(cfg.receiver(), s, Some(0)), None);
}
#[test]
fn malformed_input_does_not_extend_liveness() {
    let (mut cfg, mut c, s) = start();
    register(&mut c, s);
    let rx = cfg.receiver();
    assert_eq!(c.written(rx, s, 0, 15, true, 1), Ready);
    let first = c.capture(s, 0, PEER, 2, 12, &[0; 13]).unwrap();
    c.dispatch(rx, &first).unwrap();
    let bad = c.capture(s, 0, PEER, 6_000_002, 12, &[0; 14]).unwrap();
    assert_eq!(
        c.dispatch(rx, &bad).unwrap().unwrap().arrival,
        Arrival::Rejected(DecodeError::WrongLength)
    );
    assert_eq!(rx.current().stale(6_000_002), Ok(Some(true)));
    assert_eq!(c.dispatch(rx, &first), Err(TimeReversed));
    assert!(rx.tick(6_000_003).unwrap().gap_after.is_some());
    assert_eq!(c.watchdog(10_000_002), Ignore);
    assert_eq!(c.watchdog(10_000_003), Close);
    assert_eq!(c.watchdog(10_000_004), Ignore);
    assert_eq!(c.ended(rx, s, Some(0)), Some(600));
    assert_eq!(c.ended(rx, s, Some(0)), None);
    let next = rx.retry_due(s).unwrap().unwrap();
    let mut n = Client::new(next, PEER, 10_600_003).unwrap();
    register(&mut n, next);
    assert_eq!(n.written(rx, next, 0, 15, true, 10_700_000), Ready);
    assert_eq!(n.dispatch(rx, &first), Ok(None));
    assert!(rx.current().last().is_none());
}
#[test]
fn wrong_peer_or_service_cannot_subscribe() {
    let (_, mut c, s) = start();
    assert_eq!(c.opened(s, OTHER, 0), Close);
    for d in [
        None,
        Some(Discovery {
            service: 1,
            ..discovery()
        }),
        Some(Discovery {
            characteristic: 1,
            ..discovery()
        }),
        Some(Discovery {
            supports_notify: false,
            ..discovery()
        }),
        Some(Discovery {
            range: (1, 14),
            ..discovery()
        }),
    ] {
        let (_, mut c, s) = start();
        c.opened(s, PEER, 0);
        assert_eq!(c.discovered(s, 0, d), Close);
        assert_eq!(c.registered(s, 12, true), Ignore);
    }
}
#[test]
fn failed_subscription_or_selection_change_closes_link() {
    for replace in [true, false] {
        let (mut cfg, mut c, s) = start();
        register(&mut c, s);
        if replace {
            let w = cfg.begin(4, Some(19)).unwrap();
            cfg.finish(w, true).unwrap();
        }
        assert_eq!(c.written(cfg.receiver(), s, 0, 15, replace, 1), Close);
        assert!(c.capture(s, 0, PEER, 2, 12, &DATA).is_none());
    }
}

#[test]
fn retry_uses_committed_mac_and_not_a_reused_handle() {
    let (mut cfg, mut c, s) = start();
    assert_eq!(s.device, 0x0102_0304_0506);
    assert!(Client::new(
        s,
        Peer {
            address: [7; 6],
            ..PEER
        },
        0
    )
    .is_none());
    assert!(Client::new(
        s,
        Peer {
            address_type: 4,
            ..PEER
        },
        0
    )
    .is_none());
    let rx = cfg.receiver();
    let mut timer = c.schedule_after_end(rx, s, None, 100).unwrap();
    assert_eq!(timer.deadline_us(), 600_100);
    assert!(timer.poll(rx, 600_099).unwrap().is_none());
    let (next, mut retry) = timer.poll(rx, 600_100).unwrap().unwrap();
    assert!(timer.poll(rx, 600_101).unwrap().is_none());
    let mut second = retry.schedule_after_end(rx, next, None, 700_000).unwrap();
    assert_eq!(second.deadline_us(), 1_900_000);
    let w = cfg.begin(4, Some(PEER.device())).unwrap();
    cfg.finish(w, true).unwrap();
    assert!(second.poll(cfg.receiver(), 1_900_000).unwrap().is_none());
    assert_eq!(cfg.receiver().begin().unwrap().selection, 5);
}

#[test]
fn callback_memory_can_be_reused_before_dispatch() {
    use atomfast_gateway::inbox::{Event, Inbox, Push};
    let (mut cfg, mut c, s) = start();
    register(&mut c, s);
    let rx = cfg.receiver();
    assert_eq!(c.written(rx, s, 0, 15, true, 1), Ready);
    let mut q = Inbox::<2>::new(s, 1);
    let mut data = DATA;
    for i in 0..3 {
        let frame = c.capture(s, 0, PEER, 2 + i * 2_000_000, 12, &data).unwrap();
        assert_eq!(
            q.push(frame),
            if i == 2 { Push::Overflow } else { Push::Queued }
        );
        data.fill(0);
    }
    for expected in [38, 0] {
        let Some(Event::Data(f)) = q.pop() else {
            panic!()
        };
        let Arrival::Reading(reading, _) = c.dispatch(rx, &f).unwrap().unwrap().arrival else {
            panic!()
        };
        assert_eq!(reading.value.pulses_2s, expected);
    }
    assert!(matches!(q.pop(),Some(Event::Loss(l)) if l.session==s && l.callbacks==1));
    assert_eq!(rx.current().last().unwrap().at_us, 2_000_002);
}

#[test]
fn delayed_registration_and_descriptor_cannot_activate_new_owner() {
    let (mut cfg, mut old, s) = start();
    old.opened(s, PEER, 0);
    old.discovered(s, 0, Some(discovery()));
    let rx = cfg.receiver();
    let mut timer = old.schedule_after_end(rx, s, Some(0), 10).unwrap();
    let (next, mut client) = timer.poll(rx, 600_010).unwrap().unwrap();
    assert!(!old.owns(s, PEER));
    assert!(!rx.owns(s));
    assert!(rx.owns(next));
    assert_eq!(client.opened(next, PEER, 0), Search(SERVICE));
    assert_eq!(client.discovered(next, 0, Some(discovery())), Register(12));
    assert_eq!(client.registered(s, 12, true), Ignore);
    assert_eq!(
        client.registered(next, 12, true),
        WriteWithResponse(15, [1, 0])
    );
    assert_eq!(client.written(rx, s, 0, 15, true, 600_011), Ignore);
    assert_eq!(client.invalidate(s), Ignore);
    assert!(client.capture(next, 0, PEER, 600_012, 12, &DATA).is_none());
    assert_eq!(client.written(rx, next, 0, 15, true, 600_013), Ready);
    assert_eq!(client.invalidate(next), Close);
    assert!(client.capture(next, 0, PEER, 600_014, 12, &DATA).is_none());
    assert_eq!(client.invalidate(next), Ignore);
}

#[test]
fn accepted_frame_preserves_original_payload_and_time_in_afm1() {
    use atomfast_core::raw::{decode, Metadata, RawSlot, Timestamp};
    let (mut cfg, mut c, s) = start();
    register(&mut c, s);
    let rx = cfg.receiver();
    assert_eq!(c.written(rx, s, 0, 15, true, 3), Ready);
    let f = c.capture(s, 0, PEER, 1_234_567, 12, &DATA).unwrap();
    let Arrival::Reading(reading, None) = c.dispatch(rx, &f).unwrap().unwrap().arrival else {
        panic!()
    };
    let m = Metadata {
        instance: [5; 24],
        dictionary_index: 1,
        stream: 9,
        version: 1,
        seq: 45,
        registration_order: 55,
        boot: 3,
        timestamp: Timestamp::Unknown,
        config_revision: 4,
        valid: true,
        session: 123,
        source_id: 17,
        interval_us: 2_000_000,
        sample_flags: 0,
    };
    let bytes = RawSlot::from_reading(m, &reading).encode(&reading).unwrap();
    assert_eq!(&bytes[96..109], &DATA);
    let stored = decode(&bytes).unwrap();
    assert_eq!(stored.meta, m);
    assert_eq!(stored.mono_us, 1_234_567);
    assert!(stored.verify_reading(&reading).is_ok());
    let mut altered = bytes;
    altered[96] ^= 1;
    assert!(decode(&altered).unwrap().verify_reading(&reading).is_err());
}
