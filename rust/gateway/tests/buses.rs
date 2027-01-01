use atomfast_gateway::poll::{
    bmp580, scd43, sht45, Binding, Bus, Outcome, Queue,
    Sensor::{self, *},
};

const PERIOD: u64 = 5_000_000;

fn binding(sensor: Sensor) -> Binding {
    Binding {
        sensor,
        identity: 0xbeef_1234,
        period_us: u32::try_from(PERIOD).unwrap().try_into().unwrap(),
    }
}

fn enable(q: &mut Queue, b: Binding, revision: u64, now: u64) {
    assert!(match b.sensor {
        Scd43 => q.enable_scd43(b, revision, now, 1000.try_into().unwrap()),
        Bmp580 => q.enable_bmp580(b, revision, now, 0x47, 0x50),
        _ => q.enable_sht45(b, revision, now),
    });
}

#[test]
fn stalled_external_transfer_does_not_block_indoor_measurement() {
    let mut outside = Queue::new(Bus::External);
    let mut inside = Queue::new(Bus::Internal);
    enable(&mut outside, binding(Bmp580), 1, 0);
    enable(&mut inside, binding(Scd43), 1, 0);
    let blocked = outside.start(0).unwrap();
    let co2 = inside.start(0).unwrap();
    assert!(outside.bmp580_action(blocked).is_some());
    assert!(inside.scd43_action(co2).is_some());
    assert!(inside.bmp580_action(blocked).is_none());
    assert!(outside.scd43_action(co2).is_none());
    enable(&mut outside, binding(OutdoorSht45), 1, 0);
    enable(&mut inside, binding(IndoorSht45), 1, 0);
    assert!(matches!(
        inside.scd43_finish(co2, 100, scd43::Reply::Ack),
        scd43::Event::Pending
    ));
    // While SCD43 waits, the adjacent slot can begin its conversion.
    let id = [0xbe, 0xef, 0x92, 0x12, 0x34, 0x37];
    for (at, reply) in [
        (100, sht45::Reply::Ack),
        (200, sht45::Reply::Data(&id)),
        (300, sht45::Reply::Ack),
    ] {
        let r = inside.start(at).unwrap();
        assert_eq!(r.binding.sensor, IndoorSht45);
        assert!(inside.scd43_action(r).is_none());
        assert!(matches!(
            inside.sht45_finish(r, at + 100, reply),
            sht45::Event::Pending
        ));
    }
    let model = inside.start(1100).unwrap();
    assert_eq!(model.binding.sensor, Scd43);
    assert!(matches!(
        inside.scd43_finish(model, 1200, scd43::Reply::Fault),
        scd43::Event::Rejected(Outcome::Failed)
    ));
    assert!(inside.start(10_399).is_none());
    for (at, reply) in [
        (
            10_400,
            sht45::Reply::Data(&[0x66, 0x66, 0x93, 0x99, 0x99, 0xbe]),
        ),
        (10_500, sht45::Reply::Ack),
    ] {
        let r = inside.start(at).unwrap();
        assert!(matches!(
            inside.sht45_finish(r, at + 100, reply),
            sht45::Event::Pending
        ));
    }
    let confirm = inside.start(10_600).unwrap();
    assert!(matches!(
        inside.sht45_finish(confirm, 10_700, sht45::Reply::Data(&id)),
        sht45::Event::Sample(_)
    ));
    assert!(outside.start(Queue::TRANSFER_US).is_none());
    let timeout = Queue::TRANSFER_US + 1;
    assert_eq!(outside.expire(timeout), Outcome::Timeout);
    let neighbor = outside.start(timeout).unwrap();
    assert_eq!(neighbor.binding.sensor, OutdoorSht45);
    assert!(matches!(
        outside.bmp580_finish(
            blocked,
            timeout,
            Some(0xbeef_1234),
            bmp580::Reply::Data(&[0x50])
        ),
        bmp580::Event::Rejected(Outcome::Obsolete)
    ));
    assert!(outside.sht45_action(neighbor).is_some());
    assert_eq!(inside.stale(Scd43, 2 * PERIOD), Some(true));
    assert_eq!(inside.stale(IndoorSht45, 2 * PERIOD), Some(false));
    assert_eq!(inside.stale(IndoorSht45, 2 * PERIOD + 10_700), Some(true));
    assert_eq!(outside.stale(Bmp580, 2 * PERIOD), Some(true));
}

#[test]
fn rebind_revokes_old_action_and_completion_without_consuming_new_request() {
    for sensor in [Scd43, Bmp580] {
        let mut q = Queue::new(sensor.bus());
        let b = binding(sensor);
        enable(&mut q, b, 1, 0);
        let old = q.start(0).unwrap();
        let replacement = Binding {
            identity: b.identity + 1,
            ..b
        };
        enable(&mut q, replacement, 2, 100);
        assert!(q.scd43_action(old).is_none());
        assert!(q.bmp580_action(old).is_none());
        assert_eq!(q.finish(old, 101, true), Outcome::Obsolete);
        let current = q.start(101).unwrap();
        assert_eq!(current.binding, replacement);
        assert_eq!(current.revision, 2);
        if sensor == Scd43 {
            assert!(matches!(
                q.scd43_finish(old, 102, scd43::Reply::Ack),
                scd43::Event::Rejected(Outcome::Obsolete)
            ));
            assert!(q.scd43_action(current).is_some());
        } else {
            assert!(matches!(
                q.bmp580_finish(old, 102, Some(0xbeef_1234), bmp580::Reply::Data(&[0x50])),
                bmp580::Event::Rejected(Outcome::Obsolete)
            ));
            assert!(q.bmp580_action(current).is_some());
        }
        assert_eq!(q.finish(current, 103, true), Outcome::Failed);
        assert_eq!(q.stale(sensor, 100 + 2 * PERIOD), Some(true));
        assert!(q.configure(sensor, 3, None, 101 + 2 * PERIOD));
        assert_eq!(q.stale(sensor, 101 + 2 * PERIOD), None);
        assert!(!q.enabled());
    }
}

#[test]
fn switching_to_an_external_validator_clears_the_previous_driver() {
    for sensor in [Scd43, Bmp580] {
        let mut q = Queue::new(sensor.bus());
        let b = binding(sensor);
        enable(&mut q, b, 1, 0);
        assert!(q.configure(sensor, 2, Some(b), 1));
        let r = q.start(1).unwrap();
        assert!(q.scd43_action(r).is_none());
        assert!(q.bmp580_action(r).is_none());
        assert_eq!(q.finish(r, 2, true), Outcome::Accepted);
    }
}
