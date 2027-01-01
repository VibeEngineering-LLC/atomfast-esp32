use atomfast_core::{
    exchange::Operation,
    fragment::{Fragment, Key, Object},
    loss::{Interval, Role, RESTORE_UNCERTAIN},
};
use atomfast_server::afq::{Snapshot, Source};
use sha2::{Digest, Sha256};

fn parts(kind: u8, id: u64, data: &[u8]) -> Vec<Fragment> {
    parts_at(kind, id, data, 3)
}
fn parts_at(kind: u8, id: u64, data: &[u8], revision: u64) -> Vec<Fragment> {
    let obj = Object::new(
        Key {
            instance: [7; 24],
            kind,
            id,
            revision,
            dictionary: 1,
            source: 1,
        },
        data,
    )
    .unwrap();
    (0..obj.count())
        .map(|i| obj.part(i as u32, Operation::Insert).unwrap())
        .collect()
}
fn put(b: &mut [u8], at: usize, v: u64) {
    b[at..at + 8].copy_from_slice(&v.to_le_bytes());
}
fn inputs() -> ([u8; 2944], Vec<Fragment>, [Source; 2]) {
    let mut b = [0; 2944];
    b[..8].copy_from_slice(b"AFQ1\x01\0\0\0");
    b[8..32].fill(7);
    for (at, n) in [
        (32, 3),
        (48, 1),
        (56, 2),
        (64, 1),
        (80, 5),
        (192, 2),
        (232, 1),
        (240, 4),
        (384, 2),
        (432, 1),
        (1936, 1),
        (2448, 1),
    ] {
        put(&mut b, at, n);
    }
    b[128] = 136;
    b[132] = 2;
    let sources = [
        Source {
            index: 1,
            instance: [9; 24],
            stream: 1,
            event: false,
            dependencies: 0,
        },
        Source {
            index: 3,
            instance: [9; 24],
            stream: 2,
            event: true,
            dependencies: 1,
        },
    ];
    let mut h = Sha256::new();
    for s in sources {
        h.update(u64::from(s.index).to_le_bytes());
        h.update(s.instance);
        h.update(s.stream.to_le_bytes());
    }
    b[160..192].copy_from_slice(&h.finalize());
    let mut rows = vec![];
    let mut h = Sha256::new();
    for i in 1..=2 {
        let raw = Interval {
            stream: 1,
            boot: 0,
            start_us: 0,
            end_us: 0,
            first: i,
            version: 1,
            basis: 10 + i,
            attempt: 0,
            flags: RESTORE_UNCERTAIN,
            role: Role::Independent,
            additional: 0,
        }
        .encode()
        .unwrap();
        rows.extend(parts(16, i, &raw));
        h.update(raw);
    }
    b[200..232].copy_from_slice(&h.finalize());
    (b, rows, sources)
}
#[test]
fn snapshot_cross_checks_all_fragments_sources_and_loss_counts() {
    let (b, mut rows, sources) = inputs();
    let mut summary = parts(15, 1, &b);
    summary.reverse();
    rows.reverse();
    let snap = Snapshot::verify(&summary, &rows, &sources).unwrap();
    assert_eq!(snap.revision(), 3);
    assert_eq!(snap.intervals()[0].first, 1);
    assert!(Snapshot::verify(&summary[1..], &rows, &sources).is_none());
    assert!(Snapshot::verify(&summary, &rows[1..], &sources).is_none());
    assert!(Snapshot::verify(&summary, &[rows[0].clone(), rows[0].clone()], &sources).is_none());
    assert!(Snapshot::verify(&summary, &rows, &sources[..1]).is_none());
    for offset in [
        0, 4, 8, 32, 48, 56, 64, 72, 80, 88, 96, 128, 132, 136, 160, 192, 200, 232, 240, 248, 256,
        384, 408, 1920, 1936, 2432, 2448, 2943,
    ] {
        let mut bad = b;
        bad[offset] ^= 1;
        assert!(
            Snapshot::verify(&parts(15, 1, &bad), &rows, &sources).is_none(),
            "offset {offset}"
        );
    }
    let mut mixed = summary.clone();
    let mut changed = b;
    changed[2000] = 1;
    mixed[4] = parts(15, 1, &changed)[10].clone();
    assert!(Snapshot::verify(&mixed, &rows, &sources).is_none());
    let mut bad = rows[0].encode();
    bad[56] = 4;
    assert!(Snapshot::verify(
        &summary,
        &[Fragment::decode(&bad).unwrap(), rows[1].clone()],
        &sources
    )
    .is_none());
}

#[test]
fn all_64_sources_and_a_range_overlap_with_fresh_hashes() {
    let (mut b, mut rows, _) = inputs();
    let mut sources = vec![];
    let mut h = Sha256::new();
    for index in 1..=64u8 {
        let s = Source {
            index,
            instance: [9; 24],
            stream: u32::from(index),
            event: index == 3,
            dependencies: u64::from(index == 3),
        };
        h.update(u64::from(index).to_le_bytes());
        h.update(s.instance);
        h.update(s.stream.to_le_bytes());
        sources.push(s);
    }
    b[160..192].copy_from_slice(&h.finalize());
    put(&mut b, 80, 0);
    b[128] = 8;
    b[132] = 64;
    let snap = Snapshot::verify(&parts(15, 1, &b), &rows, &sources).unwrap();
    assert_eq!(snap.bytes(), &b);
    let mut v = Interval::decode(rows[0].payload().try_into().unwrap()).unwrap();
    v.additional = 1;
    rows[0] = parts(16, 1, &v.encode().unwrap()).remove(0);
    put(&mut b, 56, 3);
    put(&mut b, 384, 3);
    for (first, ok) in [(1, false), (3, true)] {
        v.first = first;
        rows[0] = parts(16, 1, &v.encode().unwrap()).remove(0);
        let mut digest = Sha256::new();
        for f in &rows {
            digest.update(f.payload());
        }
        b[200..232].copy_from_slice(&digest.finalize());
        assert_eq!(
            Snapshot::verify(&parts(15, 1, &b), &rows, &sources).is_some(),
            ok
        );
    }
}
#[test]
fn partial_snapshot_cannot_leak_a_disabled_dependency() {
    let (mut b, rows, mut sources) = inputs();
    sources[1].dependencies = 2;
    put(&mut b, 2448, 2);
    assert!(Snapshot::verify(&parts(15, 1, &b), &rows, &sources).is_none());
    let (mut b, rows, sources) = inputs();
    put(&mut b, 248, 4);
    b[260] = 3;
    put(&mut b, 440, 87);
    put(&mut b, 448, 98);
    assert!(Snapshot::verify(&parts(15, 1, &b), &rows, &sources).is_some());
    put(&mut b, 440, 99);
    assert!(Snapshot::verify(&parts(15, 1, &b), &rows, &sources).is_none());
}

mod flash {
    include!("../../gateway/tests/support/flash.rs");
}

#[test]
fn flash_to_receiver_keeps_one_loss_generation() {
    use atomfast_gateway::{
        afm_store::{
            events::Event, loss_store::export::Export, status::Binding, Store, DESCRIPTOR,
        },
        media::{Media, PAGE},
        registration::Boot,
        volume::Volume,
    };
    use flash::{Chip, FMT, ID};
    let mut chip = Chip::default();
    let mut media = Media::new(&mut chip).unwrap();
    let (mut d, mut p, mut map) = ([0; DESCRIPTOR], [0; PAGE], [0; PAGE]);
    let binding = Binding {
        target: [0; 24],
        database_generation: 0,
        revision: 1,
        medium: [3; 16],
    };
    let volume = Volume {
        board: [2; 6],
        instance: ID,
        accounting_area: Some([7; 24]),
        binding,
    };
    volume.prepare(&mut media, &mut d, &mut p).unwrap();
    let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
    Boot::begin(&mut s, 1, &mut d, &mut p).unwrap();
    let mut buf = [0; 2944];
    macro_rules! append {
        ($n:expr) => {{
            append!(s, $n)
        }};
        ($store:ident,$n:expr) => {{
            let n = $n;
            let mut body = [0u8; 128];
            body[0] = 1;
            body[4] = 1;
            body[8] = 1;
            body[32..56].copy_from_slice(&ID);
            body[76] = 1;
            if n == 66 || n == 68 {
                body[0] = 5;
                body[4] = 5;
                body[56] = 1;
                body[77] = 5;
                body[88] = 1;
                if n == 68 {
                    body[32] ^= 1;
                }
            }
            $store
                .append_event(
                    $store.generation(),
                    Event {
                        next_seq: n,
                        dictionary_revision: 2,
                        mono_us: n * 100,
                        config_revision: 1,
                        payload: &body,
                    },
                    &mut d,
                    &mut map,
                    &mut p,
                    |_, _| true,
                )
                .unwrap();
        }};
    }
    assert!(Export::start(&mut s, [7; 24], 0, &mut buf, &mut d, &mut p).is_err());
    for n in 1..=2626 {
        append!(n);
    }
    assert!(
        Export::start(&mut s, [6; 24], 1, &mut buf, &mut d, &mut p).is_err(),
        "unregistered accounting area"
    );
    let mut x = Export::start(&mut s, [7; 24], 0, &mut buf, &mut d, &mut p).unwrap();
    assert!(!x.step(&mut s, &mut d, &mut p).unwrap());
    assert!(x.summary(&mut s, &mut d, &mut p).is_err());
    assert!(x.step(&mut s, &mut d, &mut p).unwrap());
    let mut rows = vec![];
    for i in 1..=64 {
        let (encoded, ctx) = x.detail(&mut s, i, &mut d, &mut p).unwrap();
        assert_eq!(ctx, [0; 72]);
        let obj = Object::new(
            Key {
                kind: 16,
                id: i,
                instance: [7; 24],
                revision: x.revision(),
                dictionary: 1,
                source: 1,
            },
            &encoded,
        )
        .unwrap();
        rows.push(obj.part(0, Operation::Insert).unwrap());
    }
    assert!(x.detail(&mut s, 0, &mut d, &mut p).is_err());
    assert!(x.detail(&mut s, 65, &mut d, &mut p).is_err());
    let key = Key {
        kind: 15,
        id: 1,
        instance: [7; 24],
        revision: x.revision(),
        dictionary: 1,
        source: 1,
    };
    let obj = Object::new(key, x.summary(&mut s, &mut d, &mut p).unwrap()).unwrap();
    let summary: Vec<_> = (0..15)
        .map(|i| obj.part(i, Operation::Insert).unwrap())
        .collect();
    let sources = [
        Source {
            index: 1,
            instance: ID,
            stream: 1,
            event: false,
            dependencies: 0,
        },
        Source {
            index: 2,
            instance: ID,
            stream: 8,
            event: true,
            dependencies: 0,
        },
    ];
    let snap = Snapshot::verify(&summary, &rows, &sources).unwrap();
    assert_eq!(snap.intervals().len(), 64);
    assert_eq!(snap.intervals()[63].first, 64);
    assert_eq!(snap.revision(), x.revision());
    assert_eq!(snap.area(), [7; 24]);
    let expected = *snap.bytes();
    let old = x.revision();
    s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
    assert_eq!(*x.summary(&mut s, &mut d, &mut p).unwrap(), expected);
    assert!(Export::start(&mut s, ID, 1, &mut buf, &mut d, &mut p).is_err());
    assert!(Export::start(&mut s, [7; 24], 4, &mut buf, &mut d, &mut p).is_err());
    let mut x = Export::start(&mut s, [7; 24], 0, &mut buf, &mut d, &mut p).unwrap();
    while !x.step(&mut s, &mut d, &mut p).unwrap() {}
    assert_eq!(*x.summary(&mut s, &mut d, &mut p).unwrap(), expected);
    let mut other = [0; 2944];
    let mut interrupted = Export::start(&mut s, [7; 24], 0, &mut other, &mut d, &mut p).unwrap();
    assert!(!interrupted.step(&mut s, &mut d, &mut p).unwrap());
    append!(2627);
    assert!(interrupted.step(&mut s, &mut d, &mut p).is_err());
    assert!(x.detail(&mut s, 1, &mut d, &mut p).is_err());
    assert!(x.summary(&mut s, &mut d, &mut p).is_err());
    let next = Export::start(&mut s, [7; 24], 0, &mut buf, &mut d, &mut p).unwrap();
    assert!(next.revision() > old);
    use atomfast_gateway::afm_store::loss_store::export::{Access, Delivery};
    // The only debts here are events. A forbidden dependency blocks them.
    let access = Access {
        epoch: 1,
        eligible: 2,
        debt: 2,
        dependencies: 0,
        full_due: false,
        dictionary: 1,
    };
    let state = s.loss_debt(&mut d, &mut p).unwrap();
    assert_eq!((state.pending, state.changed, state.pinned), (2, 0, 0));
    let before = s.generation();
    assert!(Delivery::reserve(
        &mut s,
        [7; 24],
        Access {
            dependencies: 1,
            ..access
        },
        &mut buf,
        &mut d,
        &mut p
    )
    .is_err());
    assert_eq!(before, s.generation());
    let mut tx = Delivery::reserve(&mut s, [7; 24], access, &mut buf, &mut d, &mut p).unwrap();
    while !tx.step(&mut s, Some(access), &mut d, &mut p).unwrap() {}
    let context = tx
        .context_for_detail(&mut s, Some(access), 1, Operation::Insert, &mut d, &mut p)
        .unwrap();
    let mut details = vec![];
    for i in 1..=65 {
        let (part, context) = tx
            .detail(&mut s, Some(access), i, Operation::Insert, &mut d, &mut p)
            .unwrap();
        assert_eq!(context, [0; 72]);
        details.push(part);
    }
    let mut parts = vec![];
    for i in 0..15 {
        parts.push(
            tx.part(&mut s, Some(access), i, Operation::Insert, &mut d, &mut p)
                .unwrap(),
        );
    }
    let selected = Snapshot::verify_with_contexts(
        &parts,
        &details,
        &[context],
        &[Source {
            dependencies: 0,
            ..sources[1]
        }],
    )
    .unwrap();
    let pin = s.loss_debt(&mut d, &mut p).unwrap();
    assert_eq!(
        (pin.pending, pin.changed, pin.pinned),
        (2, 0, selected.revision())
    );
    assert_eq!(selected.bytes()[128], 128);
    assert_eq!(selected.bytes()[80], 2);
    assert_eq!(selected.bytes()[384..408], [0; 24]);
    assert_eq!(selected.bytes()[136..160], [0; 24]);
    assert!(selected.revision() > old);
    assert!(tx
        .part(&mut s, None, 0, Operation::Verify, &mut d, &mut p)
        .is_err());
    assert!(tx
        .part(&mut s, Some(access), 1, Operation::Verify, &mut d, &mut p)
        .is_err());
    s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
    let all = Access {
        eligible: 3,
        epoch: 2,
        ..access
    };
    let mut tx = Delivery::reserve(&mut s, [7; 24], all, &mut buf, &mut d, &mut p).unwrap();
    while !tx.step(&mut s, Some(all), &mut d, &mut p).unwrap() {}
    let part = tx
        .part(&mut s, Some(all), 0, Operation::Verify, &mut d, &mut p)
        .unwrap();
    assert!(part.key().revision > selected.revision());
    assert_eq!(part.payload()[128] & 128, 0);
    assert_eq!(part.payload()[132], 2);
    assert!(tx
        .detail(&mut s, Some(access), 1, Operation::Verify, &mut d, &mut p)
        .is_err());
    assert!(tx
        .detail(&mut s, Some(all), 1, Operation::Verify, &mut d, &mut p)
        .is_err());

    let mut rollback = chip.clone();
    let mut old_media = Media::new(&mut rollback).unwrap();
    let mut old_store = Store::mount(&mut old_media, FMT, ID, &mut p, |_| true).unwrap();
    let mut media = Media::new(&mut chip).unwrap();
    let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
    let mut tx = Delivery::reserve(&mut s, [7; 24], all, &mut buf, &mut d, &mut p).unwrap();
    while !tx.step(&mut s, Some(all), &mut d, &mut p).unwrap() {}
    let frozen = tx
        .part(&mut s, Some(all), 12, Operation::Verify, &mut d, &mut p)
        .unwrap();
    assert_ne!(frozen.digest(), part.digest());
    assert!(frozen.key().revision > part.key().revision);
    assert!(
        tx.part(
            &mut old_store,
            Some(all),
            0,
            Operation::Insert,
            &mut d,
            &mut p
        )
        .is_err(),
        "pre-reservation root must not authorize transfer"
    );
    assert!(tx
        .part(&mut s, Some(all), 0, Operation::Insert, &mut d, &mut p)
        .is_err());

    append!(s, 2628);
    append!(s, 2629);
    s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
    let state = s.loss_debt(&mut d, &mut p).unwrap();
    assert_eq!((state.pending, state.changed), (2, 2));
    let mut resumed = Delivery::resume(&mut s, [7; 24], all, &mut buf, &mut d, &mut p).unwrap();
    while !resumed.step(&mut s, Some(all), &mut d, &mut p).unwrap() {}
    let restored = resumed
        .part(&mut s, Some(all), 12, Operation::Verify, &mut d, &mut p)
        .unwrap();
    assert_eq!(&restored.payload()[40..48], &0u64.to_le_bytes());
    assert_eq!(restored.encode(), frozen.encode());
    let old_counts = resumed
        .part(&mut s, Some(all), 9, Operation::Verify, &mut d, &mut p)
        .unwrap();
    assert_eq!(&old_counts.payload()[128..136], &65u64.to_le_bytes());
    assert!(resumed
        .detail(&mut s, Some(all), 66, Operation::Verify, &mut d, &mut p)
        .is_err());
    let before = s.generation();
    assert!(
        Delivery::reserve(&mut s, [7; 24], access, &mut buf, &mut d, &mut p).is_err(),
        "lost raw dependency must survive a later unrelated event and remount"
    );
    assert_eq!(s.generation(), before);
    let linked = Access {
        dependencies: 1,
        ..all
    };
    let mut tx = Delivery::reserve(&mut s, [7; 24], linked, &mut buf, &mut d, &mut p).unwrap();
    while !tx.step(&mut s, Some(linked), &mut d, &mut p).unwrap() {}
    let f = tx
        .part(&mut s, Some(linked), 12, Operation::Insert, &mut d, &mut p)
        .unwrap();
    assert_eq!(&f.payload()[40..48], &1u64.to_le_bytes());
    append!(s, 2630);
    assert!(
        Delivery::reserve(&mut s, [7; 24], linked, &mut buf, &mut d, &mut p).is_err(),
        "foreign instance cannot be treated as local"
    );
    let raw = Access {
        eligible: 1,
        debt: 1,
        dependencies: u64::MAX,
        ..all
    };
    assert_eq!(s.event_loss_dependencies(&mut d, &mut p).unwrap(), u64::MAX);
    let mut tx = Delivery::reserve(&mut s, [7; 24], raw, &mut buf, &mut d, &mut p).unwrap();
    while !tx.step(&mut s, Some(raw), &mut d, &mut p).unwrap() {}
    let parts: Vec<_> = (0..15)
        .map(|i| {
            tx.part(&mut s, Some(raw), i, Operation::Insert, &mut d, &mut p)
                .unwrap()
        })
        .collect();
    let raw_only = Snapshot::verify(&parts, &[], &sources[..1]).unwrap();
    assert_eq!(raw_only.bytes()[80], 1);
    assert_eq!(&raw_only.bytes()[2440..2448], &[0; 8]);
}

fn events_snapshot(rev: u64, partial: bool, counts: [u64; 2], unpaid: [u64; 2]) -> Snapshot {
    let mut b = [0; 2944];
    b[..8].copy_from_slice(b"AFQ1\x01\0\0\0");
    b[8..32].fill(7);
    let mask = u64::from(counts[0] > 0) + 2 * u64::from(counts[1] > 0);
    let total = counts.iter().sum::<u64>();
    for (at, v) in [
        (32, rev),
        (48, total),
        (64, total),
        (232, unpaid.iter().sum()),
        (240, mask),
    ] {
        put(&mut b, at, v);
    }
    b[128] = 8;
    if partial {
        b[128] |= 128;
        put(&mut b, 80, mask);
    }
    let mut sources = Vec::new();
    let mut h = Sha256::new();
    for i in 0..2 {
        if counts[i] == 0 {
            continue;
        }
        let s = Source {
            index: i as u8 + 1,
            instance: [9; 24],
            stream: i as u32 + 8,
            event: true,
            dependencies: 0,
        };
        h.update(u64::from(s.index).to_le_bytes());
        h.update(s.instance);
        h.update(s.stream.to_le_bytes());
        sources.push(s);
        put(&mut b, 384 + 24 * i, counts[i]);
        put(&mut b, 1920 + 8 * i, unpaid[i]);
    }
    b[132] = sources.len() as u8;
    b[160..192].copy_from_slice(&h.finalize());
    b[200..232].copy_from_slice(&Sha256::digest([]));
    Snapshot::verify(&parts_at(15, 1, &b, rev), &[], &sources).unwrap()
}
#[test]
fn replay_keeps_latest_visible_row_and_its_own_unconfirmed_count() {
    use atomfast_server::afq::Replay;
    for i in 0..2 {
        for j in 0..2 {
            let mut old = [0, 0];
            old[j] = 1;
            let first = events_snapshot(1, false, [1, 1], old);
            let mut updated = [0, 0];
            updated[i] = 2;
            let mut due = [0, 0];
            due[i] = 1;
            let second = events_snapshot(2, true, updated, due);
            let mut final_due = old;
            final_due[i] = 1;
            let mut all = [1, 1];
            all[i] = 2;
            let last = events_snapshot(3, false, all, final_due);
            for order in [[&first, &second, &first], [&second, &second, &first]] {
                let r = Replay::restore([7; 24], order).unwrap();
                let v = r.visible(3);
                assert_eq!(
                    (v.events, v.unconfirmed, v.mixed(), v.full_flags.is_some()),
                    (3, 1 + u128::from(i != j), true, false)
                );
                assert_eq!(v.rows.iter().map(|r| r.without_detail).sum::<u64>(), 3);
                let restricted = r.visible(1 << i);
                assert_eq!(
                    (
                        restricted.events,
                        restricted.unconfirmed,
                        restricted.full_flags.is_some()
                    ),
                    (2, 1, false)
                );
                assert_eq!(restricted.rows.len(), 1);
                assert_eq!(restricted.rows[0].revision, 2);
                let r = Replay::restore([7; 24], [&last, &second, &first]).unwrap();
                assert_eq!(r.visible(3).full_flags, Some(8));
                let v = r.visible(3);
                assert_eq!(
                    (v.events, v.unconfirmed, v.mixed(), v.full_flags.is_some()),
                    (3, 1 + u128::from(i != j), false, true)
                );
            }
            let conflict = events_snapshot(1, false, [2, 1], old);
            assert!(Replay::restore([7; 24], [&first, &last, &conflict]).is_none());
            assert!(Replay::restore([8; 24], [&first]).is_none());
        }
    }
    let (b, rows, sources) = inputs();
    let s = Snapshot::verify(&parts(15, 1, &b), &rows, &sources).unwrap();
    let r = Replay::restore([7; 24], [&s]).unwrap();
    assert!(r.visible(4).rows.is_empty());
    assert_eq!(r.visible(5).measurements, 2);
    assert_eq!(r.visible(5).rows[0].intervals.len(), 2);
    assert!(r.visible(5).full_flags.is_none());
    assert_eq!(r.visible(5).rows[1].without_detail, 1);
}

#[test]
fn pinned_snapshot_survives_restart_and_rejects_substitution() {
    use atomfast_server::{
        afq::Replay,
        witness::{Controlled, Journal},
    };
    let root = std::env::var_os("AF_WITNESS_TEST_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let file = root.join(format!(
        "accounting-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let pin = file.with_extension("pin");
    let target = [4; 24];
    let id = [5; 24];
    let head = Journal::create(&file, target, id, 7).unwrap().head();
    let mut c = Controlled::enroll(&pin, &file, target, id, 7, head).unwrap();
    let (b, rows, sources) = inputs();
    let s = Snapshot::verify(&parts(15, 1, &b), &rows, &sources).unwrap();
    assert!(c.record_snapshot(&s).is_err());
    assert_eq!(head, c.head());
    let summary = parts(15, 1, &b);
    let verify = |ctx: &[Fragment]| Snapshot::verify_with_contexts(&summary, &rows, ctx, &sources);
    let ctx = parts(17, 1, &[0; 72]);
    assert!(verify(&[]).is_none());
    assert!(verify(&[ctx[0].clone(), ctx[0].clone()]).is_none());
    assert!(verify(&parts_at(17, 1, &[0; 72], 4)).is_none());
    assert!(verify(&parts(17, 2, &[0; 72])).is_none());
    let mut assigned = [1; 72];
    put(&mut assigned, 64, 0);
    let other = verify(&parts(17, 1, &assigned)).unwrap();
    put(&mut assigned, 48, 0);
    assert!(verify(&parts(17, 1, &assigned)).is_none());
    let s = verify(&ctx).unwrap();
    assert!(Replay::restore([7; 24], [&s, &other]).is_none());
    let n = c.record_snapshot(&s).unwrap();
    let end = c.head();
    assert_ne!(head, end);
    drop(c);
    let mut c = Controlled::open(&pin, &file, target, id, 7).unwrap();
    assert!(c.record_snapshot(&other).is_err());
    assert_eq!(c.record_snapshot(&s).unwrap(), n);
    assert!(c
        .record_snapshot(&events_snapshot(3, false, [1, 1], [1, 0]))
        .is_err());
    assert_eq!(end, c.head());
    assert!(c.snapshots([6; 24]).unwrap().is_empty());
    let history = c.snapshots([7; 24]).unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].bytes(), s.bytes());
    assert_eq!(history[0].contexts().unwrap(), &[[0; 72]]);
    let replay = Replay::restore([7; 24], &history).unwrap();
    let v = replay.visible(5);
    assert_eq!((v.events, v.measurements, v.unconfirmed), (1, 2, 1));
    assert_eq!(v.rows[0].intervals[1].first, 2);
    drop(c);
    // Replay the durable prefix before the final block and its intent.
    let truncate = |p: &std::path::Path, n: u64| {
        let f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
        f.set_len(f.metadata().unwrap().len() - n).unwrap();
    };
    truncate(&file, 256);
    truncate(&pin, 130);
    let mut c = Controlled::open(&pin, &file, target, id, 7).unwrap();
    assert!(c.snapshots([7; 24]).unwrap().is_empty());
    assert_eq!(c.record_snapshot(&s).unwrap(), n);
    assert_eq!(c.head(), end);
    assert_eq!(c.snapshots([7; 24]).unwrap().len(), 1);

    drop(c);
    let mut journal = Journal::open(&file, target, id, end).unwrap();
    journal
        .append(atomfast_server::witness::Event::Restore {
            expected: 7,
            operation: [2; 24],
        })
        .unwrap();
    let next = journal.head();
    drop(journal);
    let mut c =
        Controlled::enroll(&file.with_extension("next"), &file, target, id, 8, next).unwrap();
    assert_eq!(c.snapshots([7; 24]).unwrap().len(), 1);
    assert!(c
        .record_snapshot(&events_snapshot(3, false, [1, 1], [1, 0]))
        .is_err());
    assert_eq!(c.head(), next);
    assert!(c.record_snapshot(&s).unwrap() > n);
    assert_eq!(c.snapshots([7; 24]).unwrap().len(), 1);
    let new = events_snapshot(4, true, [0, 2], [0, 1]);
    // Index 2 was absent from the previous partial snapshot.
    c.record_snapshot(&new).unwrap();
    let history = c.snapshots([7; 24]).unwrap();
    let replay = Replay::restore([7; 24], &history).unwrap();
    let v = replay.visible(7);
    assert!(v.mixed());
    assert_eq!((v.events, v.measurements, v.unconfirmed), (3, 2, 2));
}

#[test]
#[ignore = "fresh isolated PostgreSQL 17 with AFQ1 fixture"]
fn journal_rebuilds_postgres() {
    use atomfast_server::{
        witness::{Controlled, Journal},
        worker::Queue,
    };
    use std::process::Command;
    let db = std::env::var("AF_TEST_PG_DATABASE").unwrap();
    assert!(db
        .strip_prefix("af_accept_09_flow_")
        .is_some_and(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit())));
    let id = std::env::var("AF_TEST_PG_CONTAINER").unwrap();
    let root = std::path::PathBuf::from(std::env::var_os("AF_WITNESS_TEST_DIR").unwrap());
    let log = root.join("pg.afw");
    let pin = root.join("pg.pins");
    let target = [1; 24];
    let book = [8; 24];
    let area = [7; 24];
    let head = Journal::create(&log, target, book, 5).unwrap().head();
    let mut c = Controlled::enroll(&pin, &log, target, book, 5, head).unwrap();
    let detailed = std::env::var_os("AF_TEST_PG_DETAIL").is_some();
    if detailed {
        let (b, rows, sources) = inputs();
        let snapshot = Snapshot::verify_with_contexts(
            &parts(15, 1, &b),
            &rows,
            &parts(17, 1, &[0; 72]),
            &sources,
        )
        .unwrap();
        c.record_snapshot(&snapshot).unwrap();
    } else {
        c.record_snapshot(&events_snapshot(1, false, [1, 1], [0, 1]))
            .unwrap();
    }
    drop(c);
    let mut c = Controlled::open(&pin, &log, target, book, 5).unwrap();
    let start = || {
        Queue::start(Command::new("docker").args([
            "--context",
            "desktop-linux",
            "exec",
            "-i",
            &id,
            "psql",
            "-d",
            &db,
            "-c",
            "SET SESSION AUTHORIZATION af_witness_probe",
        ]))
        .unwrap()
    };
    let inspect = |query: &str, expected: &str| {
        let out = Command::new("docker")
            .args([
                "--context",
                "desktop-linux",
                "exec",
                "-i",
                &id,
                "psql",
                "-XAt",
                "-v",
                "ON_ERROR_STOP=1",
                "-d",
                &db,
                "-c",
                query,
            ])
            .output()
            .unwrap();
        assert!(out.status.success());
        assert_eq!(String::from_utf8(out.stdout).unwrap().trim(), expected);
    };
    let mut q = start();
    if detailed {
        assert_eq!(q.restore_accounting(&c, [7; 24], 0, 6, area, 4).unwrap(), 0);
        assert_eq!(q.restore_accounting(&c, [7; 24], 0, 6, area, 5).unwrap(), 2);
        inspect("SELECT stream_index,revision,total,unconfirmed,without_detail,length(body),atomfast.le(body,62,8) FROM atomfast.accounting_latest ORDER BY 1","1|3|2|0|0|216|0\n3|3|1|1|1|88|1");
        inspect("SELECT atomfast.le(body,116,8),atomfast.le(body,180,8),atomfast.le(body,128,8),atomfast.le(body,192,8) FROM atomfast.accounting_latest WHERE stream_index=1","1|2|11|12");
        return;
    }
    assert!(q.restore_accounting(&c, [6; 24], 0, 6, area, 3).is_err());
    assert!(q.restore_accounting(&c, [7; 24], 0, 5, area, 3).is_err());
    inspect("SELECT count(*) FROM atomfast.accounting_latest", "0");
    assert_eq!(q.restore_accounting(&c, [7; 24], 0, 6, area, 1).unwrap(), 1);
    assert_eq!(q.restore_accounting(&c, [7; 24], 0, 6, area, 3).unwrap(), 2);
    c.record_snapshot(&events_snapshot(2, true, [2, 0], [1, 0]))
        .unwrap();
    drop(c);
    let c = Controlled::open(&pin, &log, target, book, 5).unwrap();
    for _ in 0..2 {
        assert_eq!(q.restore_accounting(&c, [7; 24], 0, 6, area, 3).unwrap(), 2);
    }
    inspect("SELECT stream_index,revision,total,unconfirmed,without_detail FROM atomfast.accounting_latest ORDER BY 1","1|2|2|1|2\n2|1|1|1|1");
}

#[test]
fn same_basis_number_cannot_be_hidden_by_another_context() {
    let (mut summary, mut rows, sources) = inputs();
    let first = Interval::decode(rows[0].payload().try_into().unwrap()).unwrap();
    let mut second = Interval::decode(rows[1].payload().try_into().unwrap()).unwrap();
    for slot in [0u64, 1, 15] {
        second.basis = (slot << 56) | first.id();
        rows[1] = parts(16, 2, &second.encode().unwrap()).remove(0);
        let mut hash = Sha256::new();
        for row in &rows {
            hash.update(row.payload());
        }
        summary[200..232].copy_from_slice(&hash.finalize());
        assert!(
            Snapshot::verify(&parts(15, 1, &summary), &rows, &sources).is_none(),
            "slot {slot}"
        );
    }
}
