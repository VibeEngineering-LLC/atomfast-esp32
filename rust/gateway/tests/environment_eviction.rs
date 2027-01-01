#[path = "support/flash.rs"]
mod flash;
use atomfast_core::{
    afm::Slot,
    channel::{Channel::*, Source},
    raw::Timestamp,
};
use atomfast_gateway::{
    afm_store::{
        status::{self, Binding},
        Store, DESCRIPTOR,
    },
    media::{Media, PAGE},
    placement::{Directory, PageSummary, Reason, PAGES},
    poll::{self, record::Context, Sensor},
    registration::{self, Boot},
};
use flash::{Chip, FMT, ID};
const TARGETS: [u32; 3] = [50000, 20000, 27965];
const B: Binding = Binding {
    target: [2; 24],
    database_generation: 1,
    revision: 1,
    medium: [3; 16],
};
fn context(seq: u64, registration_order: u64) -> Context<'static, 'static> {
    Context {
        binding: poll::Binding {
            sensor: Sensor::IndoorSht45,
            identity: 0xbeef_1234,
            period_us: 5_000_000.try_into().unwrap(),
        },
        revision: 1,
        source: Source {
            instance: ID,
            stream: 65,
        },
        channels: &[Temperature, Humidity],
        dictionary_index: 1,
        config_revision: 9,
        seq,
        registration_order,
        boot: 1,
        read_us: 10006,
        timestamp: Timestamp::Unknown,
        correction_revision: 0,
        corrections: None,
    }
}
fn body(seq: u64, order: u64) -> Slot {
    let mut b = [0; 192];
    b[..24].copy_from_slice(&ID);
    b[24] = 3;
    b[28] = 1;
    b[32] = 65;
    b[36] = 1;
    b[40..48].copy_from_slice(&seq.to_le_bytes());
    b[48..56].copy_from_slice(&order.to_le_bytes());
    b[56] = 1;
    b[64..72].copy_from_slice(&10006u64.to_le_bytes());
    b[80] = 9;
    b[93] = 1;
    b[94] = 64;
    b[96] = 3;
    for (dst, n) in b[104..136].chunks_exact_mut(8).zip([25f64, 25., 69., 69.]) {
        dst.copy_from_slice(&n.to_le_bytes());
    }
    b
}
fn setup(
    chip: &mut Chip,
    register: bool,
    run: impl FnOnce(&mut Directory<'_>, &mut Store<'_, &mut Chip>, &Boot),
) {
    let mut media = Media::new(chip).unwrap();
    let mut d = [0; DESCRIPTOR];
    let mut p = [0; PAGE];
    assert!(status::initialize(&mut d, B));
    assert!(registration::initialize(&mut d, ID));
    assert!(atomfast_gateway::catalog::initialize(&mut d));
    let mut store = Store::provision(&mut media, FMT, ID, &d, &mut p).unwrap();
    let boot = Boot::begin(&mut store, 1, &mut d, &mut p).unwrap();
    if register {
        let c = context(1, 1);
        let e = atomfast_gateway::catalog::environment::Environment {
            binding: c.binding,
            stream: c.source.stream,
            humidity_first: false,
            revision: c.revision,
            config_revision: c.config_revision,
            dictionary_revision: 11,
        };
        assert_eq!(
            store.save_environment(store.generation(), e, &mut d, &mut p),
            Ok(1)
        );
    }
    let mut pages = vec![PageSummary::default(); PAGES];
    let mut dir = Directory::start(&store, B, &mut pages).unwrap();
    while !dir
        .rebuild(&mut store, &mut d, &mut [0; PAGE], &mut p)
        .unwrap()
    {}
    run(&mut dir, &mut store, &boot);
}
fn fresh(chip: &mut Chip, run: impl FnOnce(&mut Directory<'_>, &mut Store<'_, &mut Chip>, &Boot)) {
    setup(chip, true, run)
}
#[test]
#[ignore = "fills 97965 AFM1 slots, run in release"]
fn environment_full_s1() {
    use atomfast_core::decoder::{Notification, Session, CHARACTERISTIC, SERVICE};
    use atomfast_gateway::{
        ble::Receiver,
        config::Selection,
        gatt::{Client, Peer},
        radio_task::{Action, Driver, Signal, Task},
    };
    struct Radio(Option<Session>, u64);
    impl Driver for Radio {
        type Error = ();
        fn start(&mut self, _: &Receiver, s: Session, _: Peer, _: Client) -> Result<(), ()> {
            self.0 = Some(s);
            Ok(())
        }
        fn close(&mut self, _: Session) -> Result<bool, ()> {
            panic!()
        }
        fn poll(&mut self, rx: &mut Receiver) -> Result<Signal, ()> {
            let session = self.0.unwrap();
            if self.1 == 0 {
                assert!(rx.subscribed(session));
                self.1 = 1;
                return Ok(Signal::Subscribed);
            }
            self.1 += 2_000_000;
            let update = rx
                .notify(
                    self.1,
                    Notification {
                        session,
                        service: SERVICE,
                        characteristic: CHARACTERISTIC,
                        version: 1,
                        payload: &[0; 13],
                    },
                )
                .unwrap();
            Ok(Signal::Update(update, self.1))
        }
    }
    let peer = Peer {
        address: [1, 2, 3, 4, 5, 6],
        address_type: 0,
    };
    let mut task = Task::restore(
        Radio(None, 0),
        Selection {
            revision: 1,
            device: Some(peer.device()),
        },
        Some(peer),
    )
    .unwrap();
    assert!(matches!(task.poll(0), Ok(Action::Started(_))));
    assert_eq!(task.poll(1), Ok(Action::Subscribed));
    let mut chip = Chip::default();
    fresh(&mut chip, |dir, s, boot| {
        let mut d = [0; DESCRIPTOR];
        let mut p = [0; PAGE];
        let mut m = [0; PAGE];
        for i in 1..=97966 {
            let c = dir
                .append_environment(
                    s,
                    boot,
                    &body(i, i),
                    TARGETS,
                    |_, _| Some(context(i, i)),
                    &mut d,
                    &mut m,
                    &mut p,
                )
                .unwrap();
            if i == 97966 {
                assert_eq!(c.reason, Reason::Own);
            }
        }
        let n = 1;
        assert!(matches!(
            task.poll(2_000_000 * n + 1),
            Ok(Action::Persist(_))
        ));
        let place = dir.reserve_raw(s, TARGETS, &mut d, &mut m, &mut p).unwrap();
        let fields = registration::Raw {
            dictionary_revision: 7,
            source_revision: 3,
            source_id: 1,
            config_revision: 9,
            timestamp: Timestamp::Unknown,
            interval_us: if n == 1 { 0 } else { 2_000_000 },
            sample_flags: 0,
            valid: true,
        };
        let write = place
            .prepare_raw(
                s,
                &task,
                boot,
                fields,
                &mut d,
                &mut p,
                |_, old, _| old == Some(&body(2, 2)),
                |q, r, _| {
                    q.meta.seq == n
                        && q.meta.session == 1
                        && q.meta.registration_order == 97967
                        && r.session.device == peer.device()
                },
            )
            .unwrap();
        write
            .persist(dir, &mut task, s, &mut p, |r| {
                registration::last(r, ID, 1) == Some(n)
            })
            .unwrap();
    });
    let mut media = Media::new(&mut chip).unwrap();
    let mut d = [0; DESCRIPTOR];
    let mut p = [0; PAGE];
    let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
    let t = s.losses(&mut d, &mut p).unwrap();
    assert_eq!(
        (t.lost, t.events, t.first_order, t.last_order),
        (2, 0, 1, 2)
    );
    assert_eq!(s.loss_debt(&mut d, &mut p).unwrap().pending, 4);
    for i in 0..2 {
        let v = s.loss(i, &mut d, &mut p).unwrap();
        assert_eq!(
            (v.stream, v.boot, v.version, v.first, v.start_us, v.end_us, v.flags, v.attempt),
            (3, 1, 1, i as u64 + 1, 10006, 10006, 24, 0)
        );
    }
}
