use atomfast_core::channel::{Channel, Raw};
use atomfast_gateway::poll::{
    bmp580::{
        Action::{self, Read, Write},
        Event, Reply,
    },
    Binding, Bus, Outcome, Queue, Sensor,
};

const ID: u64 = 0x123456789;
const PERIOD: u32 = 5_000_000;

fn binding(sensor: Sensor) -> Binding {
    Binding {
        sensor,
        identity: ID,
        period_us: PERIOD.try_into().unwrap(),
    }
}
fn enabled() -> Queue {
    let mut q = Queue::new(Bus::External);
    assert!(q.enable_bmp580(binding(Sensor::Bmp580), 1, 0, 0x47, 0x50));
    q
}

fn step(q: &mut Queue, at: u64, action: Action, reply: Reply<'_>) -> Event {
    let r = q.start(at).unwrap();
    assert_eq!(q.bmp580_action(r), Some((Bus::External, 0x47, action)));
    q.bmp580_finish(r, at + 100, Some(ID), reply)
}

const SETUP: [(Action, &[u8]); 5] = [
    (Read(1, 1), &[0x50]),
    (Read(0x28, 1), &[2]),
    (Read(0x36, 2), &[0x40, 0xf0]),
    (Read(0x15, 1), &[1]),
    (Read(0x27, 1), &[0]),
];
fn prefix(q: &mut Queue, count: usize) {
    for (i, &(action, bytes)) in SETUP.iter().take(count).enumerate() {
        assert!(matches!(
            step(q, i as u64 * 100, action, Reply::Data(bytes)),
            Event::Pending
        ));
    }
}
fn begin(q: &mut Queue) {
    prefix(q, 5);
    assert!(matches!(
        step(q, 500, Write(0x37, 0xf2), Reply::Ack),
        Event::Pending
    ));
    assert_eq!(q.start(50_599), None);
}
fn ready(q: &mut Queue) {
    begin(q);
    assert!(matches!(
        step(q, 50_600, Read(0x27, 1), Reply::Data(&[1])),
        Event::Pending
    ));
}

#[test]
fn only_absolute_pressure_in_pa_and_period_from_cycle_start() {
    for pa in [30000., 70000., 101325.015625, 110000.] {
        let mut q = enabled();
        ready(&mut q);
        let [a, b, c, _] = ((pa * 64.) as u32).to_le_bytes();
        let Event::Sample(s) = step(
            &mut q,
            50_700,
            Read(0x1d, 6),
            Reply::Data(&[9, 8, 7, a, b, c]),
        ) else {
            panic!()
        };
        assert_eq!(s.binding, binding(Sensor::Bmp580));
        assert_eq!((s.read_us, s.revision), (50_800, 1));
        let [input] = s.inputs();
        assert_eq!(input.channel, Channel::Pressure);
        assert!(matches!(input.raw,Raw::Present(x) if x==pa));
        assert_eq!(q.start(4_999_999), None);
        assert!(q.start(5_000_000).is_some());
    }
}

#[test]
fn setup_must_match_before_forcing() {
    for (i, bytes) in [
        (0, &[0x51][..]),
        (1, &[0]),
        (1, &[6]),
        (1, &[10]),
        (2, &[0, 0xf0]),
        (2, &[0x40, 0xf1]),
        (2, &[0x40, 0x70]),
        (3, &[0]),
        (4, &[1]),
        (4, &[16]),
    ] {
        let mut q = enabled();
        prefix(&mut q, i);
        assert!(matches!(
            step(&mut q, i as u64 * 100, SETUP[i].0, Reply::Data(bytes)),
            Event::Rejected(Outcome::Failed)
        ));
    }
}
#[test]
fn missing_or_stale_measurements_never_become_samples() {
    for status in [0, 17, 255] {
        let mut q = enabled();
        begin(&mut q);
        assert!(matches!(
            step(&mut q, 50_600, Read(0x27, 1), Reply::Data(&[status])),
            Event::Rejected(Outcome::Failed)
        ));
    }
    for n in 0..=7 {
        let mut q = enabled();
        ready(&mut q);
        assert!(matches!(
            step(&mut q, 50_700, Read(0x1d, 6), Reply::Data(&[0; 7][..n])),
            Event::Rejected(Outcome::Failed)
        ));
    }
    let mut q = enabled();
    ready(&mut q);
    assert!(matches!(
        step(
            &mut q,
            10_000_000,
            Read(0x1d, 6),
            Reply::Data(&[0, 0, 0, 0, 0, 96])
        ),
        Event::Rejected(Outcome::Failed)
    ));
    assert_eq!(q.stale(Sensor::Bmp580, 10_000_100), Some(true));
}
#[test]
fn chip_id_is_not_instance_identity() {
    let mut internal = Queue::new(Bus::Internal);
    assert!(!internal.enable_bmp580(binding(Sensor::Bmp580), 1, 0, 0x46, 0x50));
    for (sensor, address, chip) in [
        (Sensor::OutdoorSht45, 0x46, 0x50),
        (Sensor::Bmp580, 0x44, 0x50),
        (Sensor::Bmp580, 0x46, 0),
    ] {
        assert!(!Queue::new(Bus::External).enable_bmp580(binding(sensor), 1, 0, address, chip));
    }
    for instance in [None, Some(0x50), Some(ID + 1)] {
        let mut q = enabled();
        ready(&mut q);
        let r = q.start(50_700).unwrap();
        assert!(matches!(
            q.bmp580_finish(r, 50_800, instance, Reply::Data(&[0, 0, 0, 0, 0, 96])),
            Event::Rejected(Outcome::Failed)
        ));
    }
}
#[test]
fn conversion_yields_and_timeout_restarts_identification() {
    let mut q = enabled();
    begin(&mut q);
    assert!(q.enable_sht45(
        Binding {
            identity: 7,
            ..binding(Sensor::OutdoorSht45)
        },
        1,
        600
    ));
    let r = q.start(600).unwrap();
    assert!(q.bmp580_action(r).is_none());
    assert_eq!(q.finish(r, 700, false), Outcome::Failed);
    let late = q.start(50_600).unwrap();
    assert_eq!(q.expire(100_601), Outcome::Timeout);
    assert!(q.configure(Sensor::OutdoorSht45, 2, None, 100_601));
    let retry = q.start(5_100_601).unwrap();
    assert_eq!(
        q.bmp580_action(retry),
        Some((Bus::External, 0x47, Read(1, 1)))
    );
    assert!(matches!(
        q.bmp580_finish(late, 5_100_601, Some(ID), Reply::Fault),
        Event::Rejected(Outcome::Obsolete)
    ));
    assert_eq!(q.finish(retry, 5_100_601, true), Outcome::Failed);
}
#[test]
fn disable_during_transfer_invalidates_data() {
    let mut q = enabled();
    ready(&mut q);
    let r = q.start(50_700).unwrap();
    assert!(q.configure(Sensor::Bmp580, 2, None, 50_720));
    assert!(matches!(
        q.bmp580_finish(r, 50_800, Some(ID), Reply::Data(&[0, 0, 0, 0, 0, 96])),
        Event::Rejected(Outcome::Obsolete)
    ));
    assert!(!q.enabled());
}

#[test]
fn adapter_fault_and_out_of_range_data_are_rejected() {
    let mut q = Queue::new(Bus::External);
    assert!(q.enable_bmp580(binding(Sensor::Bmp580), 1, 0, 0x46, 0x51));
    let r = q.start(0).unwrap();
    assert_eq!(q.bmp580_action(r), Some((Bus::External, 0x46, Read(1, 1))));
    assert!(matches!(
        q.bmp580_finish(r, 100, Some(ID), Reply::Fault),
        Event::Rejected(Outcome::Failed)
    ));
    for raw in [30_000u32 * 64 - 1, 110_000 * 64 + 1, 0xffffff] {
        let mut q = enabled();
        ready(&mut q);
        let [a, b, c, _] = raw.to_le_bytes();
        assert!(matches!(
            step(
                &mut q,
                50_700,
                Read(0x1d, 6),
                Reply::Data(&[0, 0, 0, a, b, c])
            ),
            Event::Rejected(Outcome::Failed)
        ));
    }
}
