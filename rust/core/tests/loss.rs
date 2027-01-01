//! AFQ1 reference records from docs/af08-exchange.md, lines 178–184.
use atomfast_core::loss::{Interval, Time};

const A: [u8; 64] = [
    0x01, 0x00, 0x00, 0x00, 0x07, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80, 0x96, 0x98, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x80, 0x96, 0x98, 0x00, 0x00, 0x00, 0x00, 0x00, 0x29, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x07, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x18, 0x00, 0x00, 0x00, 0xc3, 0xfd, 0x62, 0x21,
];
const B: [u8; 64] = [
    0x01, 0x00, 0x00, 0x00, 0x07, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80, 0x96, 0x98, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x2d, 0x31, 0x01, 0x00, 0x00, 0x00, 0x00, 0x29, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x07, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x18, 0x01, 0x00, 0x00, 0xe4, 0x2d, 0xce, 0x95,
];
const C: [u8; 64] = [
    0x01, 0x00, 0x00, 0x00, 0x07, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80, 0xc3, 0xc9, 0x01,
    0x00, 0x00, 0x00, 0x00, 0x80, 0xc3, 0xc9, 0x01, 0x00, 0x00, 0x00, 0x00, 0x2b, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x18, 0x00, 0x00, 0x00, 0x1b, 0xda, 0xa2, 0xe3,
];
const D: [u8; 64] = [
    0x01, 0x00, 0x00, 0x00, 0x07, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x2d, 0x31, 0x01,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x2d, 0x31, 0x01, 0x00, 0x00, 0x00, 0x00, 0x2a, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x18, 0x00, 0x00, 0x00, 0xc6, 0xf7, 0xeb, 0x33,
];

// Independent CRC-32/ISO-HDLC for negative vectors with intact checksums.
fn seal(mut bytes: [u8; 64]) -> [u8; 64] {
    let mut crc = u32::MAX;
    for byte in &bytes[..60] {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ if crc & 1 == 0 { 0 } else { 0xedb8_8320 };
        }
    }
    bytes[60..].copy_from_slice(&(!crc).to_le_bytes());
    bytes
}

#[test]
fn reference_records_round_trip_without_changing_basis() {
    for (bytes, first, k, start, end, basis) in [
        (A, 41, 0, 10, 10, 7),
        (B, 41, 1, 10, 20, 7),
        (C, 43, 0, 30, 30, 8),
        (D, 42, 0, 20, 20, 8),
    ] {
        assert_eq!(seal(bytes), bytes);
        let r = Interval::decode(&bytes).unwrap();
        assert_eq!((r.first, r.additional, r.basis), (first, k, basis));
        assert_eq!((r.start_us, r.end_us), (start * 1_000_000, end * 1_000_000));
        assert_eq!(r.encode(), Some(bytes));
    }
}

#[test]
fn only_proven_adjacent_points_can_extend_in_either_direction() {
    let a = Interval::decode(&A).unwrap();
    let b = Interval::decode(&B).unwrap();
    let mut c = Interval::decode(&C).unwrap();
    let mut d = Interval::decode(&D).unwrap();
    assert!(a.extend(&d).is_none());
    assert!(b.extend(&c).is_none());
    assert!(a.extend(&a).is_none());

    // Separate experiment. Assign the existing group number to an incoming
    // point only after its common basis is proven by the caller.
    d.basis = a.basis;
    assert_eq!(a.extend(&d), Some(b));
    assert_eq!(d.extend(&a), Some(b));
    assert!(b.extend(&d).is_none());
    c.basis = a.basis;
    assert!(a.extend(&c).is_none());
    let mut changed = D;
    changed[40] = 7;
    changed[56] ^= 1;
    assert!(a
        .extend(&Interval::decode(&seal(changed)).unwrap())
        .is_none());
}

#[test]
fn interior_time_is_not_encoded_in_bounds() {
    let a = Interval::decode(&A).unwrap();
    let mut middle = Interval::decode(&D).unwrap();
    let mut last = Interval::decode(&C).unwrap();
    middle.basis = a.basis;
    last.basis = a.basis;
    last.start_us = 14_000_000;
    last.end_us = last.start_us;
    let mut prior = None;
    for t in [11_500_000, 12_500_000] {
        middle.start_us = t;
        middle.end_us = t;
        let merged = a.extend(&middle).unwrap().extend(&last).unwrap();
        assert_eq!((merged.first, merged.additional), (41, 2));
        assert_eq!((merged.start_us, merged.end_us), (10_000_000, 14_000_000));
        assert_eq!(
            merged.time(42, true),
            Some(Time::Bounded(10_000_000, 14_000_000))
        );
        assert_eq!(merged.time(42, false), Some(Time::Unknown));
        assert_eq!(middle.time(42, true), Some(Time::Exact(t)));
        let bytes = merged.encode().unwrap();
        if let Some(previous) = prior {
            assert_eq!(previous, bytes);
        }
        prior = Some(bytes);
    }
}

#[test]
fn reject_crc_errors_overflow_and_out_of_range_lengths() {
    let mut broken = A;
    broken[57] = 1;
    assert!(Interval::decode(&broken).is_none());
    broken = B;
    broken[63] ^= 1;
    assert!(Interval::decode(&broken).is_none());

    let mut b = Interval::decode(&B).unwrap();
    b.first = u64::MAX - 1;
    let mut bytes = b.encode().unwrap();
    assert_eq!(Interval::decode(&bytes), Some(b));
    bytes[28..36].copy_from_slice(&u64::MAX.to_le_bytes());
    assert!(Interval::decode(&seal(bytes)).is_none());
    b.first = u64::MAX;
    assert!(b.encode().is_none());
    b.first = 41;
    b.additional = 0xff_ffff;
    assert_eq!(Interval::decode(&b.encode().unwrap()), Some(b));
    b.additional += 1;
    assert!(b.encode().is_none());
}

#[test]
fn nonzero_roles_encode_single_positions_only() {
    let mut next = Interval::decode(&D).unwrap();
    next.basis = 7;
    for role in 1..=3 {
        let mut bytes = A;
        bytes[56] |= role << 5;
        if role == 1 {
            bytes[57] = 2;
        }
        let sealed = seal(bytes);
        let point = Interval::decode(&sealed).unwrap();
        assert_eq!(point.additional, 0);
        assert_eq!(point.encode(), Some(sealed));
        assert!(point.extend(&next).is_none());
        assert!(next.extend(&point).is_none());
    }
}

#[test]
fn reject_invalid_flags_role_payloads_and_basis_even_with_valid_crc() {
    for (offset, value) in [
        (56, 0x98), // reserved bit
        (56, 0x08), // timestamps present without time flag
        (56, 0x38), // continuation with zero parent distance
        (40, 0),    // zero group number
        (47, 16),   // context outside 0..15
    ] {
        let mut bytes = A;
        bytes[offset] = value;
        assert!(
            Interval::decode(&seal(bytes)).is_none(),
            "offset {offset}, value {value}"
        );
    }
    for role in [2, 3] {
        let mut bytes = B;
        bytes[56] |= role << 5;
        assert!(Interval::decode(&seal(bytes)).is_none());
    }
    let mut bytes = A;
    bytes[56] |= 1 << 5;
    bytes[57] = 41; // parent sequence would be zero
    assert!(Interval::decode(&seal(bytes)).is_none());
}
