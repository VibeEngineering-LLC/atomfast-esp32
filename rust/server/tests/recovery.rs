use atomfast_server::witness::{Difference, Event, Journal};
use std::time::{SystemTime, UNIX_EPOCH};
use std::{env, path::PathBuf, process};

fn row(seq: u8) -> ([u8; 176], [u8; 16]) {
    let mut r = [0; 176];
    r[..24].fill(9);
    r[24] = 1;
    r[32] = 1;
    r[44] = 1;
    r[45] = 1;
    r[46] = 128;
    r[48] = 1;
    r[52] = 1;
    r[56] = seq;
    r[109] = 1;
    r[110] = 64;
    (r, [0; 16])
}

fn key(seq: u64) -> [u8; 40] {
    let mut k = [0; 40];
    k[..24].fill(9);
    k[24..28].copy_from_slice(&1u32.to_le_bytes());
    k[28..36].copy_from_slice(&seq.to_le_bytes());
    k[36..].copy_from_slice(&1u32.to_le_bytes());
    k
}

fn restored(tag: &str) -> Journal {
    let root = env::var_os("AF_WITNESS_TEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(env::temp_dir);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = root.join(format!("recovery-{tag}-{}-{stamp}", process::id()));
    let mut j = Journal::create(&path, [1; 24], [2; 24], 12).unwrap();
    j.append(Event::Register {
        generation: 12,
        instance: [9; 24],
    })
    .unwrap();
    for (record, clock) in [41, 42, 43].map(row) {
        j.append(Event::RawVersion {
            generation: 12,
            record,
            clock,
        })
        .unwrap();
    }
    j.append(Event::Restore {
        expected: 12,
        operation: [7; 24],
    })
    .unwrap();
    assert_eq!(j.generation(), 13);
    j
}

#[test]
fn prior_generation_detects_missing_returned_and_changed_row() {
    let j = restored("prior");
    let missing = j.reconcile(12, [41, 42].map(row)).unwrap();
    assert!(matches!(missing.as_slice(), [Difference::Missing(k)] if *k == key(43)));
    assert!(j.reconcile(12, [41, 42, 43].map(row)).unwrap().is_empty());
    let (mut record, clock) = row(43);
    record[121] = 1;
    let changed = j
        .reconcile(12, [row(41), row(42), (record, clock)])
        .unwrap();
    assert!(matches!(changed.as_slice(), [Difference::Changed(k)] if *k == key(43)));
}

#[test]
fn extra_key_is_a_difference_but_duplicate_is_an_error() {
    let j = restored("extra");
    let extra = j.reconcile(12, [41, 42, 43, 44].map(row)).unwrap();
    assert!(matches!(extra.as_slice(), [Difference::Extra(k)] if *k == key(44)));
    assert!(j.reconcile(12, [41, 42, 43, 43].map(row)).is_err());
}

#[test]
fn eviction_requires_two_matching_copies_in_the_original_generation() {
    use atomfast_core::loss::{Interval, Role, RESTORE_UNCERTAIN, TIMED};
    use atomfast_server::witness::Review::*;
    let j = restored("evicted");
    let loss = Interval {
        stream: 1,
        boot: 0,
        start_us: 0,
        end_us: 0,
        first: 43,
        version: 1,
        basis: 1,
        attempt: 0,
        flags: RESTORE_UNCERTAIN,
        role: Role::Independent,
        additional: 0,
    };
    let check = |g, v: Interval, rows: Vec<_>| {
        j.review_eviction([1; 24], g, [9; 24], &v.encode().unwrap(), rows)
    };
    assert_eq!(check(12, loss, vec![row(43)]).unwrap(), Confirmed);
    assert_eq!(check(12, loss, vec![]).unwrap(), JournalOnly);
    assert_eq!(check(13, loss, vec![row(43)]).unwrap(), CatalogOnly);
    assert_eq!(
        check(12, Interval { first: 44, ..loss }, vec![row(43)]).unwrap(),
        Unproven
    );
    assert_eq!(
        check(12, Interval { version: 2, ..loss }, vec![row(43)]).unwrap(),
        Unproven
    );
    assert_eq!(
        check(
            12,
            Interval {
                flags: TIMED,
                boot: 1,
                ..loss
            },
            vec![row(43)]
        )
        .unwrap(),
        Conflict
    );
    let mut wrong = row(43);
    wrong.1[0] = 1;
    assert_eq!(check(12, loss, vec![wrong]).unwrap(), Conflict);
    assert!(check(12, loss, vec![row(43), row(43)]).is_err());
    assert!(check(
        12,
        Interval {
            additional: 1,
            ..loss
        },
        vec![row(43)]
    )
    .is_err());
    assert!(check(14, loss, vec![]).is_err());
    let mut input = loss.encode().unwrap();
    assert!(j
        .review_eviction([3; 24], 12, [9; 24], &input, [row(43)])
        .is_err());
    input[28] ^= 1;
    assert!(j
        .review_eviction([1; 24], 12, [9; 24], &input, [row(43)])
        .is_err());
}
