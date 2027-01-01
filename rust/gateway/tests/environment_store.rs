#[path = "support/flash.rs"]
mod flash;
use atomfast_core::{
    afm::Slot,
    channel::{Channel::*, Source},
    raw::Timestamp,
};
use atomfast_gateway::{
    afm_store::{
        status::{self, Binding, State, Status},
        Store, DESCRIPTOR,
    },
    cold::Journal,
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
            stream: 41,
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
    b[32] = 41;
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
fn rejects_unresolved_wrong_stream_and_stale_numbers_before_writing() {
    let mut chip = Chip::default();
    fresh(&mut chip, |dir, s, boot| {
        let mut append = |b: &Slot, targets, c| {
            dir.append_environment(
                s,
                boot,
                b,
                targets,
                |_, _| c,
                &mut [0; DESCRIPTOR],
                &mut [0; PAGE],
                &mut [0; PAGE],
            )
        };
        assert!(append(&body(1, 1), TARGETS, None).is_err());
        assert!(append(&body(1, 1), [97965, 0, 0], Some(context(1, 1))).is_err());
        for (seq, order) in [(1, 2), (2, 1), (2, 2)] {
            assert!(append(&body(seq, order), TARGETS, Some(context(seq, order))).is_err());
        }
        for offset in [0, 24, 28, 32, 36, 56, 80, 112] {
            let mut b = body(1, 1);
            b[offset] ^= 1;
            assert!(append(&b, TARGETS, Some(context(1, 1))).is_err());
        }
        let mut zero = context(1, 1);
        zero.read_us = 0;
        let mut b = body(1, 1);
        b[64..72].fill(0);
        assert!(append(&b, TARGETS, Some(zero)).is_err());
        let mut wrong = context(1, 1);
        wrong.binding.identity += 1;
        assert!(append(&body(1, 1), TARGETS, Some(wrong)).is_err());
        let mut wrong = context(1, 1);
        wrong.revision += 1;
        assert!(append(&body(1, 1), TARGETS, Some(wrong)).is_err());
        let mut ctx = context(1, 1);
        ctx.source.stream = 1;
        let mut b = body(1, 1);
        b[32] = 1;
        assert!(append(&b, TARGETS, Some(ctx)).is_err());
        assert_eq!(s.generation(), 3);
    });
    assert_eq!(chip.n, 8);
}

#[test]
fn published_status_and_counters_survive_interruption_or_fail_closed() {
    for (cut, limit, committed, uncertain) in [
        (6, 77, false, false),
        (8, 77, false, false),
        (10, 77, false, true),
        (10, PAGE, true, false),
        (12, 77, true, false),
        (14, 77, true, true),
        (14, PAGE, true, false),
    ] {
        // One extra page and one root (erase + program) for the binding.
        let cut = cut + 4;
        let mut chip = Chip {
            cut,
            limit,
            ..Chip::default()
        };
        fresh(&mut chip, |dir, s, boot| {
            let mut append = || {
                dir.append_environment(
                    s,
                    boot,
                    &body(1, 1),
                    TARGETS,
                    |_, _| Some(context(1, 1)),
                    &mut [0; DESCRIPTOR],
                    &mut [0; PAGE],
                    &mut [0; PAGE],
                )
            };
            assert!(append().is_err());
            assert!(append().is_err());
        });
        assert_eq!(chip.n, cut);
        let mut d = [0; DESCRIPTOR];
        let mut p = [0; PAGE];
        let mut media = Media::new(&mut chip).unwrap();
        let mut s = Store::mount(&mut media, FMT, ID, &mut p, |r| {
            registration::read(r, ID).is_some()
        })
        .unwrap();
        assert_eq!(s.uncertain(), uncertain);
        let root = s.active_descriptor(&mut p).unwrap();
        assert_eq!(registration::last(root, ID, 41), Some(u64::from(committed)));
        assert_eq!(s.count(), u16::from(committed));
        if committed {
            s.read_page(0, &mut p).unwrap();
            assert_eq!(p[64..256], body(1, 1));
        }
        if !uncertain {
            let expected = if committed {
                Status {
                    state: State::Ready,
                    internal: true,
                    card: false,
                    correction: true,
                }
            } else {
                Status::EMPTY
            };
            assert_eq!(s.status(B, 0, false, &mut d, &mut p).unwrap(), expected);
        }
        let mut pages = vec![PageSummary::default(); PAGES];
        let mut attempt = |allow| {
            Journal::open(
                &mut media,
                FMT,
                ID,
                B,
                &mut pages,
                &mut d,
                &mut [0; PAGE],
                &mut p,
                |r| registration::read(r, ID).is_some(),
                |b| allow && poll::record::decode(b, &context(1, 1)).is_ok(),
            )
            .map(|j| j.boot())
        };
        if committed {
            assert!(attempt(false).is_err());
        }
        if uncertain {
            assert!(attempt(true).is_err());
        } else {
            assert_eq!(attempt(true), Ok(2));
        }
    }
}

#[test]
fn successful_commit_reserves_the_next_free_slot_and_rejects_replay() {
    fresh(&mut Chip::default(), |dir, s, boot| {
        let mut d = [0; DESCRIPTOR];
        let mut p = [0; PAGE];
        let mut m = [0; PAGE];
        let mut write = |n| {
            dir.append_environment(
                s,
                boot,
                &body(n, n),
                TARGETS,
                |_, _| Some(context(n, n)),
                &mut d,
                &mut m,
                &mut p,
            )
        };
        let first = write(1).unwrap();
        assert_eq!(
            (first.page, first.index, first.reason),
            (0, 0, Reason::Free)
        );
        assert!(write(1).is_err());
        assert_eq!(write(2).unwrap().index, 1);
        assert_eq!(
            dir.reserve_raw(s, TARGETS, &mut d, &mut m, &mut p)
                .unwrap()
                .choice()
                .index,
            2
        );
        s.read_page(0, &mut p).unwrap();
        assert_eq!(p[64..256], body(1, 1));
        assert_eq!(p[256..448], body(2, 2));
    });
}

#[test]
fn plus2_and_environment_share_order_but_not_sequence_or_session() {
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
    fresh(&mut Chip::default(), |dir, s, boot| {
        let mut d = [0; DESCRIPTOR];
        let mut p = [0; PAGE];
        let mut m = [0; PAGE];
        for n in 1..=2 {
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
                    |_, old, _| old.is_none(),
                    |q, r, _| {
                        q.meta.seq == n
                            && q.meta.session == 1
                            && q.meta.registration_order == 2 * n - 1
                            && r.session.device == peer.device()
                    },
                )
                .unwrap();
            write
                .persist(dir, &mut task, s, &mut p, |r| {
                    registration::last(r, ID, 1) == Some(n)
                })
                .unwrap();
            let b = body(n, 2 * n);
            let c = dir
                .append_environment(
                    s,
                    boot,
                    &b,
                    TARGETS,
                    |r, _| (registration::last(r, ID, 1) == Some(n)).then_some(context(n, 2 * n)),
                    &mut d,
                    &mut m,
                    &mut p,
                )
                .unwrap();
            assert_eq!(c.index, 2 * n as usize - 1);
        }
        let root = s.active_descriptor(&mut p).unwrap();
        assert_eq!(registration::last(root, ID, 1), Some(2));
        assert_eq!(registration::last(root, ID, 41), Some(2));
        assert_eq!(
            registration::read(root, ID),
            Some(registration::Head {
                session: 1,
                order: 4,
                boot: 1
            })
        );
        s.read_page(0, &mut p).unwrap();
        for (i, b) in p[64..].chunks_exact(192).take(4).enumerate() {
            if i % 2 == 0 {
                let raw = atomfast_core::raw::decode(b).unwrap();
                assert_eq!(raw.meta.registration_order, i as u64 + 1);
            } else {
                assert_eq!(b, body(i as u64 / 2 + 1, i as u64 + 1));
            }
        }
        // Row 1 is environmental, row 2 is raw. Clock revisions share their namespace.
        assert_eq!(s.first_raw_source(&mut p).unwrap().0, 2);
        use atomfast_core::time::{Anchor, Mark, Segment};
        use atomfast_gateway::{
            afm_store::clock_store::Evidence,
            clock::{Boundary, Origin, Quality},
        };
        let boundary = Boundary::boot(ID, 1);
        let mut evidence = Evidence {
            source_index: 2,
            binding: atomfast_gateway::clock::Binding {
                dictionary_revision: 11,
                boundary,
                origin: Origin::Ntp,
                quality: Quality::Ntp,
                confirmed: true,
                anchor: Anchor {
                    id: 3,
                    revision: 1,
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
        let g = s.generation();
        assert_eq!(
            s.save_clock(g, evidence, (boundary, 100), &mut d, &mut p),
            Err(atomfast_gateway::afm_store::Error::Conflict)
        );
        evidence.binding.dictionary_revision = 12;
        assert_eq!(
            s.save_clock(g, evidence, (boundary, 100), &mut d, &mut p),
            Ok(65)
        );
        let next = atomfast_gateway::catalog::environment::Environment {
            binding: context(1, 1).binding,
            stream: 41,
            humidity_first: false,
            revision: 2,
            config_revision: 10,
            dictionary_revision: 12,
        };
        assert_eq!(
            s.save_environment(g + 1, next, &mut d, &mut p),
            Err(atomfast_gateway::afm_store::Error::Conflict)
        );
        assert_eq!(
            s.save_environment(
                g + 1,
                atomfast_gateway::catalog::environment::Environment {
                    dictionary_revision: 13,
                    ..next
                },
                &mut d,
                &mut p
            ),
            Ok(3)
        );
        assert_eq!(s.clock_evidence(65, &mut d, &mut p).unwrap(), evidence);
        assert_eq!(s.source(2, &mut p).unwrap().dictionary_revision, 7);
    });
}
#[test]
fn a_callback_cannot_authorize_a_missing_sensor() {
    let mut chip = Chip::default();
    for register in [false, true] {
        setup(&mut chip, register, |dir, s, boot| {
            let mut b = body(1, 1);
            let mut c = context(1, 1);
            c.dictionary_index = 17;
            b[28] = 17;
            assert!(dir
                .append_environment(
                    s,
                    boot,
                    &b,
                    TARGETS,
                    |_, _| Some(c),
                    &mut [0; DESCRIPTOR],
                    &mut [0; PAGE],
                    &mut [0; PAGE]
                )
                .is_err());
        });
        assert_eq!(chip.n, if register { 8 } else { 4 });
        chip = Chip::default();
    }
}
