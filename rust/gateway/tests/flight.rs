#[path = "support/flash.rs"]
mod flash;

use atomfast_core::{
    afm::{Change, Slot, SLOTS},
    batch::Raw,
    exchange::{Attempt, Operation, Outcome, HEADER, ROW},
};
use atomfast_gateway::{
    afm_store::{
        batch::{Action, Batch, Held, Scratch},
        status::{self, Binding, Patch, State, Status},
        Edit, Store, DESCRIPTOR,
    },
    catalog::{self, Source},
    media::{Media, PAGE},
    registration,
};
use flash::{Chip, FMT, ID};

const BINDING: Binding = Binding {
    target: [1; 24],
    database_generation: 3,
    revision: 2,
    medium: [4; 16],
};
const SOURCE: Source = Source {
    device: 0x0123_4567_89ab,
    source_id: 17,
    config_revision: 3,
    dictionary_revision: 5,
    source_revision: 7,
};
const READY: Status = Status {
    state: State::Ready,
    internal: true,
    card: false,
    correction: true,
};

fn raw(seq: u64) -> Slot {
    let mut b = [0; 192];
    b[..24].copy_from_slice(&ID);
    b[24] = 1;
    b[28] = 1;
    b[32] = 1;
    b[36] = 1;
    b[40..48].copy_from_slice(&seq.to_le_bytes());
    b[48..56].copy_from_slice(&seq.to_le_bytes());
    b[56] = 1;
    b[64..72].copy_from_slice(&(seq * 2_000_000).to_le_bytes());
    b[80..88].copy_from_slice(&SOURCE.config_revision.to_le_bytes());
    b[93] = 1;
    b[94] = 64;
    b[105] = seq as u8;
    b[112] = 1;
    b[120..128].copy_from_slice(&SOURCE.source_id.to_le_bytes());
    if seq > 1 {
        b[128..136].copy_from_slice(&2_000_000u64.to_le_bytes());
    }
    b
}

fn seed(chip: &mut Chip, rows: &[Slot]) {
    let mut media = Media::new(chip).unwrap();
    let mut d = [0; DESCRIPTOR];
    let mut p = [0; PAGE];
    assert!(status::initialize(&mut d, BINDING));
    assert!(registration::initialize(&mut d, ID));
    assert!(catalog::initialize(&mut d));
    let mut store = Store::provision(&mut media, FMT, ID, &d, &mut p).unwrap();
    for (slot, original) in rows.iter().enumerate() {
        let g = store.generation();
        let change = Patch {
            slot,
            expected: Status::EMPTY,
            next: READY,
        };
        store
            .prepare_status(g, BINDING, &[change], &mut d, &mut p)
            .unwrap();
        if slot == 0 {
            // Both preparations start from the active root. Merge only the
            // disjoint catalog changes into the prepared status descriptor.
            let base = *store.active_descriptor(&mut p).unwrap();
            let mut next = base;
            assert_eq!(store.stage_source(g, SOURCE, &mut next, &mut p).unwrap(), 1);
            for i in 0..DESCRIPTOR {
                if next[i] != base[i] {
                    assert_eq!(d[i], base[i]);
                    d[i] = next[i];
                }
            }
        }
        let edit = Edit {
            page: (slot / SLOTS) as u16,
            index: slot % SLOTS,
            change: Change::Insert,
            slot: original,
        };
        store.commit(g, &[edit], &d, |_| true, &mut p).unwrap();
        store.restore(&mut p).unwrap();
    }
    assert!(store.source(1, &mut p).unwrap() == SOURCE);
}

#[test]
fn remount_preserves_applied_rows_and_abandons_unanswered_claim() {
    let rows: Vec<_> = (1..=128).map(raw).collect();
    let mut chip = Chip::default();
    seed(&mut chip, &rows);
    let mut media = Media::new(&mut chip).unwrap();
    let mut p = [0; PAGE];
    let mut d = [0; DESCRIPTOR];
    let mut pair = [[0; PAGE]; 2];
    let mut patches = std::array::from_fn(|_| Patch {
        slot: 0,
        expected: READY,
        next: READY,
    });
    macro_rules! work {
        () => {
            Scratch {
                page: &mut p,
                descriptor: &mut d,
                pair: &mut pair,
                patches: &mut patches,
            }
        };
    }
    let held: Vec<_> = rows
        .iter()
        .enumerate()
        .map(|(slot, r)| Held::local_raw(slot, r, SOURCE.source_revision).unwrap())
        .collect();
    let positions: Vec<_> = rows
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let item = Raw::local(
                r,
                SOURCE.dictionary_revision,
                SOURCE.source_revision,
                Operation::Insert,
            )
            .unwrap();
            assert!(item.body_valid());
            assert_eq!((item.position.stream, item.position.seq), (1, i as u64 + 1));
            item.position
        })
        .collect();
    let attempts = [0u8, 1].map(|worker| Attempt {
        target: BINDING.target,
        session: [2; 24],
        grant: [3; 24],
        attempt: [8 + worker; 24],
        database_generation: BINDING.database_generation,
        binding_revision: BINDING.revision,
        batch_generation: 7 + u64::from(worker),
        worker,
    });
    let batches = [0usize, 1].map(|i| Batch {
        binding: BINDING,
        attempt: &attempts[i],
        positions: &positions[64 * i..64 * (i + 1)],
        held: &held[64 * i..64 * (i + 1)],
    });
    let replies = batches.each_ref().map(|b| {
        let mut bytes = [0u8; HEADER + 64 * ROW];
        bytes[..HEADER].copy_from_slice(&b.attempt.response_header(64).unwrap());
        for (index, (entry, pos)) in bytes[HEADER..]
            .chunks_exact_mut(ROW)
            .zip(b.positions)
            .enumerate()
        {
            entry[60..64].copy_from_slice(&(index as u32).to_le_bytes());
            entry[..58].copy_from_slice(&pos.identity());
            entry[58] = Outcome::Stored as u8;
        }
        bytes
    });
    {
        let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
        for b in &batches {
            s.batch_step(
                s.generation(),
                b,
                Action::Claim,
                Some(b.attempt),
                || true,
                work!(),
            )
            .unwrap();
        }
        for slot in 0..128 {
            assert_eq!(
                s.status(BINDING, slot, true, &mut d, &mut p).unwrap().state,
                State::Sending
            );
        }
        let b = &batches[0];
        s.batch_step(
            s.generation(),
            b,
            Action::Reply(&replies[0]),
            Some(b.attempt),
            || true,
            work!(),
        )
        .unwrap();
        let done = s
            .batch_step(
                s.generation(),
                b,
                Action::Apply,
                Some(b.attempt),
                || true,
                work!(),
            )
            .unwrap();
        assert_eq!((done.phase, done.applied), (3, u64::MAX));
        for slot in 0..64 {
            assert_eq!(
                s.status(BINDING, slot, true, &mut d, &mut p).unwrap().state,
                State::Stored
            );
        }
        assert!(s.recover_local_batches(BINDING, work!()).is_err());
    }
    let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
    assert_eq!(s.recover_local_batches(BINDING, work!()).unwrap(), 2);
    assert_eq!(s.recover_local_batches(BINDING, work!()).unwrap(), 0);
    for (b, reply) in batches.iter().zip(&replies) {
        assert!(s
            .batch_step(
                s.generation(),
                b,
                Action::Reply(reply),
                Some(b.attempt),
                || true,
                work!()
            )
            .is_err());
    }
    for slot in 0..128 {
        assert!(
            s.status(BINDING, slot, true, &mut d, &mut p)
                .unwrap()
                .correction
        );
        let expected = if slot < 64 {
            State::Stored
        } else {
            State::Unknown
        };
        assert_eq!(
            s.status(BINDING, slot, true, &mut d, &mut p).unwrap().state,
            expected,
            "slot {slot}"
        );
    }
}

#[test]
fn lane_requires_source_and_verifies_only_the_unanswered_tail() {
    use atomfast_core::batch::{request_header, WIDTH};
    use atomfast_gateway::placement::{outbox::Lane, Directory, PageSummary, PAGES};

    let rows: Vec<_> = (1..=65).map(raw).collect();
    let mut chip = Chip::default();
    seed(&mut chip, &rows);
    let writes = chip.n;
    let mut pages = vec![PageSummary::default(); PAGES];
    let mut p = [0; PAGE];
    let mut statuses = [0; PAGE];
    let mut d = [0; DESCRIPTOR];
    let mut pair = [[0; PAGE]; 2];
    let mut patches = std::array::from_fn(|_| Patch {
        slot: 0,
        expected: READY,
        next: READY,
    });
    macro_rules! work {
        () => {
            Scratch {
                page: &mut p,
                descriptor: &mut d,
                pair: &mut pair,
                patches: &mut patches,
            }
        };
    }
    let attempt = |n: u8| Attempt {
        target: BINDING.target,
        session: [2; 24],
        grant: [3; 24],
        attempt: [8 + n; 24],
        database_generation: BINDING.database_generation,
        binding_revision: BINDING.revision,
        batch_generation: 7 + u64::from(n),
        worker: 0,
    };
    let mut lane = Lane::default();
    let a = attempt(0);
    {
        let mut media = Media::new(&mut chip).unwrap();
        let mut store = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
        let mut directory = Directory::start(&store, BINDING, &mut pages).unwrap();
        while !directory
            .rebuild(&mut store, &mut d, &mut statuses, &mut p)
            .unwrap()
        {}
        let generation = store.generation();
        assert_eq!(
            lane.start(
                &mut directory,
                &mut store,
                a,
                || Some(a),
                |_| false,
                work!()
            )
            .unwrap(),
            0
        );
        assert!(lane.take_request(Some(&a)).is_none());
        assert_eq!(store.generation(), generation);
    }
    assert_eq!(chip.n, writes);

    let mut media = Media::new(&mut chip).unwrap();
    let mut store = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
    let mut directory = Directory::start(&store, BINDING, &mut pages).unwrap();
    while !directory
        .rebuild(&mut store, &mut d, &mut statuses, &mut p)
        .unwrap()
    {}
    let mut reply = [0; HEADER + 64 * ROW];
    reply[..HEADER].copy_from_slice(&a.response_header(64).unwrap());
    for (n, count, operation) in [
        (0, 64, Operation::Insert),
        (1, 1, Operation::Insert),
        (2, 1, Operation::Verify),
    ] {
        let a = attempt(n);
        let chosen = lane
            .start(
                &mut directory,
                &mut store,
                a,
                || Some(a),
                |source| source == SOURCE,
                work!(),
            )
            .unwrap();
        assert_eq!(chosen, count);
        let request = lane.take_request(Some(&a)).unwrap();
        assert_eq!(request.len(), HEADER + count * WIDTH);
        assert_eq!(
            &request[..HEADER],
            &request_header(&a, count, request.len()).unwrap()
        );
        for (i, bytes) in request[HEADER..].chunks_exact(WIDTH).enumerate() {
            let item = Raw::decode(bytes).unwrap();
            assert!(item.valid_row());
            let slot = if n == 0 { i } else { 64 };
            let expected = Raw::local(
                &rows[slot],
                SOURCE.dictionary_revision,
                SOURCE.source_revision,
                operation,
            )
            .unwrap();
            assert_eq!(item.position, expected.position);
            assert_eq!(item.dictionary_revision, SOURCE.dictionary_revision);
            assert_eq!(item.slot, expected.slot);
            if n == 0 {
                let k = HEADER + i * ROW;
                reply[k..k + 58].copy_from_slice(&item.position.identity());
                reply[k + 58] = Outcome::Witnessed as u8;
                reply[k + 60..k + 64].copy_from_slice(&(i as u32).to_le_bytes());
            }
        }
        assert!(lane.take_request(Some(&a)).is_none());
        if n == 0 {
            lane.finish(
                &mut directory,
                &mut store,
                Some(&reply),
                || Some(a),
                work!(),
            )
            .unwrap();
        } else if n == 1 {
            lane.finish(&mut directory, &mut store, None, || None, work!())
                .unwrap();
        } else {
            break;
        }
        for slot in 0..65 {
            let status = store.status(BINDING, slot, true, &mut d, &mut p).unwrap();
            assert!(status.correction);
            let expected = if slot < 64 {
                State::Witnessed
            } else if n == 0 {
                State::Ready
            } else {
                State::Unknown
            };
            assert_eq!(status.state, expected, "pass {n}, slot {slot}");
        }
    }
}

#[test]
fn cuts_during_claim_and_recovery_never_strand_sending_or_apply_old_reply() {
    let original = raw(1);
    let mut base = Chip::default();
    seed(&mut base, &[original]);
    let a = Attempt {
        target: BINDING.target,
        session: [2; 24],
        grant: [3; 24],
        attempt: [8; 24],
        database_generation: BINDING.database_generation,
        binding_revision: BINDING.revision,
        batch_generation: 7,
        worker: 0,
    };
    let mut held = Held::local_raw(0, &original, SOURCE.source_revision).unwrap();
    let pos = Raw::local(
        &original,
        SOURCE.dictionary_revision,
        SOURCE.source_revision,
        Operation::Insert,
    )
    .unwrap()
    .position;
    let mut p = [0; PAGE];
    let mut d = [0; DESCRIPTOR];
    let mut pair = [[0; PAGE]; 2];
    let mut patches = std::array::from_fn(|_| Patch {
        slot: 0,
        expected: READY,
        next: READY,
    });
    macro_rules! work {
        () => {
            Scratch {
                page: &mut p,
                descriptor: &mut d,
                pair: &mut pair,
                patches: &mut patches,
            }
        };
    }
    let mut bytes = [0; HEADER + ROW];
    bytes[..HEADER].copy_from_slice(&a.response_header(1).unwrap());
    bytes[HEADER..HEADER + 58].copy_from_slice(&pos.identity());
    bytes[HEADER + 58] = Outcome::Witnessed as u8;
    held.digest[0] ^= 1;
    {
        let mut media = Media::new(&mut base).unwrap();
        let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
        let bad = Batch {
            binding: BINDING,
            attempt: &a,
            held: &[held],
            positions: &[pos],
        };
        assert!(s
            .batch_step(
                s.generation(),
                &bad,
                Action::Claim,
                Some(&a),
                || true,
                work!()
            )
            .is_err());
    }
    let b = Batch {
        binding: BINDING,
        attempt: &a,
        held: &[Held::local_raw(0, &original, SOURCE.source_revision).unwrap()],
        positions: &[pos],
    };
    for recovering in [false, true] {
        if recovering {
            let mut media = Media::new(&mut base).unwrap();
            let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
            for action in [Action::Claim, Action::Reply(&bytes)] {
                s.batch_step(s.generation(), &b, action, Some(&a), || true, work!())
                    .unwrap();
            }
        }
        base.n = 0;
        let writes = if recovering { 4 } else { 8 };
        for cut in 1..=writes {
            for limit in [0, 37, 2051, PAGE] {
                let mut chip = base.clone();
                chip.cut = cut;
                chip.limit = limit;
                {
                    let mut media = Media::new(&mut chip).unwrap();
                    let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
                    if recovering {
                        assert!(s.recover_local_batches(BINDING, work!()).is_err());
                    } else {
                        assert!(s
                            .batch_step(
                                s.generation(),
                                &b,
                                Action::Claim,
                                Some(&a),
                                || true,
                                work!()
                            )
                            .is_err());
                    }
                }
                assert_eq!(chip.n, cut);
                let mut media = Media::new(&mut chip).unwrap();
                let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
                if s.uncertain() {
                    assert!(cut >= writes - 1);
                    assert!(s.recover_local_batches(BINDING, work!()).is_err());
                    assert_eq!(chip.n, cut);
                    continue;
                }
                s.recover_local_batches(BINDING, work!()).unwrap();
                assert_eq!(s.recover_local_batches(BINDING, work!()).unwrap(), 0);
                let expected = if recovering || (cut == writes && limit == PAGE) {
                    State::Unknown
                } else {
                    State::Ready
                };
                assert_eq!(
                    s.status(BINDING, 0, true, &mut d, &mut p).unwrap().state,
                    expected
                );
                assert!(s
                    .batch_step(
                        s.generation(),
                        &b,
                        Action::Reply(&bytes),
                        Some(&a),
                        || true,
                        work!()
                    )
                    .is_err());
            }
        }
    }
}
