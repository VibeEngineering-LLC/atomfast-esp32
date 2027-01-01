use atomfast_gateway::poll::{
    bmp580, scd43, sht45,
    turn::{Action, Adapter, Buses, Event, Reply},
    Binding, Bus, Outcome, Queue, Request,
    Sensor::{self, *},
};
use core::task::Poll;

fn binding(sensor: Sensor) -> Binding {
    Binding {
        sensor,
        identity: match sensor {
            Scd43 => 0xf896_9f07_3bbe,
            Bmp580 => 42,
            _ => 0xbeef_1234,
        },
        period_us: 5_000_000.try_into().unwrap(),
    }
}

#[derive(Default)]
struct Fake {
    active: [Option<(Request, u8, Action)>; 2],
    answers: [Option<Reply<'static>>; 2],
    refuse: bool,
    calls: usize,
    cancelled: Vec<Request>,
}

fn slot(r: Request) -> usize {
    usize::from(r.binding.sensor.bus() == Bus::External)
}

impl Adapter for Fake {
    fn start(&mut self, r: Request, address: u8, action: Action) -> bool {
        self.calls += 1;
        if self.refuse {
            return false;
        }
        assert!(self.active[slot(r)].replace((r, address, action)).is_none());
        true
    }
    fn poll(&mut self, r: Request) -> Poll<Reply<'_>> {
        self.calls += 1;
        let i = slot(r);
        assert_eq!(self.active[i].unwrap().0, r);
        let Some(reply) = self.answers[i].take() else {
            return Poll::Pending;
        };
        self.active[i] = None;
        Poll::Ready(reply)
    }
    fn cancel(&mut self, r: Request) {
        self.calls += 1;
        assert_eq!(self.active[slot(r)].take().unwrap().0, r);
        self.cancelled.push(r);
    }
}

#[test]
fn disabled_and_revoked_slots_are_quiet() {
    let (mut b, mut io) = (Buses::new(), Fake::default());
    assert!(matches!(b.tick(0, &mut io), [None, None]));
    assert!(!b.enable_sht45(binding(Scd43), 1, 0, &mut io));
    assert!(!b.enable_bmp580(binding(Bmp580), 1, 0, 0, 0, &mut io));
    assert_eq!(io.calls, 0);
    assert!(b.enable_sht45(binding(OutdoorSht45), 1, 0, &mut io));
    b.tick(1, &mut io);
    let old = io.active[1].unwrap().0;
    assert!(!b.disable(OutdoorSht45, 1, 2, &mut io));
    assert!(b.enable_bmp580(binding(Bmp580), 1, 2, 0x47, 0x50, &mut io));
    assert!(b.disable(Bmp580, 2, 2, &mut io));
    assert_eq!(io.calls, 1);
    assert!(b.disable(OutdoorSht45, 2, 2, &mut io));
    assert_eq!(io.cancelled, [old]);
    assert!(!b.enable_sht45(binding(OutdoorSht45), 1, 3, &mut io));
    b.tick(100_000, &mut io);
    assert_eq!(io.calls, 2);
}

#[test]
fn old_completion_cannot_ack_a_replacement() {
    let (mut b, mut io) = (Buses::new(), Fake::default());
    assert!(b.enable_sht45(binding(IndoorSht45), 1, 0, &mut io));
    b.tick(1, &mut io);
    let old = io.active[0].unwrap().0;
    let mut next = binding(IndoorSht45);
    next.identity += 1;
    assert!(b.enable_sht45(next, 2, 2, &mut io));
    assert_eq!(io.cancelled, [old]);
    b.tick(3, &mut io);
    io.answers[0] = Some(Reply::Ack(old, None));
    assert!(
        matches!(b.tick(4,&mut io),[Some(Event::Rejected(r,Outcome::Failed)),None] if r.binding==next)
    );
}

#[test]
fn transfer_deadlines_and_refusal_are_independent() {
    let (mut b, mut io) = (Buses::new(), Fake::default());
    for s in [IndoorSht45, OutdoorSht45] {
        assert!(b.enable_sht45(binding(s), 1, 0, &mut io));
    }
    b.tick(0, &mut io);
    let a = io.active[0].unwrap().0;
    let z = io.active[1].unwrap().0;
    io.answers[0] = Some(Reply::Ack(a, None));
    assert!(matches!(b.tick(Queue::TRANSFER_US, &mut io), [None, None]));
    assert!(
        matches!(b.tick(Queue::TRANSFER_US+1,&mut io),[None,Some(Event::Rejected(r,Outcome::Timeout))] if r==z)
    );
    assert_eq!(io.cancelled, [z]);
    assert_eq!(
        io.active[0].unwrap().2,
        Action::Sht45(sht45::Action::ReadSix)
    );
    io.answers[0] = Some(Reply::Fault);
    assert!(matches!(
        b.tick(50_002, &mut io),
        [Some(Event::Rejected(_, Outcome::Failed)), None]
    ));
    io.refuse = true;
    assert!(matches!(
        b.tick(5_050_002, &mut io),
        [
            Some(Event::Rejected(_, Outcome::Failed)),
            Some(Event::Rejected(_, Outcome::Failed))
        ]
    ));
    assert_eq!(io.cancelled, [z]);
}

#[test]
fn two_sht45_samples_preserve_the_original_read_time() {
    let (mut b, mut io) = (Buses::new(), Fake::default());
    for s in [IndoorSht45, OutdoorSht45] {
        assert!(b.enable_sht45(binding(s), 1, 0, &mut io));
    }
    use sht45::Action::*;
    let id = &[0xbe, 0xef, 0x92, 0x12, 0x34, 0x37][..];
    for (now, action, data) in [
        (0, Write(0x89), None),
        (2, ReadSix, Some(id)),
        (4, Write(0xfd), None),
        (10005, ReadSix, Some(&[0x66, 0x66, 0x93, 0x99, 0x99, 0xbe])),
        (10007, Write(0x89), None),
        (10009, ReadSix, Some(id)),
    ] {
        if now == 10005 {
            b.tick(now - 1, &mut io);
            assert_eq!(io.active, [None, None]);
        }
        b.tick(now, &mut io);
        for i in 0..2 {
            let (r, addr, op) = io.active[i].unwrap();
            assert_eq!((addr, op), (0x44, Action::Sht45(action)));
            io.answers[i] = Some(match data {
                None => Reply::Ack(r, None),
                Some(d) => Reply::Data(r, None, d),
            });
        }
        let events = b.tick(now + 1, &mut io);
        if now == 10009 {
            let [Some(Event::Sht45(a)), Some(Event::Sht45(z))] = events else {
                panic!()
            };
            assert_eq!(
                (a.binding, z.binding),
                (binding(IndoorSht45), binding(OutdoorSht45))
            );
            assert_eq!((a.read_us, z.read_us), (10006, 10006));
        } else {
            assert!(matches!(events, [None, None]));
        }
    }
}

#[test]
fn bmp_family_id_alone_never_confirms_the_instance() {
    for observed in [None, Some(41)] {
        let (mut b, mut io) = (Buses::new(), Fake::default());
        assert!(b.enable_bmp580(binding(Bmp580), 1, 0, 0x47, 0x50, &mut io));
        b.tick(0, &mut io);
        let r = io.active[1].unwrap().0;
        io.answers[1] = Some(Reply::Data(r, observed, &[0x50]));
        assert!(matches!(
            b.tick(1, &mut io),
            [None, Some(Event::Rejected(_, Outcome::Failed))]
        ));
    }
}

#[test]
fn bmp_uses_combined_reads_and_waits_for_conversion() {
    use bmp580::Action::*;
    let (mut b, mut io) = (Buses::new(), Fake::default());
    assert!(b.enable_bmp580(binding(Bmp580), 1, 0, 0x47, 0x50, &mut io));
    for (at, op, data) in [
        (0, Read(1, 1), Some(&[0x50][..])),
        (2, Read(0x28, 1), Some(&[2])),
        (4, Read(0x36, 2), Some(&[0x40, 0xf0])),
        (6, Read(0x15, 1), Some(&[1])),
        (8, Read(0x27, 1), Some(&[0])),
        (10, Write(0x37, 0xf2), None),
        (50011, Read(0x27, 1), Some(&[1])),
        (50013, Read(0x1d, 6), Some(&[0, 0, 0, 0, 0, 96])),
    ] {
        if at == 50011 {
            b.tick(at - 1, &mut io);
            assert_eq!(io.active, [None, None]);
        }
        b.tick(at, &mut io);
        let (r, address, action) = io.active[1].unwrap();
        assert_eq!((address, action), (0x47, Action::Bmp580(op)));
        io.answers[1] = Some(match data {
            None => Reply::Ack(r, Some(42)),
            Some(bytes) => Reply::Data(r, Some(42), bytes),
        });
        let events = b.tick(at + 1, &mut io);
        if at == 50013 {
            assert!(
                matches!(events,[None,Some(Event::Bmp580(sample))] if sample.read_us==50014 && sample.binding==binding(Bmp580))
            );
        } else {
            assert!(matches!(events, [None, None]));
        }
    }
}

#[test]
fn scd_waits_for_warmup_and_returns_only_verified_sample() {
    use scd43::Action::*;
    let (mut b, mut io) = (Buses::new(), Fake::default());
    assert!(b.enable_scd43(binding(Scd43), 1, 0, 1000.try_into().unwrap(), &mut io));
    for (at, op, data) in [
        (0, Write([0x20, 0x2f]), None),
        (1001, ReadThree, Some(&[0x54, 0x41, 0xe9][..])),
        (1003, Write([0x36, 0x82]), None),
        (
            2004,
            ReadNine,
            Some(&[0xf8, 0x96, 0x31, 0x9f, 7, 0xc2, 0x3b, 0xbe, 0x89]),
        ),
        (2006, Write([0x21, 0xb1]), None),
        (5003007, Write([0xe4, 0xb8]), None),
        (5004008, ReadThree, Some(&[0, 1, 0xb0])),
        (5004010, Write([0xec, 5]), None),
        (
            5005011,
            ReadNine,
            Some(&[1, 0xf4, 0x33, 0x66, 0x67, 0xa2, 0x5e, 0xb9, 0x3c]),
        ),
    ] {
        if at == 5003007 {
            b.tick(at - 1, &mut io);
            assert_eq!(io.active, [None, None]);
        }
        b.tick(at, &mut io);
        let (r, address, action) = io.active[0].unwrap();
        assert_eq!((address, action), (0x62, Action::Scd43(op)));
        io.answers[0] = Some(match data {
            None => Reply::Ack(r, None),
            Some(bytes) => Reply::Data(r, None, bytes),
        });
        let events = b.tick(at + 1, &mut io);
        if at == 5005011 {
            assert!(
                matches!(events,[Some(Event::Scd43(sample)),None] if sample.read_us==5005012 && sample.binding==binding(Scd43))
            );
        } else {
            assert!(matches!(events, [None, None]));
        }
    }
}
