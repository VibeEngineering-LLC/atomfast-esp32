use atomfast_core::{
    decoder::{Session, CHARACTERISTIC, SERVICE},
    ledger::Arrival,
};
use atomfast_gateway::{
    ble::Receiver,
    config::{self, Selection},
    gatt::{Client, Command, Discovery, Handles, Peer},
    radio_task::*,
};
use std::collections::VecDeque;
const A: Peer = Peer {
    address: [1, 2, 3, 4, 5, 6],
    address_type: 0,
};
const B: Peer = Peer {
    address: [1, 2, 3, 4, 5, 7],
    address_type: 1,
};
const DATA: [u8; 13] = [
    0, 0xee, 0xee, 0xe1, 0x3c, 7, 0x7a, 0xba, 0x3d, 0x26, 0, 0x40, 0x19,
];
enum Input {
    Ack,
    Data,
    End,
    Overflow(bool),
    Fail,
}
struct Mock {
    events: VecDeque<Input>,
    live: Option<(Session, Peer, Client)>,
}
impl Driver for Mock {
    type Error = ();
    fn start(&mut self, rx: &Receiver, s: Session, p: Peer, c: Client) -> Result<(), ()> {
        assert!(rx.owns(s) && c.owns(s, p) && self.live.is_none());
        self.live = Some((s, p, c));
        Ok(())
    }
    fn close(&mut self, _: Session) -> Result<bool, ()> {
        panic!("unexpected close")
    }
    fn poll(&mut self, rx: &mut Receiver) -> Result<Signal, ()> {
        let (s, p, c) = self.live.as_mut().unwrap();
        Ok(match self.events.pop_front().unwrap() {
            Input::Ack => {
                assert_eq!(c.opened(*s, *p, 0), Command::Search(SERVICE));
                let d = Discovery {
                    service: SERVICE,
                    characteristic: CHARACTERISTIC,
                    range: (1, 20),
                    handles: Handles {
                        value: 12,
                        cccd: 15,
                    },
                    supports_notify: true,
                };
                assert_eq!(c.discovered(*s, 0, Some(d)), Command::Register(12));
                assert_eq!(
                    c.registered(*s, 12, true),
                    Command::WriteWithResponse(15, [1, 0])
                );
                assert_eq!(c.written(rx, *s, 0, 15, true, 2), Command::Ready);
                Signal::Subscribed
            }
            Input::Data => {
                let frame = c.capture(*s, 0, *p, 3, 12, &DATA).unwrap();
                Signal::Update(c.dispatch(rx, &frame).unwrap().unwrap())
            }
            Input::End => {
                let t = c.schedule_after_end(rx, *s, c.connection(), 10);
                self.live = None;
                Signal::Released(t)
            }
            Input::Overflow(control_lost) => Signal::Gap {
                callbacks: 2,
                saturated: false,
                control_lost,
            },
            Input::Fail => return Err(()),
        })
    }
}
fn task(events: Vec<Input>) -> Task<Mock> {
    Task::restore(
        Mock {
            events: events.into(),
            live: None,
        },
        Selection {
            revision: 1,
            device: Some(A.device()),
        },
        Some(A),
    )
    .unwrap()
}
use Action::*;
use Input::*;
#[test]
fn retained_until_matching_ack_and_no_stale_display() {
    let mut t = task(vec![Ack, Data, End]);
    let Started(s) = t.poll(0).unwrap() else {
        panic!()
    };
    assert_eq!(t.poll(2), Ok(Subscribed));
    let Persist(p) = t.poll(3).unwrap() else {
        panic!()
    };
    let Record::Update(u) = p.record else {
        panic!()
    };
    let Arrival::Reading(r, None) = u.arrival else {
        panic!()
    };
    assert_eq!((p.session, r.session, r.value.pulses_2s), (s, s, 38));
    assert_eq!(t.fresh(6_000_002), Some(r));
    assert_eq!(t.fresh(6_000_003), None);
    assert!(!t.acknowledge(p.ticket + 1));
    assert_eq!(t.poll(7_000_000), Ok(Persist(p)));
    assert!(t.acknowledge(p.ticket));
    assert!(!t.acknowledge(p.ticket));
    assert_eq!(t.poll(7_000_001), Ok(Released));
    let Started(next) = t.poll(7_000_002).unwrap() else {
        panic!()
    };
    assert_ne!(next.connection, s.connection);
}
#[test]
fn old_retry_cannot_open_new_selection() {
    let mut t = task(vec![End, End]);
    assert!(matches!(t.poll(0), Ok(Started(_))));
    assert_eq!(t.poll(10), Ok(Released));
    assert_eq!(t.poll(600009), Ok(WaitUntil(600010)));
    let w = t.begin(1, Some(B)).unwrap();
    assert_eq!(
        t.finish(w, false),
        Err(Error::Config(config::Error::NotCommitted))
    );
    assert_eq!(t.poll(600009), Ok(WaitUntil(600010)));
    let w = t.begin(1, Some(B)).unwrap();
    t.finish(w, true).unwrap();
    let Started(s) = t.poll(600009).unwrap() else {
        panic!()
    };
    assert_eq!((s.device, s.selection), (B.device(), 2));
    let w = t.begin(2, None).unwrap();
    t.finish(w, true).unwrap();
    assert_eq!(t.poll(600010), Ok(Released));
    assert_eq!(t.poll(600011), Ok(Unselected));
}
#[test]
fn selection_change_preserves_previous_ticket_and_drains() {
    let mut t = task(vec![Ack, Data, End]);
    let Started(s) = t.poll(0).unwrap() else {
        panic!()
    };
    assert_eq!(t.poll(2), Ok(Subscribed));
    let Persist(p) = t.poll(3).unwrap() else {
        panic!()
    };
    let w = t.begin(1, Some(B)).unwrap();
    t.finish(w, true).unwrap();
    assert!(t.fresh(4).is_none());
    assert_eq!(t.poll(4), Ok(Persist(p)));
    assert_eq!(p.session, s);
    assert!(t.acknowledge(p.ticket));
    assert_eq!(t.poll(10), Ok(Released));
    let Started(next) = t.poll(11).unwrap() else {
        panic!()
    };
    assert_eq!(next.device, B.device());
}
#[test]
fn queue_overflow_and_driver_failure_are_explicit() {
    let mut t = task(vec![Overflow(false), Overflow(true)]);
    assert!(matches!(t.poll(0), Ok(Started(_))));
    for control_lost in [false, true] {
        let Persist(p) = t.poll(1).unwrap() else {
            panic!()
        };
        assert_eq!(
            p.record,
            Record::Overflow {
                callbacks: 2,
                saturated: false,
                control_lost
            }
        );
        assert_eq!(t.poll(2), Ok(Persist(p)));
        assert!(t.acknowledge(p.ticket));
    }
    assert_eq!(t.poll(3), Err(Error::Stopped));
    let mut t = task(vec![Fail]);
    assert!(matches!(t.poll(0), Ok(Started(_))));
    assert_eq!(t.poll(1), Err(Error::Driver(())));
    assert_eq!(t.poll(2), Err(Error::Stopped));
}
#[path = "support/flash.rs"]
mod flash;
use atomfast_core::raw::{self, Metadata, Timestamp};
use atomfast_gateway::{
    afm_store::{Store, DESCRIPTOR},
    media::{Media, PAGE},
    raw_writer::{Error as WriteError, Plan, Prepared, Receipt},
};
use flash::{Chip, FMT, ID};
const DEPS: [u8; DESCRIPTOR] = [10; DESCRIPTOR];
fn plan() -> Plan<'static> {
    Plan {
        generation: 1,
        page: 0,
        index: 0,
        displaced: None,
        descriptor: &DEPS,
        meta: Metadata {
            instance: ID,
            dictionary_index: 1,
            stream: 1,
            version: 1,
            seq: 1,
            registration_order: 1,
            boot: 1,
            timestamp: Timestamp::Unknown,
            config_revision: 1,
            valid: true,
            session: 1,
            source_id: 1,
            interval_us: 0,
            sample_flags: 0,
        },
    }
}
fn sample() -> (Task<Mock>, Pending) {
    let mut t = task(vec![Ack, Data, End]);
    assert!(matches!(t.poll(0), Ok(Started(_))));
    assert_eq!(t.poll(2), Ok(Subscribed));
    let Persist(p) = t.poll(3).unwrap() else {
        panic!()
    };
    (t, p)
}
#[test]
fn raw_handoff_survives_io_error_even_after_physical_commit() {
    for cut in 1..=8 {
        for limit in [0, 100, PAGE] {
            let (mut t, p) = sample();
            let op = Prepared::prepare(&t, plan(), |q, r, g| {
                q.meta.source_id == 1 && r.session.device == A.device() && g.is_none()
            })
            .unwrap();
            let mut chip = Chip::default();
            let mut buf = [0; PAGE];
            {
                let mut m = Media::new(&mut chip).unwrap();
                Store::provision(&mut m, FMT, ID, &[0; DESCRIPTOR], &mut buf).unwrap();
            }
            chip.n = 0;
            chip.cut = cut;
            chip.limit = limit;
            {
                let mut m = Media::new(&mut chip).unwrap();
                let mut s = Store::mount(&mut m, FMT, ID, &mut buf, |_| true).unwrap();
                assert!(matches!(
                    op.persist(&mut t, &mut s, &mut buf, |_| true),
                    Err(WriteError::Store(_))
                ));
                assert_eq!(t.poll(4), Ok(Persist(p)));
            }
            let mut m = Media::new(&mut chip).unwrap();
            let mut s = Store::mount(&mut m, FMT, ID, &mut buf, |_| true).unwrap();
            let committed = cut > 4 || cut == 4 && limit == PAGE;
            assert_eq!(s.count(), u16::from(committed));
            let unresolved = matches!((cut, limit), (4, 100) | (7, 100 | PAGE) | (8, 0 | 100));
            assert_eq!(s.uncertain(), unresolved, "cut {cut}, bytes {limit}");
            if s.uncertain() {
                assert!(op.persist(&mut t, &mut s, &mut buf, |_| true).is_err());
                assert_eq!(t.poll(5), Ok(Persist(p)));
                continue;
            }
            let receipt = op
                .persist(&mut t, &mut s, &mut buf, |d| d == &DEPS)
                .unwrap();
            assert_eq!(
                receipt,
                if committed {
                    Receipt::Recovered
                } else {
                    Receipt::Written
                }
            );
            assert_eq!(s.generation(), 3);
            assert_eq!(
                op.persist(&mut t, &mut s, &mut buf, |_| true),
                Err(WriteError::Identity)
            );
            assert_eq!(t.poll(10), Ok(Released));
            let mut s = Store::mount(&mut m, FMT, ID, &mut buf, |d| d == &DEPS).unwrap();
            s.read_page(0, &mut buf).unwrap();
            assert_eq!(FMT.validate(&buf).unwrap().used, 1);
            let saved = raw::decode(&buf[64..256]).unwrap();
            assert_eq!(saved.meta, plan().meta);
            assert_eq!(saved.raw, DATA);
            assert_eq!(saved.mono_us, 3);
        }
    }
}
#[test]
fn matching_ticket_alone_cannot_authorize_a_write() {
    let (mut t, p) = sample();
    assert!(matches!(
        Prepared::prepare(&t, plan(), |_, _, _| false),
        Err(WriteError::Dependencies)
    ));
    let op = Prepared::prepare(&t, plan(), |_, _, _| true).unwrap();
    let mut chip = Chip::default();
    let mut m = Media::new(&mut chip).unwrap();
    let mut buf = [0; PAGE];
    let mut s = Store::provision(&mut m, FMT, ID, &[0; DESCRIPTOR], &mut buf).unwrap();
    assert_eq!(
        op.persist(&mut t, &mut s, &mut buf, |_| false),
        Err(WriteError::Dependencies)
    );
    assert_eq!(s.generation(), 1);
    let mut other = plan();
    other.meta.seq = 2;
    let other = Prepared::prepare(&t, other, |_, _, _| true).unwrap();
    let (mut t2, _) = sample();
    assert_eq!(
        other.persist(&mut t2, &mut s, &mut buf, |_| true),
        Ok(Receipt::Written)
    );
    assert_eq!(
        op.persist(&mut t, &mut s, &mut buf, |_| true),
        Err(WriteError::Conflict)
    );
    assert_eq!(t.poll(4), Ok(Persist(p)));
}
#[test]
fn replacement_requires_the_eviction_image_and_current_generation() {
    let mut chip = Chip::default();
    let mut m = Media::new(&mut chip).unwrap();
    let mut buf = [0; PAGE];
    let mut s = Store::provision(&mut m, FMT, ID, &[0; DESCRIPTOR], &mut buf).unwrap();
    let (mut t, _) = sample();
    Prepared::prepare(&t, plan(), |_, _, _| true)
        .unwrap()
        .persist(&mut t, &mut s, &mut buf, |_| true)
        .unwrap();
    let old: [u8; 192] = buf[64..256].try_into().unwrap();
    let mut wrong = old;
    wrong[40] ^= 1;
    let (mut t, p) = sample();
    for (before, valid) in [(&wrong, false), (&old, true)] {
        let mut next = Plan {
            generation: 3,
            displaced: Some(before),
            descriptor: &[12; DESCRIPTOR],
            ..plan()
        };
        next.meta.seq = 2;
        next.meta.registration_order = 2;
        next.meta.boot = 2;
        let op = Prepared::prepare(&t, next, |_, _, _| true).unwrap();
        let result = op.persist(&mut t, &mut s, &mut buf, |_| true);
        if !valid {
            assert_eq!(result, Err(WriteError::Conflict));
            assert_eq!(s.generation(), 3);
            assert_eq!(t.poll(4), Ok(Persist(p)));
        } else {
            assert_eq!(result, Ok(Receipt::Written));
            assert_eq!(s.generation(), 5);
            assert_eq!(raw::decode(&buf[64..256]).unwrap().meta.seq, 2);
        }
    }
}

#[test]
fn indexed_handoff_reconciles_data_and_status_after_interrupted_root() {
    use atomfast_gateway::{
        afm_store::status::{self, Binding, State, Status},
        placement::{Directory, PageSummary, Reason, PAGES},
    };
    let binding = Binding {
        target: [2; 24],
        database_generation: 1,
        revision: 1,
        medium: [3; 16],
    };
    let targets = [97_965, 0, 0];
    for (cut, limit) in [(5, 100), (8, PAGE), (8, 100), (12, PAGE)] {
        let (mut task, pending) = sample();
        let mut chip = Chip {
            cut: cut + 2,
            limit,
            ..Chip::default()
        };
        let mut pages = vec![PageSummary::default(); PAGES];
        let mut buf = [0; PAGE];
        let mut statuses = [0; PAGE];
        let mut d = [0; DESCRIPTOR];
        assert!(status::initialize(&mut d, binding));
        assert!(atomfast_gateway::registration::initialize(&mut d, ID));
        let mut media = Media::new(&mut chip).unwrap();
        let mut store = Store::provision(&mut media, FMT, ID, &d, &mut buf).unwrap();
        let boot =
            atomfast_gateway::registration::Boot::begin(&mut store, 1, &mut d, &mut buf).unwrap();
        let mut dir = Directory::start(&store, binding, &mut pages).unwrap();
        assert!(dir
            .reserve_raw(&mut store, targets, &mut d, &mut statuses, &mut buf)
            .is_err());
        while !dir
            .rebuild(&mut store, &mut d, &mut statuses, &mut buf)
            .unwrap()
        {}
        let place = dir
            .reserve_raw(&mut store, targets, &mut d, &mut statuses, &mut buf)
            .unwrap();
        assert_eq!(place.choice().reason, Reason::Free);
        assert_eq!((place.choice().page, place.choice().index), (0, 0));
        let write = place
            .prepare_raw(
                &mut store,
                &task,
                &boot,
                atomfast_gateway::registration::Raw {
                    dictionary_index: 1,
                    source_id: 1,
                    config_revision: 1,
                    timestamp: Timestamp::Unknown,
                    interval_us: 0,
                    sample_flags: 0,
                    valid: true,
                },
                &mut d,
                &mut buf,
                |_, old, why| old.is_none() && why == Reason::Free,
                |q, r, g| q.meta.source_id == 1 && r.session.device == A.device() && g.is_none(),
            )
            .unwrap();
        assert!(matches!(
            write.persist(&mut dir, &mut task, &mut store, &mut buf, |_| true),
            Err(WriteError::Store(_))
        ));
        assert_eq!(task.poll(4), Ok(Persist(pending)));
        let mut store = Store::mount(&mut media, FMT, ID, &mut buf, |_| true).unwrap();
        if cut == 8 && limit == 100 {
            assert!(store.uncertain());
            assert!(write
                .persist(&mut dir, &mut task, &mut store, &mut buf, |_| true)
                .is_err());
            assert_eq!(task.poll(5), Ok(Persist(pending)));
            continue;
        }
        let receipt = write
            .persist(&mut dir, &mut task, &mut store, &mut buf, |d| {
                &d[..4] == b"M1ST"
            })
            .unwrap();
        assert_eq!(
            receipt,
            if cut == 5 {
                Receipt::Written
            } else {
                Receipt::Recovered
            }
        );
        assert!(write
            .persist(&mut dir, &mut task, &mut store, &mut buf, |_| true)
            .is_err());
        assert_eq!(store.generation(), 4);
        let root = store.active_descriptor(&mut buf).unwrap();
        assert_eq!(atomfast_gateway::registration::last(root, ID, 1), Some(1));
        assert_eq!(
            atomfast_gateway::registration::read(root, ID)
                .unwrap()
                .order,
            1
        );
        assert_eq!(
            store.status(binding, 0, false, &mut d, &mut buf).unwrap(),
            Status {
                state: State::Ready,
                internal: true,
                card: false,
                correction: false
            }
        );
        store.read_page(0, &mut buf).unwrap();
        assert_eq!(FMT.validate(&buf).unwrap().used, 1);
        assert_eq!(raw::decode(&buf[64..256]).unwrap().raw, DATA);
        let next = dir
            .reserve_raw(&mut store, targets, &mut d, &mut statuses, &mut buf)
            .unwrap();
        assert_eq!((next.choice().page, next.choice().index), (0, 1));
        let mut new_dir = Directory::start(&store, binding, &mut pages).unwrap();
        while !new_dir
            .rebuild(&mut store, &mut d, &mut statuses, &mut buf)
            .unwrap()
        {}
        assert_eq!(
            new_dir
                .reserve_raw(&mut store, targets, &mut d, &mut statuses, &mut buf)
                .unwrap()
                .choice(),
            next.choice()
        );
    }
}
