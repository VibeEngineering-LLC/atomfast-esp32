#[path = "support/flash.rs"]
mod flash;
use atomfast_gateway::{
    afm_store::{
        measure_store::Measurement,
        status::{self, Binding},
        Store, DESCRIPTOR,
    },
    catalog,
    cold::Journal,
    media::{Media, PAGE},
    placement::{PageSummary, PAGES},
    registration::{self, Boot},
};
use flash::{Chip, FMT, ID};
const B: Binding = Binding {
    target: [0; 24],
    database_generation: 0,
    revision: 1,
    medium: [0; 16],
};
fn seed() -> Chip {
    let mut chip = Chip::default();
    let mut media = Media::new(&mut chip).unwrap();
    let mut d = [0; DESCRIPTOR];
    let mut p = [0; PAGE];
    assert!(status::initialize(&mut d, B));
    assert!(registration::initialize(&mut d, ID));
    assert!(catalog::initialize(&mut d));
    let mut store = Store::provision(&mut media, FMT, ID, &d, &mut p).unwrap();
    Boot::begin(&mut store, 1, &mut d, &mut p).unwrap();
    chip
}

use atomfast_core::{
    decoder::Sample,
    measurement::{Attempt, Event, Plan, Segment, Series, Stop},
};
fn attempt(n: u64) -> (Attempt, Vec<Segment>) {
    let mut run = Series::new(
        Plan {
            stop: Stop::Duration(10),
            ..Plan::default()
        },
        0,
        None,
        3,
    )
    .unwrap();
    run.step(
        100,
        Event::Packet {
            seq: 1,
            sample: Sample {
                raw: [0; 13],
                flags: 0,
                dose_msv: 0.,
                rate_usvh: 0.5,
                pulses_2s: 4,
                cps: 2.,
                battery_pct: None,
                temp_c: 0,
            },
        },
    )
    .unwrap();
    let mut parts = vec![];
    for i in 1..n {
        parts.push(
            run.step(100 + i * 100, Event::Pause)
                .unwrap()
                .segment
                .unwrap(),
        );
        run.step(150 + i * 100, Event::Resume { slots: 1 }).unwrap();
    }
    let out = run.step(100 + n * 100, Event::Stop).unwrap();
    parts.push(out.segment.unwrap());
    (out.attempt.unwrap(), parts)
}
fn input<'a>(pair: &'a (Attempt, Vec<Segment>), series: u64) -> Measurement<'a> {
    Measurement {
        attempt: &pair.0,
        segments: &pair.1,
        config: 1,
        plan: atomfast_core::measure_plan::SavedPlan {
            id: 7,
            revision: 1,
            plan: Plan {
                stop: Stop::Duration(10),
                ..Plan::default()
            },
        },
        series,
        dictionary: 1,
    }
}
fn add(chip: &mut Chip, pair: &(Attempt, Vec<Segment>), series: u64) -> Option<u64> {
    let mut media = Media::new(chip).unwrap();
    let (mut d, mut m, mut p) = ([0; DESCRIPTOR], [0; PAGE], [0; PAGE]);
    let mut store = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
    store
        .append_measurement(
            store.generation(),
            input(pair, series),
            &mut d,
            &mut m,
            &mut p,
            |b, r| b.plan == 7 && r == 1,
        )
        .ok()
}
fn reopen(chip: &mut Chip) -> bool {
    let mut media = Media::new(chip).unwrap();
    let (mut d, mut m, mut p) = ([0; DESCRIPTOR], [0; PAGE], [0; PAGE]);
    let mut pages = vec![PageSummary::default(); PAGES];
    Journal::open(
        &mut media,
        FMT,
        ID,
        B,
        &mut pages,
        &mut d,
        &mut m,
        &mut p,
        |_| true,
        |_| true,
    )
    .is_ok()
}
#[test]
fn cut_each_write_including_uncertain_return() {
    let pair = attempt(3);
    let mut base = seed();
    assert_eq!(add(&mut base, &pair, 1), Some(1));
    for cut in 0..=10 {
        let mut chip = base.clone();
        chip.limit = if cut == 10 { PAGE } else { 96 };
        chip.cut = chip.n + cut;
        assert_eq!(add(&mut chip, &pair, 2).is_some(), cut == 0);
        let published = cut == 0 || cut == 10;
        let mut media = Media::new(&mut chip).unwrap();
        let (mut d, mut m, mut p) = ([0; DESCRIPTOR], [0; PAGE], [0; PAGE]);
        let mut store = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
        for i in 1..=4 {
            let row = store.measurement_row(i, &mut d, &mut m, &mut p);
            assert_eq!(row.is_ok(), i <= 2 || published, "cut {cut}, seq {i}");
            if let Ok((kind, dict, r)) = row {
                assert_eq!(dict, 1);
                if i % 2 == 1 {
                    assert_eq!(kind, 4);
                    assert_eq!(&r[64..72], &i.div_ceil(2).to_le_bytes());
                    assert_eq!(r[56], 62)
                } else {
                    assert_eq!(kind, 6);
                    assert_eq!(&r[92..100], &(i - 1).to_le_bytes());
                    assert_eq!(r[108], 2)
                }
            }
        }
        assert_eq!(reopen(&mut chip), cut != 9, "cut {cut}");
    }
}
#[test]
fn many_parts_and_damaged_dependencies() {
    let mut chip = seed();
    let pair = attempt(50);
    assert_eq!(add(&mut chip, &pair, 1), Some(1));
    assert_eq!(add(&mut chip, &pair, 2), Some(19));
    assert!(reopen(&mut chip));
    for magic in [b"AFJ1", b"M1MJ", b"M1MS"] {
        let mut bad = chip.clone();
        for p in bad.pages.values_mut().filter(|p| &p[..4] == magic) {
            p[97] ^= 1
        }
        let n = bad.n;
        assert!(!reopen(&mut bad));
        assert_eq!(bad.n, n);
    }
}

#[test]
fn reject_a_part_linked_to_an_earlier_attempt_even_with_matching_checksums() {
    fn seal(p: &mut [u8; PAGE]) -> [u8; 4] {
        let crc = atomfast_core::afm::page_crc(p).to_le_bytes();
        p[60..64].copy_from_slice(&crc);
        crc
    }
    let mut chip = seed();
    let pair = attempt(3);
    assert_eq!(add(&mut chip, &pair, 1), Some(1));
    assert_eq!(add(&mut chip, &pair, 2), Some(3));
    let parts = chip
        .pages
        .values_mut()
        .find(|p| &p[..4] == b"AFJ1" && p[6] == 6 && p[56] == 2)
        .unwrap();
    let start = 64 + 256;
    parts[start + 92..start + 100].copy_from_slice(&1u64.to_le_bytes());
    parts[start + 100..start + 108].copy_from_slice(&8u64.to_le_bytes());
    let crc = seal(parts);
    let map = chip
        .pages
        .values_mut()
        .find(|p| &p[..4] == b"M1MJ" && p[40] == 4)
        .unwrap();
    map[171..175].copy_from_slice(&crc);
    let crc = seal(map);
    let root = chip
        .pages
        .values_mut()
        .find(|p| &p[..4] == b"M1RT" && p[32] == 4)
        .unwrap();
    root[PAGE - 4..].copy_from_slice(&crc);
    seal(root);
    let before = chip.n;
    assert!(!reopen(&mut chip));
    assert_eq!(chip.n, before);
}

use atomfast_core::measure_plan::SavedPlan;
use atomfast_gateway::{
    afm_store::measure_store::checkpoint::Checkpoint,
    measure_session::{Input, Session},
    measure_space::{Counts, Group, Key, Space},
};
fn saved() -> SavedPlan {
    SavedPlan {
        id: 7,
        revision: 1,
        plan: Plan::default(),
    }
}
fn live(chip: &mut Chip, n: u64) {
    let mut media = Media::new(chip).unwrap();
    let (mut d, mut m, mut p) = ([0; DESCRIPTOR], [0; PAGE], [0; PAGE]);
    let mut store = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
    let key = Key {
        instance: ID,
        dictionary_revision: 1,
    };
    let mut groups = [Group {
        key,
        occupied: Counts::default(),
        promised: Counts::default(),
    }];
    let mut space = Space::open(&mut groups, key).unwrap();
    let mut run = Session::start(&mut space, saved().plan, 0, None, |_, _| true).unwrap();
    let mut closed = Vec::new();
    run.apply(
        &mut space,
        Input::At(
            100,
            Event::Packet {
                seq: 1,
                sample: Sample {
                    raw: [0; 13],
                    flags: 0,
                    dose_msv: 0.,
                    rate_usvh: 0.5,
                    pulses_2s: 4,
                    cps: 2.,
                    battery_pct: None,
                    temp_c: 0,
                },
            },
        ),
        |_, _, _| true,
    )
    .unwrap();
    for i in 1..n {
        let pause = run
            .apply(
                &mut space,
                Input::At(100 + 100 * i, Event::Pause),
                |_, _, _| true,
            )
            .unwrap();
        closed.push(pause.segment.unwrap());
        run.apply(
            &mut space,
            Input::At(150 + 100 * i, Event::Resume { slots: 0 }),
            |_, _, _| true,
        )
        .unwrap();
    }
    store
        .checkpoint_measurement(
            store.generation(),
            Checkpoint {
                series: 1,
                config: 1,
                plan: saved(),
                session: &run,
                closed: &closed,
            },
            &mut d,
            &mut m,
            &mut p,
        )
        .unwrap();
    assert_eq!(
        store
            .measurement_plan(7, 1, &mut d, &mut m, &mut p)
            .unwrap(),
        Some(saved())
    );
    assert!(store.measurement_row(1, &mut d, &mut m, &mut p).is_err());
}
fn interrupted(chip: &mut Chip, n: u64) {
    let mut media = Media::new(chip).unwrap();
    let (mut d, mut m, mut p) = ([0; DESCRIPTOR], [0; PAGE], [0; PAGE]);
    let mut store = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
    let (kind, dict, b) = store.measurement_row(1, &mut d, &mut m, &mut p).unwrap();
    assert_eq!((kind, dict, b[61], b[80]), (4, 1, 0, 6));
    assert_eq!(&b[24..32], &1u64.to_le_bytes());
    assert_eq!(&b[112..120], &4u64.to_le_bytes());
    assert_eq!(&b[248..256], &n.to_le_bytes());
    let end = 1 + (n - 1).div_ceil(3);
    assert!(store.measurement_row(end, &mut d, &mut m, &mut p).is_ok());
    assert!(store
        .measurement_row(end + 1, &mut d, &mut m, &mut p)
        .is_err());
}
#[test]
fn recover_only_once_after_an_interrupted_recovery() {
    let mut base = seed();
    live(&mut base, 3);
    for cut in 0..=12 {
        let mut chip = base.clone();
        chip.cut = chip.n + cut;
        chip.limit = if cut == 10 || cut == 12 { PAGE } else { 96 };
        let first = reopen(&mut chip);
        assert_eq!(first, cut == 0, "cut {cut}");
        if cut == 9 || cut == 11 {
            assert!(!reopen(&mut chip));
            continue;
        }
        assert!(reopen(&mut chip), "cut {cut}");
        interrupted(&mut chip, 3);
    }
}
#[test]
fn multipage_stop_and_damaged_checkpoints() {
    let mut base = seed();
    live(&mut base, 50);
    for magic in [b"M1PC", b"M1IN"] {
        let mut chip = base.clone();
        for p in chip.pages.values_mut().filter(|p| &p[..4] == magic) {
            p[94] ^= 1;
        }
        let writes = chip.n;
        assert!(!reopen(&mut chip));
        assert_eq!(writes, chip.n);
    }
    assert!(reopen(&mut base));
    assert!(reopen(&mut base));
    interrupted(&mut base, 50);
}
#[test]
fn immutable_plan_revision() {
    let mut chip = seed();
    let pair = attempt(1);
    assert_eq!(add(&mut chip, &pair, 1), Some(1));
    let mut media = Media::new(&mut chip).unwrap();
    let (mut d, mut m, mut p) = ([0; DESCRIPTOR], [0; PAGE], [0; PAGE]);
    let mut store = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
    let mut changed = input(&pair, 2);
    changed.plan.plan.pause_s = 15;
    let g = store.generation();
    assert!(store
        .append_measurement(g, changed, &mut d, &mut m, &mut p, |_, _| true)
        .is_err());
    assert_eq!(store.generation(), g);
    assert_eq!(
        store
            .measurement_plan(7, 1, &mut d, &mut m, &mut p)
            .unwrap(),
        Some(input(&pair, 1).plan)
    );
}

#[test]
fn atomic_retry_and_stop_before_start() {
    for delay in [false, true] {
        let mut chip = seed();
        let mut media = Media::new(&mut chip).unwrap();
        let (mut d, mut m, mut p) = ([0; DESCRIPTOR], [0; PAGE], [0; PAGE]);
        let mut pages = vec![PageSummary::default(); PAGES];
        let mut journal = Journal::open(
            &mut media,
            FMT,
            ID,
            B,
            &mut pages,
            &mut d,
            &mut m,
            &mut p,
            |_| true,
            |_| true,
        )
        .unwrap();
        let key = Key {
            instance: ID,
            dictionary_revision: 1,
        };
        let mut groups = [Group {
            key,
            occupied: Counts::default(),
            promised: Counts::default(),
        }];
        let mut space = Space::open(&mut groups, key).unwrap();
        let mut plan = saved();
        plan.plan.stop = Stop::Duration(10);
        if delay {
            plan.plan.start = atomfast_core::measurement::Start::Delay(30);
        }
        let mut run = Session::start(&mut space, plan.plan, 0, None, |session, _| {
            journal
                .save_measure_step(
                    Checkpoint {
                        session,
                        config: 1,
                        plan,
                        series: 1,
                        closed: &[],
                    },
                    None,
                    &mut d,
                    &mut m,
                    &mut p,
                )
                .is_ok()
        })
        .unwrap();
        let g = journal.generation();
        run.apply(
            &mut space,
            Input::At(10_000_000, if delay { Event::Stop } else { Event::Timer }),
            |session, _, step| {
                journal
                    .save_measure_step(
                        Checkpoint {
                            session,
                            config: 1,
                            plan,
                            series: 1,
                            closed: step.segment.as_slice(),
                        },
                        step.attempt.as_ref(),
                        &mut d,
                        &mut m,
                        &mut p,
                    )
                    .is_ok()
            },
        )
        .unwrap();
        assert_eq!(journal.generation(), g + 1);
        drop(journal);
        assert!(reopen(&mut chip));
        let mut media = Media::new(&mut chip).unwrap();
        let mut store = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
        if delay {
            assert!(store.measurement_row(1, &mut d, &mut m, &mut p).is_err());
        } else {
            let a = store.measurement_row(1, &mut d, &mut m, &mut p).unwrap().2;
            let b = store.measurement_row(2, &mut d, &mut m, &mut p).unwrap().2;
            assert_eq!((a[76], a[80], b[76], b[80]), (1, 4, 2, 6));
            assert_eq!(&a[96..104], &b[88..96]);
            assert_eq!(b[24], 2);
        }
    }
}

#[test]
fn history_orders_parts_across_pages_after_reboot() {
    let mut chip = seed();
    for series in [1, 2, 3] {
        assert!(add(&mut chip, &attempt(50), series).is_some());
    }
    assert!(reopen(&mut chip));
    let before = chip.n;
    let mut media = Media::new(&mut chip).unwrap();
    let mut store = Store::mount(&mut media, FMT, ID, &mut [0; PAGE], |_| true).unwrap();
    let (mut d, mut m, mut p) = ([0; DESCRIPTOR], [0; PAGE], [0; PAGE]);
    let mut index = vec![0; atomfast_gateway::afm_store::measure_store::history::INDEX_BYTES];
    let mut seen = vec![];
    let summary = store
        .visit_attempts(2, &mut index, &mut d, &mut m, &mut p, |i, n, r, _| {
            seen.push((i, n, r[8], r[64], r[248]));
            true
        })
        .unwrap();
    assert_eq!(seen, [(0, 1, 19, 2, 50)]);
    assert_eq!(
        (summary.rows, summary.valid, summary.total.packets),
        (1, 0, 0)
    );
    assert!(store
        .visit_attempts(2, &mut index[..10], &mut d, &mut m, &mut p, |_, _, _, _| {
            true
        })
        .is_err());
    assert_eq!(chip.n, before);
}

#[test]
fn history_rejects_parts_with_other_identity_even_after_resealing() {
    let mut base = seed();
    assert_eq!(add(&mut base, &attempt(3), 1), Some(1));
    for field in [16, 24, 32, 48, 64, 92, 100, 112, 152, 156] {
        let mut chip = base.clone();
        let part = chip
            .pages
            .values_mut()
            .find(|p| &p[..4] == b"AFJ1" && p[6] == 6)
            .unwrap();
        if field == 112 {
            // A different start within the pause is legal. Moving it before
            // the first segment ended is an observable contradiction.
            part[64 + field..64 + field + 8].fill(0);
        } else {
            part[64 + field] ^= 1;
        }
        let seal = |p: &mut [u8; PAGE]| {
            let crc = atomfast_core::afm::page_crc(p).to_le_bytes();
            p[60..64].copy_from_slice(&crc);
            crc
        };
        let crc = seal(part);
        let map = chip
            .pages
            .values_mut()
            .find(|p| &p[..4] == b"M1MJ" && p[40] == 2)
            .unwrap();
        map[171..175].copy_from_slice(&crc);
        let crc = seal(map);
        let root = chip
            .pages
            .values_mut()
            .find(|p| &p[..4] == b"M1RT" && p[32] == 3)
            .unwrap();
        root[PAGE - 4..].copy_from_slice(&crc);
        seal(root);
        let mut media = Media::new(&mut chip).unwrap();
        let mut store = Store::mount(&mut media, FMT, ID, &mut [0; PAGE], |_| true).unwrap();
        assert!(!store.uncertain());
        let (mut d, mut m, mut p) = ([0; DESCRIPTOR], [0; PAGE], [0; PAGE]);
        let res = store.visit_attempts(1, &mut [0; 4], &mut d, &mut m, &mut p, |_, _, _, _| {
            panic!("accepted field {field}")
        });
        assert!(res.is_err(), "field {field}");
    }
}

#[test]
fn history_keeps_partial_chains_and_one_prefix_across_turns() {
    use atomfast_gateway::afm_store::measure_store::history::{Walk, INDEX_BYTES};
    let mut chip = seed();
    let pair = attempt(400);
    assert_eq!(add(&mut chip, &pair, 1), Some(1));
    let (mut d, mut m, mut p) = ([0; DESCRIPTOR], [0; PAGE], [0; PAGE]);
    let mut index = vec![0; INDEX_BYTES];
    let mut walk = Walk::new(1);
    let mut seen = vec![];
    for turn in 0..20 {
        if turn == 1 {
            assert_eq!(add(&mut chip, &attempt(3), 2), Some(135));
        }
        let mut media = Media::new(&mut chip).unwrap();
        let mut store = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
        let sum = store
            .walk_attempts(
                &mut walk,
                &mut index,
                &mut d,
                &mut m,
                &mut p,
                |i, n, r, _| {
                    seen.push((i, n, r[8]));
                    true
                },
            )
            .unwrap();
        if let Some(sum) = sum {
            assert!(turn >= 6);
            assert_eq!(sum.rows, 1);
            assert_eq!(seen, [(0, 1, 1)]);
            assert!(store
                .walk_attempts(
                    &mut walk,
                    &mut index,
                    &mut d,
                    &mut m,
                    &mut p,
                    |_, _, _, _| true
                )
                .is_err());
            return;
        }
        assert!(seen.is_empty());
    }
    panic!("unbounded walk");
}
#[test]
fn history_rejects_resuming_across_boot() {
    use atomfast_gateway::afm_store::measure_store::history::{Walk, INDEX_BYTES};
    let mut chip = seed();
    assert_eq!(add(&mut chip, &attempt(1), 1), Some(1));
    let (mut d, mut m, mut p) = ([0; DESCRIPTOR], [0; PAGE], [0; PAGE]);
    let mut index = vec![0; INDEX_BYTES];
    let mut walk = Walk::new(1);
    let mut media = Media::new(&mut chip).unwrap();
    let mut store = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
    assert!(store
        .walk_attempts(
            &mut walk,
            &mut index,
            &mut d,
            &mut m,
            &mut p,
            |_, _, _, _| panic!()
        )
        .unwrap()
        .is_none());
    Boot::begin(&mut store, 3, &mut d, &mut p).unwrap();
    assert!(store
        .walk_attempts(
            &mut walk,
            &mut index,
            &mut d,
            &mut m,
            &mut p,
            |_, _, _, _| panic!()
        )
        .is_err());
}

#[test]
fn history_rejects_duplicate_attempt_and_mixed_plan_revision() {
    for mixed in [false, true] {
        let mut chip = seed();
        let mut pair = attempt(1);
        assert_eq!(add(&mut chip, &pair, 1), Some(1));
        let mut media = Media::new(&mut chip).unwrap();
        let (mut d, mut m, mut p) = ([0; DESCRIPTOR], [0; PAGE], [0; PAGE]);
        let mut store = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
        if mixed {
            pair.0.result = 2;
        }
        let mut next = input(&pair, 1);
        if mixed {
            next.plan.revision = 2;
        }
        store
            .append_measurement(store.generation(), next, &mut d, &mut m, &mut p, |_, _| {
                true
            })
            .unwrap();
        let mut emitted = 0;
        let result = store.visit_attempts(1, &mut [0; 4], &mut d, &mut m, &mut p, |_, _, _, _| {
            emitted += 1;
            true
        });
        assert!(result.is_err());
        assert_eq!(emitted, 1);
    }
}

#[cfg(feature = "f1")]
#[test]
fn f1_checkpoint_recovery_generations_and_history() {
    for active in [false, true] {
        let mut chip = seed();
        if active {
            live(&mut chip, 3);
        }
        let mut saved_rows = None;
        let mut generation = 2 + u64::from(active);
        for boot in [2, 3] {
            {
                let mut media = Media::new(&mut chip).unwrap();
                let (mut d, mut m, mut p) = ([0; DESCRIPTOR], [0; PAGE], [0; PAGE]);
                let mut pages = vec![PageSummary::default(); PAGES];
                let journal = Journal::open(
                    &mut media, FMT, ID, B, &mut pages, &mut d, &mut m, &mut p,
                    |_| true, |_| true,
                ).unwrap_or_else(|e| panic!("active={active}, boot={boot}, {e:?}"));
                generation += 1 + u64::from(active && boot == 2);
                assert_eq!((journal.boot(), journal.generation()), (boot, generation));
            }
            if active {
                interrupted(&mut chip, 3);
                let mut media = Media::new(&mut chip).unwrap();
                let (mut d, mut m, mut p) = ([0; DESCRIPTOR], [0; PAGE], [0; PAGE]);
                let mut store = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
                let rows = [1, 2].map(|n| store.measurement_row(n, &mut d, &mut m, &mut p).unwrap());
                if let Some(previous) = saved_rows.replace(rows) {
                    assert_eq!(rows, previous);
                }
            } else {
                let mut media = Media::new(&mut chip).unwrap();
                let (mut d, mut m, mut p) = ([0; DESCRIPTOR], [0; PAGE], [0; PAGE]);
                let mut store = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
                assert!(store.measurement_row(1, &mut d, &mut m, &mut p).is_err());
            }
        }
    }
}

#[cfg(feature = "f1")]
#[test]
fn f1_checkpoint_reserves_generation_before_first_write() {
    use atomfast_gateway::{afm_store::Error, placement::Failure};
    for (active, remaining) in [(false, 1u64), (true, 1), (true, 2)] {
        let mut chip = seed();
        let mut generation = 2;
        if active {
            if remaining == 1 {
                let mut media = Media::new(&mut chip).unwrap();
                let (mut d, mut p) = ([0; DESCRIPTOR], [0; PAGE]);
                let mut store = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
                Boot::begin(&mut store, generation, &mut d, &mut p).unwrap();
                generation += 1;
            }
            live(&mut chip, 3);
            generation += 1;
        }
        // Shift both roots by an even amount, preserving bank parity and lineage.
        let shift = u64::MAX - remaining - generation;
        assert_eq!(shift % 2, 0);
        for page in chip.pages.values_mut().filter(|p| &p[..4] == b"M1RT") {
            let old = u64::from_le_bytes(page[32..40].try_into().unwrap());
            page[32..40].copy_from_slice(&(old + shift).to_le_bytes());
            let crc = atomfast_core::afm::page_crc(page);
            page[60..64].copy_from_slice(&crc.to_le_bytes());
        }
        let before = chip.n;
        let mut media = Media::new(&mut chip).unwrap();
        let (mut d, mut m, mut p) = ([0; DESCRIPTOR], [0; PAGE], [0; PAGE]);
        let mut pages = vec![PageSummary::default(); PAGES];
        let result = Journal::open(
            &mut media, FMT, ID, B, &mut pages, &mut d, &mut m, &mut p, |_| true, |_| true,
        );
        if active && remaining == 1 {
            let exhausted = matches!(result, Err(Failure::Storage(Error::Exhausted)));
            drop(result);
            assert_eq!(chip.n, before);
            assert!(exhausted);
        } else {
            assert_eq!(result.unwrap().generation(), u64::MAX);
        }
    }
}
