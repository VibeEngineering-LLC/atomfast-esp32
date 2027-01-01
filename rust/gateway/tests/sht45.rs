use atomfast_core::channel::{correct, Channel, Raw, Source};
use atomfast_gateway::poll::{
    sht45::{Action, Event, Reply},
    Binding, Bus, Outcome, Queue, Sensor,
};

const ID: [u8; 6] = [0xbe, 0xef, 0x92, 0x12, 0x34, 0x37];
const OTHER: [u8; 6] = [0x56, 0x78, 0x7d, 0x12, 0x34, 0x37];
const IN: [u8; 6] = [0x66, 0x66, 0x93, 0x99, 0x99, 0xbe];
const OUT: [u8; 6] = [0x33, 0x33, 0x88, 0x33, 0x33, 0x88];

fn binding(sensor: Sensor, identity: u64) -> Binding {
    Binding {
        sensor,
        identity,
        period_us: 5_000_000.try_into().unwrap(),
    }
}

fn enabled(sensor: Sensor, id: u64) -> Queue {
    let mut q = Queue::new(sensor.bus());
    assert!(q.enable_sht45(binding(sensor, id), 1, 0));
    q
}

fn step(q: &mut Queue, at: u64, action: Action, reply: Reply<'_>) -> Event {
    let request = q.start(at).unwrap();
    assert_eq!(
        q.sht45_action(request),
        Some((request.binding.sensor.bus(), 0x44, action))
    );
    q.sht45_finish(request, at + 100, reply)
}

fn begin(q: &mut Queue, id: &[u8]) {
    assert!(matches!(
        step(q, 0, Action::Write(0x89), Reply::Ack),
        Event::Pending
    ));
    assert!(matches!(
        step(q, 100, Action::ReadSix, Reply::Data(id)),
        Event::Pending
    ));
    assert!(matches!(
        step(q, 200, Action::Write(0xfd), Reply::Ack),
        Event::Pending
    ));
    assert!(q.start(10_299).is_none());
}

fn finish(q: &mut Queue, data: &[u8], id: &[u8]) -> Event {
    assert!(matches!(
        step(q, 10_300, Action::ReadSix, Reply::Data(data)),
        Event::Pending
    ));
    assert!(matches!(
        step(q, 10_400, Action::Write(0x89), Reply::Ack),
        Event::Pending
    ));
    step(q, 10_500, Action::ReadSix, Reply::Data(id))
}

#[test]
fn separate_positions_survive_restart_and_feed_the_channel_codec() {
    for _boot in 0..2 {
        let mut a = enabled(Sensor::IndoorSht45, 0xbeef1234);
        let mut b = enabled(Sensor::OutdoorSht45, 0x56781234);
        begin(&mut a, &ID);
        begin(&mut b, &OTHER);
        for (q, sensor, data, id, temp, rh) in [
            (&mut a, Sensor::IndoorSht45, IN, ID, 25., 69.),
            (&mut b, Sensor::OutdoorSht45, OUT, OTHER, -10., 19.),
        ] {
            let Event::Sample(s) = finish(q, &data, &id) else {
                panic!()
            };
            assert_eq!(s.binding.sensor, sensor);
            assert_eq!(s.revision, 1);
            assert_eq!(s.read_us, 10_400);
            let rows = s.inputs();
            assert!(matches!(rows[0].raw, Raw::Present(t) if t == temp));
            assert!(matches!(rows[1].raw, Raw::Present(h) if h == rh));
            let source = Source {
                instance: [sensor as u8; 24],
                stream: 1,
            };
            correct(
                source,
                1,
                &[Channel::Temperature, Channel::Humidity],
                &rows,
                0,
                None,
            )
            .unwrap();
            assert!(q.start(4_999_999).is_none());
            assert!(q.start(5_000_000).is_some());
        }
    }
}

#[test]
fn disabled_missing_swapped_unbound_or_replaced_never_yields_a_sample() {
    let mut q = Queue::new(Bus::Internal);
    assert!(q.start(0).is_none());
    assert!(!q.enable_sht45(binding(Sensor::OutdoorSht45, 1), 1, 0));
    assert!(!q.enable_sht45(binding(Sensor::IndoorSht45, 1 << 32), 1, 0));
    assert!(!q.enable_sht45(binding(Sensor::Scd43, 1), 1, 0));
    for (sensor, id, mismatch) in [
        (Sensor::IndoorSht45, 0xbeef1234, OTHER),
        (Sensor::OutdoorSht45, 0x56781234, ID),
    ] {
        let mut q = enabled(sensor, id);
        assert!(matches!(
            step(&mut q, 0, Action::Write(0x89), Reply::Fault),
            Event::Rejected(Outcome::Failed)
        ));
        assert!(q.enabled());
        assert_eq!(q.stale(sensor, 10_000_000), Some(true));
        step(&mut q, 10_000_000, Action::Write(0x89), Reply::Ack);
        assert!(matches!(
            step(&mut q, 10_000_100, Action::ReadSix, Reply::Data(&mismatch)),
            Event::Rejected(Outcome::Failed)
        ));
    }
    let mut q = enabled(Sensor::IndoorSht45, 0xbeef1234);
    begin(&mut q, &ID);
    assert!(matches!(
        finish(&mut q, &IN, &OTHER),
        Event::Rejected(Outcome::Failed)
    ));
}

#[test]
fn short_or_corrupted_words_timeout_and_reconfiguration_discard_pending_values() {
    for i in 0..6 {
        let mut q = enabled(Sensor::IndoorSht45, 0xbeef1234);
        begin(&mut q, &ID);
        let mut bad = IN;
        bad[i] ^= 1;
        assert!(matches!(
            step(&mut q, 10_300, Action::ReadSix, Reply::Data(&bad)),
            Event::Rejected(Outcome::Failed)
        ));
        let mut q = enabled(Sensor::IndoorSht45, 0xbeef1234);
        step(&mut q, 0, Action::Write(0x89), Reply::Ack);
        assert!(matches!(
            step(&mut q, 100, Action::ReadSix, Reply::Data(&ID[..i])),
            Event::Rejected(Outcome::Failed)
        ));
    }
    let mut q = enabled(Sensor::IndoorSht45, 0xbeef1234);
    begin(&mut q, &ID);
    let old = q.start(10_300).unwrap();
    assert_eq!(q.expire(60_301), Outcome::Timeout);
    assert!(matches!(
        q.sht45_finish(old, 60_302, Reply::Data(&IN)),
        Event::Rejected(Outcome::Obsolete)
    ));
    let retry = q.start(5_060_301).unwrap();
    assert_eq!(q.sht45_action(retry).unwrap().2, Action::Write(0x89));
    assert!(q.configure(Sensor::IndoorSht45, 2, None, 5_060_302));
    assert_eq!(q.sht45_action(retry), None);
    assert!(matches!(
        q.sht45_finish(retry, 5_060_303, Reply::Ack),
        Event::Rejected(Outcome::Obsolete)
    ));
}

#[test]
fn conversion_releases_bus_and_a_boolean_success_cannot_bypass_identity() {
    let mut q = enabled(Sensor::IndoorSht45, 0xbeef1234);
    begin(&mut q, &ID);
    assert!(q.configure(Sensor::Scd43, 1, Some(binding(Sensor::Scd43, 7)), 10_299));
    let peer = q.start(10_299).unwrap();
    assert_eq!(peer.binding.sensor, Sensor::Scd43);
    assert_eq!(q.finish(peer, 10_300, true), Outcome::Accepted);
    let read = q.start(10_300).unwrap();
    assert_eq!(q.finish(read, 10_301, true), Outcome::Failed);
}

#[test]
fn only_crc_valid_words_can_be_cropped_to_the_physical_humidity_range() {
    for (word, expected) in [([0, 0, 0x81], 0.), ([0xff, 0xff, 0xac], 100.)] {
        let mut q = enabled(Sensor::IndoorSht45, 0xbeef1234);
        begin(&mut q, &ID);
        let mut data = IN;
        data[3..].copy_from_slice(&word);
        let Event::Sample(s) = finish(&mut q, &data, &ID) else {
            panic!()
        };
        assert!(matches!(s.inputs()[1].raw, Raw::Present(h) if h == expected));
    }
}

#[test]
fn busy_serial_read_or_bad_serial_crc_fails_closed_then_recovers() {
    for index in [2, 5] {
        let mut q = enabled(Sensor::IndoorSht45, 0xbeef1234);
        step(&mut q, 0, Action::Write(0x89), Reply::Ack);
        assert!(matches!(
            step(&mut q, 100, Action::ReadSix, Reply::Fault),
            Event::Rejected(Outcome::Failed)
        ));
        let mut bad = ID;
        bad[index] ^= 1;
        step(&mut q, 5_000_200, Action::Write(0x89), Reply::Ack);
        assert!(matches!(
            step(&mut q, 5_000_300, Action::ReadSix, Reply::Data(&bad)),
            Event::Rejected(Outcome::Failed)
        ));
        step(&mut q, 10_000_400, Action::Write(0x89), Reply::Ack);
        assert!(matches!(
            step(&mut q, 10_000_500, Action::ReadSix, Reply::Data(&ID)),
            Event::Pending
        ));
        assert!(matches!(
            step(&mut q, 10_000_600, Action::Write(0xfd), Reply::Ack),
            Event::Pending
        ));
    }
}
