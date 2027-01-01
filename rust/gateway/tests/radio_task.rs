use atomfast_core::{
    decoder::{Session, CHARACTERISTIC, SERVICE},
    ledger::Arrival,
};
use atomfast_gateway::supervisor::Dispatch;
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
    Late(u64),
    Tick(u64),
    IdleDriver,
    BusyDriver,
    Reack,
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
    fn recover(&mut self, session: Session) -> Dispatch {
        let (s, p, c) = self.live.as_ref().unwrap();
        assert_eq!(*s, session);
        assert!(c.owns(session, *p) && c.connection().is_some());
        Dispatch::Submitted
    }
    fn close(&mut self, _: Session) -> Result<bool, ()> {
        panic!("unexpected close")
    }
    fn poll(&mut self, rx: &mut Receiver) -> Result<Signal, ()> {
        let (s, p, c) = self.live.as_mut().unwrap();
        Ok(match self.events.pop_front().unwrap() {
            Input::BusyDriver => Signal::Busy,
            Input::IdleDriver => Signal::Idle,
            a @ (Input::Ack | Input::Reack) => {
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
                assert_eq!(
                    c.written(
                        rx,
                        *s,
                        0,
                        15,
                        true,
                        if matches!(a, Input::Reack) {
                            600_011
                        } else {
                            2
                        }
                    ),
                    Command::Ready
                );
                Signal::Subscribed
            }
            Input::Tick(at) => Signal::Update(rx.tick(at).unwrap(), at),
            Input::Late(at) => {
                let frame = c.capture(*s, 0, *p, at, 12, &DATA).unwrap();
                Signal::Update(c.dispatch(rx, &frame).unwrap().unwrap(), at)
            }
            Input::Data => {
                let frame = c.capture(*s, 0, *p, 3, 12, &DATA).unwrap();
                Signal::Update(c.dispatch(rx, &frame).unwrap().unwrap(), frame.at_us)
            }
            Input::End => {
                let t = c.schedule_after_end(rx, *s, c.connection(), 10);
                self.live = None;
                Signal::Released(t)
            }
            Input::Overflow(control_lost) => Signal::Gap {
                at_us: 4,
                callbacks: 2,
                saturated: false,
                control_lost,
            },
            Input::Fail => return Err(()),
        })
    }
}
fn task(events: Vec<Input>) -> Task<Mock> {
    task_for(events, A)
}
fn task_for(events: Vec<Input>, peer: Peer) -> Task<Mock> {
    Task::restore(
        Mock {
            events: events.into(),
            live: None,
        },
        Selection {
            revision: 1,
            device: Some(peer.device()),
        },
        Some(peer),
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
    let Persist(timer) = t.poll(7_000_002).unwrap() else {
        panic!()
    };
    assert_eq!(timer.at_us, 7_000_002);
    assert!(
        matches!(timer.record,Record::Update(atomfast_core::ledger::Update{arrival:Arrival::Timer,gap_after:Some(last)}) if last==r)
    );
    assert!(t.acknowledge(timer.ticket));
    let Started(next) = t.poll(7_000_003).unwrap() else {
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
            cut: cut + 4,
            limit,
            ..Chip::default()
        };
        let mut pages = vec![PageSummary::default(); PAGES];
        let mut buf = [0; PAGE];
        let mut statuses = [0; PAGE];
        let mut d = [0; DESCRIPTOR];
        assert!(status::initialize(&mut d, binding));
        assert!(atomfast_gateway::registration::initialize(&mut d, ID));
        assert!(atomfast_gateway::catalog::initialize(&mut d));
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
                    dictionary_revision: 0x100000001,
                    source_revision: 7,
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
                correction: true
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

#[test]
fn cold_recovery_has_no_volatile_ticket_or_previous_operation() {
    for (cut, limit, committed) in [
        (7, 100, false),
        (10, PAGE, true),
        (11, 100, true),
        (14, PAGE, true),
    ] {
        cold_cycle(cut, limit, committed, false)
    }
}

#[test]
fn durable_clock_survives_cuts_and_refuses_wrong_boot_or_overflow() {
    cold_cycle(10, PAGE, true, true)
}

fn cold_cycle(cut: usize, limit: usize, committed: bool, test_clock: bool) {
    use atomfast_gateway::{
        afm_store::status::{self, Binding},
        cold::Journal,
        placement::{PageSummary, Reason, PAGES},
        registration::{self, Raw},
    };
    let binding = Binding {
        target: [2; 24],
        database_generation: 1,
        revision: 1,
        medium: [3; 16],
    };
    let targets = [97965, 0, 0];
    // 2 provisioning writes, 2 boot writes, 2 status shadow writes, plus 2 dictionary writes added to cut below,
    // 2 page writes, 2 switch writes, 2 copy-back, 2 final root writes.
    {
        let mut chip = Chip {
            cut: cut + 2,
            limit,
            ..Chip::default()
        };
        let mut init = [0; DESCRIPTOR];
        assert!(status::initialize(&mut init, binding));
        assert!(registration::initialize(&mut init, ID));
        assert!(atomfast_gateway::catalog::initialize(&mut init));
        Store::provision(
            &mut Media::new(&mut chip).unwrap(),
            FMT,
            ID,
            &init,
            &mut [0; PAGE],
        )
        .unwrap();
        for cycle in 1..=3 {
            let mut media = Media::new(&mut chip).unwrap();
            let mut pages = vec![PageSummary::default(); PAGES];
            let mut d = [0; DESCRIPTOR];
            let mut statuses = [0; PAGE];
            let mut buf = [0; PAGE];
            if cycle == 2 && committed {
                let mut checked = 0;
                assert!(Journal::open(
                    &mut media,
                    FMT,
                    ID,
                    binding,
                    &mut pages,
                    &mut d,
                    &mut statuses,
                    &mut buf,
                    |_| true,
                    |_| {
                        checked += 1;
                        false
                    }
                )
                .is_err());
                assert_eq!(checked, 1);
                let before = Store::mount(&mut media, FMT, ID, &mut buf, |_| true).unwrap();
                assert_eq!(before.generation(), if cut == 14 { 4 } else { 3 });
                assert_eq!(before.staged(), cut != 14);
            }
            let mut seen = Vec::new();
            let mut journal = Journal::open(
                &mut media,
                FMT,
                ID,
                binding,
                &mut pages,
                &mut d,
                &mut statuses,
                &mut buf,
                |root| &root[..4] == b"M1ST",
                |body| {
                    let r = raw::decode(body).unwrap();
                    assert_eq!(r.raw, DATA);
                    seen.push(r.meta);
                    true
                },
            )
            .unwrap();
            assert_eq!(journal.boot(), cycle);
            let retained = cycle > 1 && committed;
            assert_eq!(seen.len(), usize::from(retained));
            if retained {
                assert_eq!(seen[0], plan().meta);
            }
            let place = journal
                .reserve_raw(targets, &mut d, &mut statuses, &mut buf)
                .unwrap();
            assert_eq!(place.choice().index, usize::from(retained));
            if cycle == 2 {
                continue;
            }
            let peer = if cycle == 1 { A } else { B };
            let mut task = task_for(vec![Ack, Data, End], peer);
            assert!(matches!(task.poll(0), Ok(Started(_))));
            assert_eq!(task.poll(2), Ok(Subscribed));
            let Persist(pending) = task.poll(3).unwrap() else {
                panic!()
            };
            let expected = 1 + u64::from(retained);
            // F1 allocates a separate series for B when A survived the cut.
            // M1 still numbers both packets in stream 1.
            let (stream, seq) = if cfg!(feature = "f1-local") && retained {
                (0x8000_0002, 1)
            } else {
                (1, expected)
            };
            let result = journal.append_raw(
                &place,
                &mut task,
                Raw {
                    dictionary_revision: 0x100000000 + cycle,
                    source_revision: 7,
                    source_id: cycle,
                    config_revision: 1,
                    timestamp: Timestamp::Unknown,
                    interval_us: 0,
                    sample_flags: 0,
                    valid: true,
                },
                &mut d,
                &mut buf,
                |_, old, why| old.is_none() && why == Reason::Free,
                |q, r, g| {
                    assert_eq!(
                        (
                            q.meta.stream,
                            q.meta.seq,
                            q.meta.registration_order,
                            q.meta.session,
                            q.meta.boot
                        ),
                        // Reconciliation registers a single open coverage event
                        // after the retained raw row and before the new packet.
                        (stream, seq, expected + u64::from(retained), expected, cycle)
                    );
                    r.session.device == peer.device() && g.is_none()
                },
                |root| {
                    registration::last(root, ID, stream) == Some(seq)
                        && registration::last(root, ID, 1)
                            == Some(if stream == 1 { expected } else { 1 })
                },
            );
            if cycle == 1 {
                assert!(result.is_err());
                assert_eq!(task.poll(4), Ok(Persist(pending)));
            } else {
                assert_eq!(result.unwrap(), Receipt::Written);
                let mut mounted = Store::mount(&mut media, FMT, ID, &mut buf, |_| true).unwrap();
                if retained {
                    let old = mounted.source(1, &mut buf).unwrap();
                    assert_eq!(
                        (old.device, old.dictionary_revision, old.source_revision),
                        (A.device(), 0x100000001, 7)
                    );
                }
                mounted.read_page(0, &mut buf).unwrap();
                let offset = 64 + 192 * usize::from(retained);
                let written = raw::decode(&buf[offset..offset + 192]).unwrap();
                assert_eq!(
                    (
                        written.meta.stream,
                        written.meta.seq,
                        written.meta.dictionary_index
                    ),
                    (stream, seq, expected as u32)
                );
                let current = mounted.source(expected as u32, &mut buf).unwrap();
                assert_eq!(
                    (
                        current.device,
                        current.dictionary_revision,
                        current.source_revision
                    ),
                    (B.device(), 0x100000003, 7)
                );
                let writes = mounted.generation();
                assert_eq!(
                    mounted
                        .stage_source(writes, current, &mut d, &mut buf)
                        .unwrap(),
                    expected as u32
                );
                assert!(mounted
                    .stage_source(
                        writes,
                        atomfast_gateway::catalog::Source {
                            device: A.device(),
                            ..current
                        },
                        &mut d,
                        &mut buf
                    )
                    .is_err());
                if test_clock {
                    assert!(retained);
                    check_clock(&chip);
                }
            }
        }
    }
}

fn check_clock(chip: &Chip) {
    use atomfast_core::time::{Anchor, Mark, Segment};
    use atomfast_gateway::{
        afm_store::clock_store::Evidence,
        clock::{Binding, Boundary, Origin, Quality},
    };
    let boundary = Boundary::boot(ID, 1);
    let evidence = Evidence {
        source_index: 1,
        binding: Binding {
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
    let mut d = [0; DESCRIPTOR];
    let mut buf = [0; PAGE];
    for cut in [1, 2, 3, 4, 0] {
        let mut copy = chip.clone();
        let mut media = Media::new(&mut copy).unwrap();
        let mut store = Store::mount(&mut media, FMT, ID, &mut buf, |_| true).unwrap();
        if store.staged() {
            store.restore(&mut buf).unwrap()
        }
        let g = store.generation();
        copy.cut = copy.n + cut;
        copy.limit = if cut == 4 { PAGE } else { 128 };
        let mut media = Media::new(&mut copy).unwrap();
        let mut store = Store::mount(&mut media, FMT, ID, &mut buf, |_| true).unwrap();
        assert!(store
            .save_clock(g, evidence, (boundary, 99), &mut d, &mut buf)
            .is_err());
        let saved = store.save_clock(g, evidence, (boundary, 100), &mut d, &mut buf);
        assert_eq!(saved.is_ok(), cut == 0);
        let mut media = Media::new(&mut copy).unwrap();
        let mut store = Store::mount(&mut media, FMT, ID, &mut buf, |_| true).unwrap();
        let entry = store.clock_evidence(65, &mut d, &mut buf);
        if (1..=3).contains(&cut) {
            assert!(entry.is_err());
            continue;
        }
        assert_eq!(entry.unwrap(), evidence);
        assert_eq!(
            store
                .save_clock(g + 1, evidence, (boundary, 100), &mut d, &mut buf)
                .unwrap(),
            65
        );
        assert_eq!(store.generation(), g + 1);
        store.read_page(0, &mut buf).unwrap();
        let body: atomfast_core::afm::Slot = buf[64..256].try_into().unwrap();
        let mono = atomfast_core::raw::decode(&body).unwrap().mono_us as i64;
        let time = store.project_time(65, &body, &mut d, &mut buf).unwrap();
        assert_eq!(time.utc_us, mono - 150);
        assert_eq!((time.lower_us, time.upper_us), (mono - 153, mono - 147));
        let mut foreign = body;
        foreign[56..64].copy_from_slice(&3u64.to_le_bytes());
        assert!(store.project_time(65, &foreign, &mut d, &mut buf).is_err());
        let mut other = evidence;
        other.binding.anchor.utc_us += 1;
        assert!(store
            .save_clock(g + 1, other, (boundary, 100), &mut d, &mut buf)
            .is_err());

        if cut == 0 {
            let single = copy.clone();
            check_automatic(&single, &body, time.utc_us);
            let mut media = Media::new(&mut copy).unwrap();
            let mut store = Store::mount(&mut media, FMT, ID, &mut buf, |_| true).unwrap();
            let mut last = evidence;
            for i in 1..32u32 {
                last.binding.dictionary_revision += 1;
                last.binding.anchor.id += 1;
                assert_eq!(
                    store
                        .save_clock(store.generation(), last, (boundary, 100), &mut d, &mut buf)
                        .unwrap(),
                    65 + i
                );
            }
            let full = store.generation();
            let mut extra = last;
            extra.binding.anchor.id += 1;
            extra.binding.dictionary_revision += 1;
            assert!(matches!(
                store.save_clock(full, extra, (boundary, 100), &mut d, &mut buf),
                Err(atomfast_gateway::afm_store::Error::Exhausted)
            ));
            assert_eq!(store.generation(), full);
            assert_eq!(
                store.clock_evidence(65, &mut d, &mut buf).unwrap(),
                evidence
            );
            assert_eq!(store.clock_evidence(96, &mut d, &mut buf).unwrap(), last);
            check_refinement(&copy, &body, time.utc_us);
            let page = copy
                .pages
                .values_mut()
                .find(|p| &p[..4] == b"M1CT" && p[6] == 32)
                .unwrap();
            page[128] ^= 1;
            let mut media = Media::new(&mut copy).unwrap();
            let mut store = Store::mount(&mut media, FMT, ID, &mut buf, |_| true).unwrap();
            assert!(store.clock_evidence(65, &mut d, &mut buf).is_err());
        }
    }
}

fn check_automatic(base: &Chip, original: &atomfast_core::afm::Slot, utc: i64) {
    use atomfast_gateway::{
        afm_store::status::Binding,
        cold::Journal,
        placement::{PageSummary, PAGES},
    };
    let binding = Binding {
        target: [2; 24],
        database_generation: 1,
        revision: 1,
        medium: [3; 16],
    };
    for ambiguous in [false, true] {
        let mut chip = base.clone();
        let mut media = Media::new(&mut chip).unwrap();
        let mut pages = vec![PageSummary::default(); PAGES];
        let (mut d, mut statuses, mut p) = ([0; DESCRIPTOR], [0; PAGE], [0; PAGE]);
        if ambiguous {
            let mut store = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
            let mut second = store.clock_evidence(65, &mut d, &mut p).unwrap();
            second.binding.dictionary_revision += 1;
            second.binding.anchor.id += 1;
            second.binding.anchor.utc_us += 100;
            store
                .save_clock(
                    store.generation(),
                    second,
                    (second.binding.boundary, 100),
                    &mut d,
                    &mut p,
                )
                .unwrap();
        }
        let mut journal = Journal::open(
            &mut media,
            FMT,
            ID,
            binding,
            &mut pages,
            &mut d,
            &mut statuses,
            &mut p,
            |_| true,
            |_| true,
        )
        .unwrap();
        let before = journal.generation();
        let made = journal
            .refine_step([97965, 0, 0], &mut d, &mut statuses, &mut p)
            .unwrap();
        assert_eq!(made.is_some(), !ambiguous);
        if let Some(row) = made {
            assert_eq!(
                raw::decode(&row).unwrap().meta.timestamp,
                Timestamp::Derived(utc)
            );
            assert_eq!(&row[40..72], &original[40..72]);
        } else {
            assert_eq!(journal.generation(), before);
        }
        let after = journal.generation();
        for _ in 0..3 {
            assert!(journal
                .refine_step([97965, 0, 0], &mut d, &mut statuses, &mut p)
                .unwrap()
                .is_none());
        }
        assert_eq!(journal.generation(), after);
    }
}

fn check_refinement(base: &Chip, original: &atomfast_core::afm::Slot, utc: i64) {
    use atomfast_gateway::registration;
    use atomfast_gateway::{
        afm_store::status::{Binding, State},
        cold::Journal,
        placement::{PageSummary, Reason, PAGES},
    };
    let binding = Binding {
        target: [2; 24],
        database_generation: 1,
        revision: 1,
        medium: [3; 16],
    };
    // Reconcile the durable boot-3 reading, close the old gap, open the
    // next one, then publish boot 4. Locate all ten refinement operations
    // relative to that exact prefix, not a fixed two-write boot assumption.
    let mut baseline = base.clone();
    baseline.cut = 0;
    {
        let mut pages = vec![PageSummary::default(); PAGES];
        let mut d = [0; DESCRIPTOR];
        let mut buf = [0; PAGE];
        let mut statuses = [0; PAGE];
        let mut media = Media::new(&mut baseline).unwrap();
        let journal = Journal::open(
            &mut media,
            FMT,
            ID,
            binding,
            &mut pages,
            &mut d,
            &mut statuses,
            &mut buf,
            |_| true,
            |_| true,
        )
        .unwrap();
        assert_eq!(journal.boot(), 4);
        assert_eq!(registration::last(&d, ID, 8), Some(3));
        if cfg!(feature = "f1-local") {
            assert_eq!(registration::last(&d, ID, 1), Some(1));
            assert_eq!(registration::last(&d, ID, 0x8000_0002), Some(1));
        } else {
            assert_eq!(registration::last(&d, ID, 1), Some(2));
        }
    }
    assert_eq!(baseline.n - base.n, 18);
    for cut in 0..=10 {
        let mut chip = base.clone();
        chip.cut = if cut == 0 { 0 } else { baseline.n + cut };
        chip.limit = if cut == 6 || cut == 10 { PAGE } else { 80 };
        let mut pages = vec![PageSummary::default(); PAGES];
        let mut d = [0; DESCRIPTOR];
        let mut buf = [0; PAGE];
        let mut statuses = [0; PAGE];
        let mut media = Media::new(&mut chip).unwrap();
        let mut journal = Journal::open(
            &mut media,
            FMT,
            ID,
            binding,
            &mut pages,
            &mut d,
            &mut statuses,
            &mut buf,
            |_| true,
            |_| true,
        )
        .unwrap();
        let targets = [97965, 0, 0];
        let r = journal
            .reserve_raw(targets, &mut d, &mut statuses, &mut buf)
            .unwrap();
        assert_eq!(r.choice().index, 2);
        let saved = journal.refine_raw(
            &r,
            0,
            original,
            65,
            &mut d,
            &mut buf,
            |_, s, old, reason| {
                let raw = raw::decode(s).unwrap();
                assert_eq!(raw.meta.timestamp, Timestamp::Derived(utc));
                assert_eq!(raw.meta.version, 2);
                assert_eq!(&s[40..72], &original[40..72]);
                assert_eq!(&s[93..], &original[93..]);
                old.is_none() && reason == Reason::Free
            },
            |_| true,
        );
        assert_eq!(saved.is_ok(), cut == 0, "cut {cut}");
        assert_eq!(chip.n, baseline.n + if cut == 0 { 10 } else { cut });
        let committed = cut == 0 || cut >= 6;
        let mut media = Media::new(&mut chip).unwrap();
        let mut store = Store::mount(&mut media, FMT, ID, &mut buf, |_| true).unwrap();
        // Torn erase of either root leaves an uncertain lineage. No new boot
        // or write is authorized until the external reconciliation succeeds.
        assert_eq!(store.uncertain(), matches!(cut, 5 | 9), "cut {cut}");
        if store.uncertain() {
            store.read_page(0, &mut buf).unwrap();
            assert_eq!(&buf[64..256], original);
            assert_eq!(
                FMT.validate(&buf).unwrap().used,
                if committed { 3 } else { 2 }
            );
            let writes = chip.n;
            let mut media = Media::new(&mut chip).unwrap();
            assert!(Journal::open(
                &mut media,
                FMT,
                ID,
                binding,
                &mut pages,
                &mut d,
                &mut statuses,
                &mut buf,
                |_| true,
                |_| true
            )
            .is_err());
            assert_eq!(chip.n, writes);
            continue;
        }
        let prior = store.status(binding, 0, false, &mut d, &mut buf).unwrap();
        assert_eq!(prior.state, State::Ready);
        assert_eq!(prior.correction, !committed);
        let new = store.status(binding, 2, false, &mut d, &mut buf).unwrap();
        assert_eq!(
            new.state,
            if committed {
                State::Ready
            } else {
                State::Empty
            }
        );
        assert!(!new.correction);
        let mut seen = Vec::new();
        let mut journal = Journal::open(
            &mut media,
            FMT,
            ID,
            binding,
            &mut pages,
            &mut d,
            &mut statuses,
            &mut buf,
            |_| true,
            |s| {
                seen.push(*s);
                true
            },
        )
        .unwrap();
        assert_eq!(seen.len(), 2 + usize::from(committed));
        assert_eq!(&seen[0], original);
        let next = journal
            .reserve_raw(targets, &mut d, &mut statuses, &mut buf)
            .unwrap();
        let retry = journal.refine_raw(
            &next,
            0,
            original,
            65,
            &mut d,
            &mut buf,
            |_, _, _, _| true,
            |_| true,
        );
        assert_eq!(retry.is_ok(), !committed);
    }
}

#[test]
fn ble_events_bound_interruption_without_allocating_missing_measurements() {
    use atomfast_gateway::{
        afm_store::status::{self, Binding},
        cold::Journal,
        placement::{PageSummary, PAGES},
        registration,
    };
    let binding = Binding {
        target: [0; 24],
        database_generation: 0,
        revision: 1,
        medium: [0; 16],
    };
    for interrupted in [false, true] {
        let mut c = Chip::default();
        let mut media = Media::new(&mut c).unwrap();
        let mut d = [0; DESCRIPTOR];
        let mut p = [0; PAGE];
        let mut map = [0; PAGE];
        let mut pages = vec![PageSummary::default(); PAGES];
        assert!(status::initialize(&mut d, binding));
        assert!(registration::initialize(&mut d, ID));
        assert!(atomfast_gateway::catalog::initialize(&mut d));
        Store::provision(&mut media, FMT, ID, &d, &mut p).unwrap();
        let mut j = Journal::open(
            &mut media,
            FMT,
            ID,
            binding,
            &mut pages,
            &mut d,
            &mut map,
            &mut p,
            |_| true,
            |_| true,
        )
        .unwrap();
        let mut t = if interrupted {
            task(vec![Ack, Overflow(false)])
        } else {
            task(vec![Ack, Data, Tick(6_000_004), Late(7_000_000)])
        };
        assert!(matches!(t.poll(0), Ok(Started(_))));
        assert_eq!(t.poll(2), Ok(Subscribed));
        if !interrupted {
            let Persist(first) = t.poll(3).unwrap() else {
                panic!()
            };
            assert!(j
                .record_ingress(&mut t, first.ticket, 2, 1, &mut d, &mut map, &mut p)
                .unwrap());
            let r = j
                .reserve_raw([97965, 0, 0], &mut d, &mut map, &mut p)
                .unwrap();
            j.append_raw(
                &r,
                &mut t,
                registration::Raw {
                    dictionary_revision: 1,
                    source_revision: 1,
                    source_id: 1,
                    config_revision: 1,
                    timestamp: Timestamp::Unknown,
                    interval_us: 0,
                    sample_flags: 0,
                    valid: true,
                },
                &mut d,
                &mut p,
                |_, _, _| true,
                |_, _, _| true,
                |_| true,
            )
            .unwrap();
        }
        let Persist(open) = t.poll(6_000_004).unwrap() else {
            panic!()
        };
        assert!(j
            .record_ingress(&mut t, open.ticket, 0, 1, &mut d, &mut map, &mut p)
            .is_err());
        assert_eq!(t.poll(6_000_005), Ok(Persist(open)));
        #[cfg(feature = "f1-local")]
        if interrupted {
            let g = j.generation();
            assert!(j
                .record_ingress(&mut t, open.ticket, 2, 0, &mut d, &mut map, &mut p)
                .is_err());
            assert_eq!(j.generation(), g);
            assert_eq!(t.poll(6_000_006), Ok(Persist(open)));
        }
        assert!(!j
            .record_ingress(&mut t, open.ticket, 2, 1, &mut d, &mut map, &mut p)
            .unwrap());
        if interrupted {
            #[cfg(feature = "f1-local")]
            assert_eq!(j.source_room(), 63);
            drop(j);
            j = Journal::open(
                &mut media,
                FMT,
                ID,
                binding,
                &mut pages,
                &mut d,
                &mut map,
                &mut p,
                |_| true,
                |_| true,
            )
            .unwrap();
            #[cfg(feature = "f1-local")]
            assert_eq!(j.source_room(), 63);
            t = task(vec![Ack, Data]);
            assert!(matches!(t.poll(0), Ok(Started(_))));
            assert_eq!(t.poll(2), Ok(Subscribed));
        }
        let Persist(close) = t.poll(7_000_000).unwrap() else {
            panic!()
        };
        #[cfg(feature = "f1-local")]
        {
            let generation = j.generation();
            assert!(j
                .record_ingress(&mut t, close.ticket, 2, 0, &mut d, &mut map, &mut p)
                .is_err());
            assert_eq!(j.generation(), generation);
            assert_eq!(t.poll(7_000_001), Ok(Persist(close)));
        }
        for _ in 0..2 {
            assert!(j
                .record_ingress(&mut t, close.ticket, 2, 1, &mut d, &mut map, &mut p)
                .unwrap());
            assert_eq!(t.poll(7_000_001), Ok(Persist(close)));
        }
        let access = atomfast_gateway::http::Access {
            authorized: true,
            command: atomfast_gateway::discovery::Context {
                csrf_verified: false,
                measuring: false,
                records: 0,
            },
        };
        let mut dst = [0; 1024];
        for (end, authorized, expected) in [
            ("0", false, 401),
            ("00", true, 400),
            ("3", true, 409),
            ("0", true, 200),
        ] {
            let r = j.gap_report(
                end,
                atomfast_gateway::http::Access {
                    authorized,
                    ..access
                },
                &mut d,
                &mut map,
                &mut p,
                &mut dst,
            );
            assert_eq!(r.status, expected);
            if expected == 200 {
                let data: serde_json::Value = serde_json::from_slice(r.json).unwrap();
                assert_eq!(data["last"], "2");
                assert_eq!(data["first"], "1");
                assert_eq!(data["rows"][0]["kind"], if interrupted { 9 } else { 5 });
                assert_eq!(
                    data["rows"][0]["begin"],
                    if interrupted { "4" } else { "6000003" }
                );
                let end = &data["rows"][1];
                assert_eq!(end["open"], "1");
                assert_eq!(end["boot"], if interrupted { "2" } else { "1" });
                assert_eq!(end["end"], if interrupted { "3" } else { "7000000" });
                assert_eq!(end["begin"], if interrupted { "0" } else { "6000003" });
            }
        }
        let mut store = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
        let diag = store.diagnostics(&mut p).unwrap();
        assert_eq!(
            (diag.callbacks, diag.open_seq, diag.rejected),
            (if interrupted { 2 } else { 0 }, 0, 0)
        );
        #[cfg(feature = "f1-local")]
        if interrupted {
            let saved = store.source(1, &mut p).unwrap();
            assert_eq!(
                (
                    saved.device,
                    saved.source_id,
                    saved.config_revision,
                    saved.source_revision
                ),
                (A.device(), 1, 1, 1)
            );
            assert_ne!(saved.dictionary_revision, 2);
            assert!(store.source(2, &mut p).is_err());
        }
        let start = store.event(1, &mut d, &mut map, &mut p).unwrap();
        let end = store.event(2, &mut d, &mut map, &mut p).unwrap();
        let wide = |s: &[u8], at: usize| u64::from_le_bytes(s[at..at + 8].try_into().unwrap());
        assert_eq!(start[64], if interrupted { 9 } else { 5 });
        assert_eq!(start[141], 5);
        assert_eq!(&start[120..124], &1u32.to_le_bytes());
        assert_eq!(&end[120..124], &start[120..124]);
        assert_eq!(wide(&start, 80), if interrupted { 4 } else { 6_000_003 });
        assert_eq!(end[64], 11);
        assert_eq!(wide(&end, 160), 1);
        assert_eq!(end[141], if interrupted { 22 } else { 23 });
        assert_eq!(wide(&end, 80), if interrupted { 0 } else { 6_000_003 });
        assert_eq!(wide(&end, 88), if interrupted { 3 } else { 7_000_000 });
        assert_eq!(wide(&end, 152), if interrupted { 2 } else { 1 });
        assert_eq!(&end[184..], [0; 8]);
        assert_eq!(registration::last(&d, ID, 8), Some(2));
        assert_eq!(
            registration::last(&d, ID, 1),
            Some(if interrupted { 0 } else { 1 })
        );
    }
}

#[test]
fn reconnection_waits_for_queued_data_and_never_reuses_a_live_value() {
    for at in [6_000_003, 6_000_004, 0] {
        let mut t = task(vec![
            Ack,
            Data,
            End,
            Reack,
            BusyDriver,
            if at == 0 { IdleDriver } else { Late(at) },
            IdleDriver,
        ]);
        assert!(matches!(t.poll(0), Ok(Started(_))));
        assert_eq!(t.poll(2), Ok(Subscribed));
        let Persist(first) = t.poll(3).unwrap() else {
            panic!()
        };
        assert!(t.acknowledge(first.ticket));
        assert_eq!(t.poll(10), Ok(Released));
        assert!(t.fresh(11).is_none());
        assert_eq!(t.latest().unwrap().at_us, 3);
        assert!(matches!(t.poll(600010), Ok(Started(_))));
        assert_eq!(t.poll(600011), Ok(Subscribed));
        assert!(t.fresh(600012).is_none());
        assert_eq!(t.poll(7_000_000), Ok(Busy));
        let Persist(p) = t.poll(7_000_001).unwrap() else {
            panic!()
        };
        let Record::Update(u) = p.record else {
            panic!()
        };
        assert_eq!(u.gap_after.is_some(), at != 6_000_003);
        assert_eq!(matches!(u.arrival, Arrival::Timer), at == 0);
        assert!(t.acknowledge(p.ticket));
        assert_eq!(t.poll(7_000_002), Ok(Idle));
    }
}

#[test]
fn raw_writer_can_reuse_a_released_measurement_status_sector() {
    use atomfast_gateway::{
        afm_store::status::{self, Binding},
        cold::Journal,
        placement::{PageSummary, PAGES},
        registration,
    };
    let binding = Binding {
        target: [0; 24],
        database_generation: 0,
        revision: 1,
        medium: [0; 16],
    };
    {
        let mut c = Chip::default();
        let mut media = Media::new(&mut c).unwrap();
        let mut d = [0; DESCRIPTOR];
        let mut p = [0; PAGE];
        let mut map = [0; PAGE];
        let mut pages = vec![PageSummary::default(); PAGES];
        assert!(status::initialize(&mut d, binding));
        assert!(registration::initialize(&mut d, ID));
        assert!(atomfast_gateway::catalog::initialize(&mut d));
        Store::provision(&mut media, FMT, ID, &d, &mut p).unwrap();
        let mut j = Journal::open(
            &mut media,
            FMT,
            ID,
            binding,
            &mut pages,
            &mut d,
            &mut map,
            &mut p,
            |_| true,
            |_| true,
        )
        .unwrap();
        use atomfast_core::measurement::{Event as Command, Plan, Series};
        use atomfast_gateway::afm_store::measure_store::Measurement;
        let mut run = Series::new(Plan::default(), 0, None, 3).unwrap();
        let out = run.step(300, Command::Stop).unwrap();
        let parts = [out.segment.unwrap()];
        let attempt = out.attempt.unwrap();
        let input = |series| Measurement {
            attempt: &attempt,
            segments: &parts,
            series,
            plan: atomfast_core::measure_plan::SavedPlan {
                id: 1,
                revision: 1,
                plan: Plan::default(),
            },
            config: 1,
            dictionary: 2,
        };
        for n in 1..=2 {
            assert_eq!(
                j.append_measurement(input(n), &mut d, &mut map, &mut p, |_, _| true),
                Ok(n)
            );
        }
        let mut t = task(vec![Ack, Data]);
        assert!(matches!(t.poll(0), Ok(Started(_))));
        assert_eq!(t.poll(2), Ok(Subscribed));
        {
            let Persist(first) = t.poll(3).unwrap() else {
                panic!()
            };
            assert!(j
                .record_ingress(&mut t, first.ticket, 2, 1, &mut d, &mut map, &mut p)
                .unwrap());
            let r = j
                .reserve_raw([97965, 0, 0], &mut d, &mut map, &mut p)
                .unwrap();
            j.append_raw(
                &r,
                &mut t,
                registration::Raw {
                    dictionary_revision: 1,
                    source_revision: 1,
                    source_id: 1,
                    config_revision: 1,
                    timestamp: Timestamp::Unknown,
                    interval_us: 0,
                    sample_flags: 0,
                    valid: true,
                },
                &mut d,
                &mut p,
                |_, _, _| true,
                |_, _, _| true,
                |_| true,
            )
            .unwrap();
        }

        assert_eq!(
            j.append_measurement(input(3), &mut d, &mut map, &mut p, |_, _| true),
            Ok(3)
        );
        drop(j);
        let mut seen = 0;
        let j = Journal::open(
            &mut media,
            FMT,
            ID,
            binding,
            &mut pages,
            &mut d,
            &mut map,
            &mut p,
            |_| true,
            |_| {
                seen += 1;
                true
            },
        )
        .unwrap();
        assert_eq!(seen, 1);
        drop(j);
        let mut store = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
        assert_eq!(store.active_descriptor(&mut p).unwrap()[80], 114);
        for n in 1u64..=3 {
            let (_, _, r) = store.measurement_row(n, &mut d, &mut map, &mut p).unwrap();
            assert_eq!(&r[64..72], &n.to_le_bytes());
        }
    }
}

#[test]
fn recovery_requires_busy_and_preserves_late_data_before_release() {
    let mut t = task(vec![Ack, BusyDriver, Data, End]);
    let Started(s) = t.poll(0).unwrap() else {
        panic!()
    };
    assert_eq!(t.poll(2), Ok(Subscribed));
    assert_eq!(t.recover_busy(), Dispatch::Skipped);
    assert_eq!(t.poll(10_000_002), Ok(Busy));
    assert_eq!(t.recover_busy(), Dispatch::Submitted);
    assert_eq!(t.recover_busy(), Dispatch::Skipped);
    let Persist(p) = t.poll(10_000_003).unwrap() else {
        panic!()
    };
    assert_eq!(p.session, s);
    assert_eq!(t.recover_busy(), Dispatch::Skipped);
    assert_eq!(t.poll(10_000_004), Ok(Persist(p)));
    assert!(t.acknowledge(p.ticket));
    assert_eq!(t.poll(10_000_005), Ok(Released));
    assert_eq!(t.recover_busy(), Dispatch::Skipped);
}
