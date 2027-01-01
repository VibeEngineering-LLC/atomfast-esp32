use atomfast_core::channel::{Channel, Raw};
use atomfast_gateway::poll::{
    scd43::{Action, Event, Reply},
    Binding, Bus, Outcome, Queue, Sensor,
};

// Sensirion SCD4x v1.7 tables 31, 27, 11. W is synthetic.
const MODEL: [u8; 3] = [0x54, 0x41, 0xe9];
const ID: [u8; 9] = [0xf8, 0x96, 0x31, 0x9f, 7, 0xc2, 0x3b, 0xbe, 0x89];
const DATA: [u8; 9] = [1, 0xf4, 0x33, 0x66, 0x67, 0xa2, 0x5e, 0xb9, 0x3c];
const READY: [u8; 3] = [0, 1, 0xb0];
const FIRST: u64 = 5_003_000;

fn binding() -> Binding {
    Binding {
        sensor: Sensor::Scd43,
        identity: 0xf896_9f07_3bbe,
        period_us: 5_000_000.try_into().unwrap(),
    }
}

fn enabled() -> Queue {
    let mut q = Queue::new(Bus::Internal);
    assert!(q.enable_scd43(binding(), 1, 0, 1000.try_into().unwrap()));
    q
}

fn step(q: &mut Queue, at: u64, action: Action, reply: Reply<'_>) -> Event {
    let r = q.start(at).unwrap();
    assert_eq!(q.scd43_action(r), Some((Bus::Internal, 0x62, action)));
    q.scd43_finish(r, at, reply)
}

fn write(q: &mut Queue, at: u64, cmd: u16) {
    assert!(matches!(
        step(q, at, Action::Write(cmd.to_be_bytes()), Reply::Ack),
        Event::Pending
    ));
}

fn identify(q: &mut Queue) {
    write(q, 0, 0x202f);
    assert!(q.start(999).is_none());
    assert!(matches!(
        step(q, 1000, Action::ReadThree, Reply::Data(&MODEL)),
        Event::Pending
    ));
    write(q, 1000, 0x3682);
    assert!(q.start(1999).is_none());
}

fn running() -> Queue {
    let mut q = enabled();
    identify(&mut q);
    assert!(matches!(
        step(&mut q, 2000, Action::ReadNine, Reply::Data(&ID)),
        Event::Pending
    ));
    write(&mut q, 2000, 0x21b1);
    assert!(q.start(FIRST - 1).is_none());
    q
}

fn request(q: &mut Queue, t: u64) {
    write(q, t, 0xe4b8);
    assert!(q.start(t + 999).is_none());
    assert!(matches!(
        step(q, t + 1000, Action::ReadThree, Reply::Data(&READY)),
        Event::Pending
    ));
    write(q, t + 1000, 0xec05);
    assert!(q.start(t + 1999).is_none());
}

#[test]
fn continuous_co2_only_no_restarts_or_bus_lock() {
    let mut q = running();
    let neighbor = Binding {
        sensor: Sensor::IndoorSht45,
        ..binding()
    };
    assert!(q.configure(neighbor.sensor, 1, Some(neighbor), FIRST - 1));
    let n = q.start(FIRST - 1).unwrap();
    assert_eq!(q.scd43_action(n), None);
    assert_eq!(q.finish(n, FIRST - 1, true), Outcome::Accepted);
    assert!(q.configure(neighbor.sensor, 2, None, FIRST));
    for t in [FIRST, FIRST + 5_000_000] {
        assert_eq!(q.start(t - 1), None);
        request(&mut q, t);
        let Event::Sample(s) = step(&mut q, t + 2000, Action::ReadNine, Reply::Data(&DATA)) else {
            panic!()
        };
        assert_eq!((s.binding, s.revision, s.read_us), (binding(), 1, t + 2000));
        let [input] = s.inputs();
        assert_eq!(input.channel, Channel::Co2);
        assert_eq!(input.channel.unit(), "ppm");
        assert!(matches!(input.raw, Raw::Present(500.0)));
    }
}

#[test]
fn binding_model_and_identity_are_mandatory() {
    let w = 1000.try_into().unwrap();
    assert!(!Queue::new(Bus::External).enable_scd43(binding(), 1, 0, w));
    for b in [
        Binding {
            sensor: Sensor::IndoorSht45,
            ..binding()
        },
        Binding {
            identity: 1 << 48,
            ..binding()
        },
        Binding {
            period_us: 4_999_999.try_into().unwrap(),
            ..binding()
        },
    ] {
        assert!(!Queue::new(Bus::Internal).enable_scd43(b, 1, 0, w));
    }
    for bytes in [[0x14, 0x40, 0x51], [0x54, 0x41, 0]] {
        let mut q = enabled();
        write(&mut q, 0, 0x202f);
        assert!(matches!(
            step(&mut q, 1000, Action::ReadThree, Reply::Data(&bytes)),
            Event::Rejected(Outcome::Failed)
        ));
    }
    for i in [2, 5, 8, 9] {
        let mut q = enabled();
        identify(&mut q);
        let mut bytes = ID;
        if i == 9 {
            bytes[6..].copy_from_slice(&READY)
        } else {
            bytes[i] ^= 1
        }
        assert!(matches!(
            step(&mut q, 2000, Action::ReadNine, Reply::Data(&bytes)),
            Event::Rejected(Outcome::Failed)
        ));
    }
}

#[test]
fn status_rejects_missing_and_corrupt_data() {
    for bytes in [&[0, 1, 0][..], &[0, 1], &[0, 1, 0xb0, 0]] {
        let mut q = running();
        write(&mut q, FIRST, 0xe4b8);
        assert!(matches!(
            step(&mut q, FIRST + 1000, Action::ReadThree, Reply::Data(bytes)),
            Event::Rejected(Outcome::Failed)
        ));
    }
}

#[test]
fn incomplete_invalid_and_stale_frames_never_publish() {
    let mut cases: Vec<_> = (0..9).map(|n| DATA[..n].to_vec()).collect();
    for i in [2, 5, 8] {
        let mut b = DATA;
        b[i] ^= 1;
        cases.push(b.to_vec());
    }
    let mut invalid = DATA;
    invalid[..3].copy_from_slice(&[0x9c, 0x41, 0x74]);
    cases.push(invalid.to_vec());
    cases.push([&DATA[..], &[0]].concat());
    for b in cases {
        let mut q = running();
        request(&mut q, FIRST);
        assert!(matches!(
            step(&mut q, FIRST + 2000, Action::ReadNine, Reply::Data(&b)),
            Event::Rejected(Outcome::Failed)
        ));
        assert_eq!(q.stale(Sensor::Scd43, 10_000_000), Some(true));
    }
    let mut q = running();
    request(&mut q, FIRST);
    assert!(matches!(
        step(
            &mut q,
            FIRST + 5_000_000,
            Action::ReadNine,
            Reply::Data(&DATA)
        ),
        Event::Rejected(Outcome::Failed)
    ));
}

#[test]
fn timeout_requires_stop_then_reidentify_and_old_token_is_harmless() {
    let mut q = running();
    request(&mut q, FIRST);
    let old = q.start(FIRST + 2000).unwrap();
    let timeout = old.started_us + Queue::TRANSFER_US + 1;
    assert_eq!(q.expire(timeout), Outcome::Timeout);
    let retry = timeout + 5_000_000;
    write(&mut q, retry, 0x3f86);
    assert!(q.start(retry + 499_999).is_none());
    write(&mut q, retry + 500_000, 0x202f);
    assert!(matches!(
        q.scd43_finish(old, retry + 500_001, Reply::Data(&DATA)),
        Event::Rejected(Outcome::Obsolete)
    ));
}

#[test]
fn disable_and_generic_finish_never_authorize_a_sample() {
    let mut q = running();
    request(&mut q, FIRST);
    let r = q.start(FIRST + 2000).unwrap();
    assert!(q.configure(Sensor::Scd43, 2, None, r.started_us));
    assert!(matches!(
        q.scd43_finish(r, r.started_us, Reply::Data(&DATA)),
        Event::Rejected(Outcome::Obsolete)
    ));
    assert!(!q.enabled());
    let mut q = running();
    let r = q.start(FIRST).unwrap();
    assert_eq!(q.finish(r, FIRST, true), Outcome::Failed);
}

#[test]
fn not_ready_retries_without_stopping_but_never_extends_freshness() {
    for delayed in [false, true] {
        let mut q = running();
        write(&mut q, FIRST, 0xe4b8);
        assert!(matches!(
            step(
                &mut q,
                FIRST + 1000,
                Action::ReadThree,
                Reply::Data(&[0x80, 0, 0xa2])
            ),
            Event::Pending
        ));
        let retry = FIRST + 1000 + Queue::TRANSFER_US;
        assert_eq!(q.start(retry - 1), None);
        if delayed {
            write(&mut q, FIRST + 4_999_000, 0xe4b8);
            assert!(matches!(
                step(
                    &mut q,
                    FIRST + 5_000_000,
                    Action::ReadThree,
                    Reply::Data(&READY)
                ),
                Event::Rejected(Outcome::Failed)
            ));
        } else {
            request(&mut q, retry);
            assert!(matches!(
                step(&mut q, retry + 2000, Action::ReadNine, Reply::Data(&DATA)),
                Event::Sample(_)
            ));
            write(&mut q, FIRST + 5_000_000, 0xe4b8);
        }
    }
}
