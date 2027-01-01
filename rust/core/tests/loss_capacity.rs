use atomfast_core::loss::{Interval, Role, Search, Time, CAPACITY, EVENT, TIMED};
fn point(seq: u64) -> Interval {
    Interval {
        stream: 1,
        boot: 7,
        start_us: seq * 10,
        end_us: seq * 10,
        first: seq,
        version: 1,
        basis: 0,
        attempt: 0,
        flags: TIMED,
        role: Role::Independent,
        additional: 0,
    }
}
#[test]
fn full_table_prefers_extension_then_oldest_event_then_emergency() {
    for mode in 0..4 {
        let mut p = point(42);
        if mode == 3 {
            p.flags |= EVENT;
        }
        let mut scan = Search::new(p, CAPACITY, CAPACITY as u64).unwrap();
        for i in 0..CAPACITY {
            let mut r = point(if i == 1 {
                41
            } else if i == 0 {
                43
            } else {
                500 + 10 * i as u64
            });
            r.basis = CAPACITY as u64 - i as u64;
            if mode != 2 && i >= 2562 {
                r.flags |= EVENT;
                r.additional = 2;
                r.end_us += 20;
            }
            scan.visit(r, mode == 0).unwrap()
        }
        let c = scan.finish().unwrap();
        match mode {
            0 => {
                let (i, r) = c.write.unwrap();
                assert_eq!((i, r.first, r.additional, r.id()), (1, 41, 1, 16316));
                assert_eq!(c.last_id, 16317);
            }
            1 => {
                let (i, r) = c.write.unwrap();
                assert_eq!((i, r.id(), c.event_missing), (16316, 16318, 3));
            }
            2 => {
                assert!(c.write.is_none());
                assert_eq!(c.measurement_missing, 1);
            }
            _ => {
                assert!(c.write.is_none());
                assert_eq!(c.event_missing, 1);
            }
        }
    }
}
#[test]
fn interior_does_not_inherit_exact_timestamp() {
    let mut a = point(41);
    a.basis = 7;
    a.start_us = 10_000_000;
    a.end_us = 14_000_000;
    a.additional = 2;
    assert_eq!(a.time(41, true), Some(Time::Exact(10_000_000)));
    assert_eq!(
        a.time(42, true),
        Some(Time::Bounded(10_000_000, 14_000_000))
    );
    assert_eq!(a.time(42, false), Some(Time::Unknown));
    assert_eq!(a.time(44, false), None);
    assert!(Search::new(point(45), 1, 1).unwrap().finish().is_none());
}

#[test]
fn duplicate_ids_rejected_even_with_valid_crc_and_distinct_contexts() {
    use atomfast_core::loss::unique_ids;
    let mut a = point(41);
    a.basis = 7;
    let mut b = point(43);
    b.basis = (1 << 56) | 7;
    let b = Interval::decode(&b.encode().unwrap()).unwrap();
    assert!(!unique_ids([a, b], &mut [0; 2], 8));
    assert!(unique_ids([a, Interval { basis: 8, ..b }], &mut [0; 2], 8));
}
