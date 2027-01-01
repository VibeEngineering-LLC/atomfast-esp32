use atomfast_core::{
    exchange::Operation::{CorrectTime, Insert, Verify},
    fragment::{Fragment, Key},
};
use sha2::{Digest, Sha256};

fn key() -> Key {
    Key {
        instance: [0x42; 24],
        kind: 9,
        id: 0x0102_0304_0506_0708,
        revision: 0x1112_1314_1516_1718,
        dictionary: 0x2122_2324_2526_2728,
        source: 0x3132_3334_3536_3738,
    }
}

#[test]
fn manifest_lengths_and_last_indices() {
    for len in [0usize, 65_537] {
        assert!(Fragment::new(key(), &vec![1; len], 0, Insert).is_none());
    }
    for (len, last, tail) in [(200, 0, 200), (201, 1, 1), (401, 2, 1), (65_536, 327, 136)] {
        let object: Vec<u8> = (0..len).map(|i| (i % 251 + 1) as u8).collect();
        let digest: [u8; 32] = Sha256::digest(&object).into();
        for index in [0, last / 2, last] {
            let f = Fragment::new(key(), &object, index, Insert).unwrap();
            let start = index as usize * 200;
            let size = if index == last { tail } else { 200 };
            let expected = &object[start..start + size];
            assert_eq!(f.payload(), expected);
            let bytes = f.encode();
            assert_eq!(&bytes[64..68], &(len as u32).to_le_bytes());
            assert_eq!(&bytes[68..72], &index.to_le_bytes());
            assert_eq!(&bytes[72..104], &digest);
            assert_eq!(&bytes[104..104 + size], expected);
            assert!(bytes[104 + size..].iter().all(|&b| b == 0));
            let decoded = Fragment::decode(&bytes).unwrap();
            assert_eq!(decoded.payload(), expected);
            assert_eq!(decoded.encode(), bytes);
        }
        for index in [last + 1, u32::MAX] {
            assert!(Fragment::new(key(), &object, index, Verify).is_none());
        }
    }
}

#[test]
fn exact_wire_prefix_and_reply_identity() {
    let object = [0x55; 401];
    for (op, code) in [(Insert, 1), (Verify, 3)] {
        let f = Fragment::new(key(), &object, 2, op).unwrap();
        let mut reply = [0u8; 58];
        reply[..24].copy_from_slice(&key().instance);
        reply[28..36].copy_from_slice(&key().id.to_le_bytes());
        reply[40..48].copy_from_slice(&key().revision.to_le_bytes());
        reply[48..56].copy_from_slice(&2u64.to_le_bytes());
        reply[56..].copy_from_slice(&[9, code]);
        assert_eq!(f.identity(), reply);
        let mut wire = [0u8; 304];
        wire[..24].copy_from_slice(&key().instance);
        wire[24..32].copy_from_slice(&key().dictionary.to_le_bytes());
        wire[32..40].copy_from_slice(&key().source.to_le_bytes());
        wire[44..48].copy_from_slice(&[9, code, 0, 1]);
        wire[48..56].copy_from_slice(&key().id.to_le_bytes());
        wire[56..64].copy_from_slice(&key().revision.to_le_bytes());
        wire[64..68].copy_from_slice(&401u32.to_le_bytes());
        wire[68..72].copy_from_slice(&2u32.to_le_bytes());
        wire[72..104].copy_from_slice(&Sha256::digest(object));
        wire[104] = 0x55;
        assert_eq!(f.encode(), wire);
        assert_eq!(Fragment::decode(&wire).unwrap().identity(), reply);
    }
}

#[test]
fn reject_bad_padding_operations_limits_and_source_revision() {
    let object = [7; 201];
    assert!(Fragment::new(key(), &object, 0, CorrectTime).is_none());
    let wire = Fragment::new(key(), &object, 1, Insert).unwrap().encode();
    for (offset, value) in [
        (40, 1),
        (43, 1),
        (44, 6),
        (45, 0),
        (45, 2),
        (45, 4),
        (46, 1),
        (47, 0),
        (105, 1),
        (303, 1),
    ] {
        let mut bad = wire;
        bad[offset] = value;
        assert!(
            Fragment::decode(&bad).is_none(),
            "offset {offset}, value {value}"
        );
    }
    for (offset, value) in [(64, 0u32), (64, 65_537), (68, 2), (68, u32::MAX)] {
        let mut bad = wire;
        bad[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        assert!(Fragment::decode(&bad).is_none());
    }
    let source = |revision| Key {
        kind: 7,
        id: 1,
        revision,
        ..key()
    };
    let mut bytes = Fragment::new(source(1), &object, 0, Verify)
        .unwrap()
        .encode();
    assert!(Fragment::decode(&bytes).is_some());
    for revision in [0, 2, u64::MAX] {
        assert!(Fragment::new(source(revision), &object, 0, Verify).is_none());
        bytes[56..64].copy_from_slice(&revision.to_le_bytes());
        assert!(Fragment::decode(&bytes).is_none());
    }
}

#[test]
fn afq_objects_use_exact_lengths_and_logical_ids() {
    for (kind, size, count) in [(15, 2944, 15), (16, 64, 1)] {
        let k = Key {
            kind,
            id: 1,
            ..key()
        };
        let data = vec![0xab; size];
        for i in 0..count {
            let f = Fragment::new(k, &data, i, Insert).unwrap();
            assert_eq!(f.payload().len(), (size - i as usize * 200).min(200));
            let mut b = f.encode();
            assert_eq!(Fragment::decode(&b), Some(f));
            b[64] ^= 1;
            assert!(Fragment::decode(&b).is_none());
        }
        assert!(Fragment::new(k, &data[..size - 1], 0, Insert).is_none());
        for bad in [
            Key {
                id: if kind == 15 { 2 } else { 16318 },
                ..k
            },
            Key {
                instance: [0; 24],
                ..k
            },
            Key { revision: 0, ..k },
        ] {
            assert!(Fragment::new(bad, &data, 0, Verify).is_none());
        }
    }
}
