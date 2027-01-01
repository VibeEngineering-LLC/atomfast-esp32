use atomfast_server::witness::{Event, Journal};
use std::time::{SystemTime, UNIX_EPOCH};
use std::{env, path::PathBuf, process};

const TARGET: [u8; 24] = [1; 24];
const ID: [u8; 24] = [2; 24];

fn path(tag: &str) -> PathBuf {
    let root = env::var_os("AF_WITNESS_TEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(env::temp_dir);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    root.join(format!("witness-{tag}-{}-{stamp}", process::id()))
}

#[test]
fn exclusive_and_bound_to_target_and_head() {
    let p = path("lock");
    let j = Journal::create(&p, TARGET, ID, 7).unwrap();
    let head = j.head();
    assert!(Journal::open(&p, TARGET, ID, head).is_err());
    drop(j);
    assert!(Journal::create(&p, TARGET, ID, 7).is_err());
    assert!(Journal::open(&p, [3; 24], ID, head).is_err());
    let mut wrong = head;
    wrong[0] ^= 1;
    assert!(Journal::open(&p, TARGET, ID, wrong).is_err());
    let j = Journal::open(&p, TARGET, ID, head).unwrap();
    assert_eq!(j.generation(), 7);
}

#[test]
fn registration_and_restore_retries_keep_the_original_number() {
    let p = path("retry");
    let mut j = Journal::create(&p, TARGET, ID, 7).unwrap();
    let register = || Event::Register {
        generation: 7,
        instance: [4; 24],
    };
    let restore = || Event::Restore {
        expected: 7,
        operation: [5; 24],
    };
    assert_eq!(j.append(register()).unwrap(), 1);
    let registered = j.head();
    assert_eq!(j.append(register()).unwrap(), 1);
    assert_eq!(j.head(), registered);
    assert_eq!(j.append(restore()).unwrap(), 2);
    assert_eq!(j.generation(), 8);
    let head = j.head();
    assert_ne!(head, registered);
    drop(j);
    assert!(Journal::open(&p, TARGET, ID, registered).is_err());
    let mut j = Journal::open(&p, TARGET, ID, head).unwrap();
    assert_eq!(j.generation(), 8);
    assert_eq!(j.append(restore()).unwrap(), 2);
    assert_eq!(j.generation(), 8);
    assert_eq!(j.head(), head);
}

#[test]
fn suffix_requires_reconciliation_and_truncated_files_never_open() {
    use std::fs::{read, write};
    let p = path("origin");
    let mut j = Journal::create(&p, TARGET, ID, 5).unwrap();
    let old = j.head();
    j.append(Event::Register {
        generation: 5,
        instance: [9; 24],
    })
    .unwrap();
    let head = j.head();
    drop(j);
    assert_eq!(Journal::inspect(&p, TARGET, ID, old).unwrap(), (head, 1, 5));
    assert!(Journal::open(&p, TARGET, ID, old).is_err());
    let mut bytes = read(&p).unwrap();
    for n in [256, 257, 511] {
        let q = path(&format!("short-{n}"));
        write(&q, &bytes[..n]).unwrap();
        assert!(Journal::open(&q, TARGET, ID, head).is_err());
        assert!(Journal::inspect(&q, TARGET, ID, head).is_err());
    }
    let q = path("changed");
    bytes[275] ^= 1;
    write(&q, &bytes).unwrap();
    assert!(Journal::open(&q, TARGET, ID, head).is_err());
    assert_eq!(read(q).unwrap(), bytes);
}

#[test]
fn raw_predecessor_and_bytes_survive_reopen() {
    let p = path("raw");
    let mut j = Journal::create(&p, TARGET, ID, 5).unwrap();
    let mut r = [0; 176];
    r[..24].fill(9);
    r[24] = 1;
    r[32] = 1;
    r[44] = 1;
    r[45] = 1;
    r[46] = 128;
    r[48] = 1;
    r[52] = 1;
    r[56] = 41;
    r[109] = 1;
    r[110] = 64;
    let initial = Event::RawVersion {
        generation: 5,
        record: r,
        clock: [0; 16],
    };
    assert!(j.append(initial).is_err());
    j.append(Event::Register {
        generation: 5,
        instance: [9; 24],
    })
    .unwrap();
    r[24] = 2;
    r[40] = 1;
    r[45] = 2;
    r[52] = 2;
    r[104] = 1;
    r[108] = 4;
    let corrected = |record| Event::RawVersion {
        generation: 5,
        record,
        clock: [1; 16],
    };
    assert!(j.append(corrected(r)).is_err());
    assert_eq!(j.append(initial).unwrap(), 2);
    let before = j.head();
    drop(j);
    let mut j = Journal::open(&p, TARGET, ID, before).unwrap();
    let mut altered = r;
    altered[121] = 1;
    assert!(j.append(corrected(altered)).is_err());
    assert_eq!(j.head(), before);
    assert_eq!(j.append(corrected(r)).unwrap(), 3);
    assert_eq!(j.append(initial).unwrap(), 2);
    assert_eq!(j.latest([9; 24], 1), Some(41));
    j.append(Event::Restore {
        expected: 5,
        operation: [6; 24],
    })
    .unwrap();
    assert!(j.append(initial).is_err());
    assert_eq!(j.latest([9; 24], 1), None);
}

#[test]
fn manifest_requires_registered_source_and_keeps_ordinals_after_reopen() {
    use sha2::{Digest, Sha256};

    let evidence = |kind: u8, revision: u64, object: &[u8]| {
        let mut bytes = [0; 192];
        bytes[..24].fill(9);
        bytes[24..32].copy_from_slice(&3u64.to_le_bytes());
        bytes[32..40].copy_from_slice(&1u64.to_le_bytes());
        bytes[44..48].copy_from_slice(&[kind, 1, 0, 1]);
        bytes[48..56].copy_from_slice(&1u64.to_le_bytes());
        bytes[56..64].copy_from_slice(&revision.to_le_bytes());
        bytes[64..68].copy_from_slice(&(object.len() as u32).to_le_bytes());
        bytes[68..100].copy_from_slice(&Sha256::digest(object));
        bytes
    };
    let event = |evidence| Event::Manifest {
        generation: 5,
        evidence,
    };
    let source = evidence(7, 1, br#"{"stream":1}"#);
    let config = evidence(8, 1, br#"{"id":1,"revision":1}"#);
    let clock = |id: u64, revision: u64| {
        let mut b = evidence(
            10,
            revision,
            format!(r#"{{"id":"{id}","revision":"{revision}"}}"#).as_bytes(),
        );
        b[48..56].copy_from_slice(&id.to_le_bytes());
        b[24..32].copy_from_slice(&id.to_le_bytes());
        b
    };
    let a = clock(1, 1);
    let b = clock(0x300000001, 1);
    let mut c = clock(0x300000001, 0x400000001);
    c[24..32].copy_from_slice(&9u64.to_le_bytes());
    let p = path("manifest");
    let mut j = Journal::create(&p, TARGET, ID, 5).unwrap();
    assert!(j.append(event(source)).is_err());
    assert_eq!(
        j.append(Event::Register {
            generation: 5,
            instance: [9; 24]
        })
        .unwrap(),
        1
    );
    let registered = j.head();
    assert!(j.append(event(config)).is_err());
    assert!(j.append(event(a)).is_err());
    assert!(j
        .append(Event::Manifest {
            generation: 4,
            evidence: source
        })
        .is_err());
    for offset in [40, 43, 100, 191] {
        let mut bad = source;
        bad[offset] = 1;
        assert!(j.append(event(bad)).is_err(), "offset {offset}");
    }
    assert!(j.append(event(evidence(7, 2, br#"{"stream":1}"#))).is_err());
    assert_eq!(j.head(), registered);
    assert_eq!(j.append(event(source)).unwrap(), 2);
    assert_eq!(j.append(event(config)).unwrap(), 3);
    for mut bad in [source, config, a] {
        let id = if bad[44] == 10 { 0u64 } else { 2 };
        bad[48..56].copy_from_slice(&id.to_le_bytes());
        assert!(j.append(event(bad)).is_err());
    }
    assert_eq!(j.append(event(a)).unwrap(), 4);
    assert_eq!(j.append(event(b)).unwrap(), 5);
    assert_eq!(j.append(event(c)).unwrap(), 6);
    let head = j.head();
    drop(j);

    let mut j = Journal::open(&p, TARGET, ID, head).unwrap();
    for (bytes, ordinal) in [(source, 2), (config, 3), (a, 4), (b, 5), (c, 6)] {
        assert_eq!(j.append(event(bytes)).unwrap(), ordinal);
        let mut changed = bytes;
        changed[99] ^= 1;
        assert!(j.append(event(changed)).is_err());
        assert_eq!(j.head(), head);
    }
}
