use atomfast_core::{
    batch::LIMIT,
    exchange::{Attempt, Operation, HEADER, ROW},
    fragment::{Fragment, Key, Object, WIDTH},
};
use atomfast_gateway::{
    afm_store::status::Binding,
    manifest::{Status, Transfer},
};
fn reply(a: &Attempt, b: &[u8], codes: &[u8]) -> Vec<u8> {
    let mut r = a.response_header(codes.len()).unwrap().to_vec();
    for (i, code) in codes.iter().copied().enumerate().rev() {
        let j = HEADER + i * WIDTH;
        let f = Fragment::decode(&b[j..j + WIDTH]).unwrap();
        let mut row = [0; ROW];
        row[..58].copy_from_slice(&f.identity());
        row[58] = code;
        if code > 2 {
            row[59] = code
        }
        row[60..].copy_from_slice(&(i as u32).to_le_bytes());
        r.extend(row);
    }
    r
}
#[test]
fn lost_insert_requires_verification_then_sends_only_absent_parts() {
    let b = Binding {
        target: [1; 24],
        database_generation: 4,
        revision: 5,
        medium: [6; 16],
    };
    let a = |n: u8| Attempt {
        target: b.target,
        worker: 1,
        session: [2; 24],
        grant: [3; 24],
        attempt: [n; 24],
        database_generation: 4,
        binding_revision: 5,
        batch_generation: n as u64,
    };
    let key = Key {
        instance: [8; 24],
        id: 1,
        revision: 1,
        kind: 7,
        dictionary: 1,
        source: 1,
    };
    let object = Object::new(key, &[7; 401]).unwrap();
    let mut t = Transfer::new(b, object);
    let mut buf = [0; LIMIT];
    assert_eq!(t.plan(&a(1), &mut buf[..HEADER]), None);
    let n = t.plan(&a(1), &mut buf).unwrap();
    let r = reply(&a(1), &buf, &[8, 8, 8]);
    assert_eq!(
        t.accept(Some(&a(1)), &a(1), &buf[..n], &r),
        Some(Status::Send)
    );
    let n = t.plan(&a(2), &mut buf).unwrap();
    let old = buf[..n].to_vec();
    assert_eq!(t.plan(&a(3), &mut buf), None);
    assert!(!t.lost(&a(1)));
    assert!(t.lost(&a(2)));
    assert_eq!(t.plan(&a(2), &mut buf), None);
    let n = t.plan(&a(3), &mut buf).unwrap();
    assert_eq!(
        t.accept(Some(&a(2)), &a(2), &old, &reply(&a(2), &old, &[1, 1, 1])),
        None
    );
    assert_eq!(
        Fragment::decode(&buf[HEADER..HEADER + WIDTH])
            .unwrap()
            .operation(),
        Operation::Verify
    );
    let r = reply(&a(3), &buf, &[3, 8, 3]);
    assert_eq!(
        t.accept(Some(&a(3)), &a(3), &buf[..n], &r),
        Some(Status::Send)
    );
    let n = t.plan(&a(4), &mut buf).unwrap();
    assert_eq!(n, HEADER + WIDTH);
    let f = Fragment::decode(&buf[HEADER..n]).unwrap();
    assert_eq!((f.index(), f.operation()), (1, Operation::Insert));
    assert_eq!(
        t.accept(Some(&a(4)), &a(4), &buf[..n], &reply(&a(4), &buf, &[1])),
        Some(Status::Waiting)
    );
    assert!(!t.allows(b, object));
    t.recheck();
    let n = t.plan(&a(5), &mut buf).unwrap();
    assert_eq!(
        t.accept(
            Some(&a(5)),
            &a(5),
            &buf[..n],
            &reply(&a(5), &buf, &[2, 2, 2])
        ),
        Some(Status::Witnessed)
    );
    assert!(t.allows(b, object));
    assert!(!t.allows(Binding { revision: 6, ..b }, object));
}

#[test]
fn summary_respects_row_and_byte_caps_and_rejects_shortened_attempt() {
    let b = Binding {
        target: [1; 24],
        database_generation: 4,
        revision: 5,
        medium: [6; 16],
    };
    let a = |n: u8| Attempt {
        target: b.target,
        worker: 1,
        session: [2; 24],
        grant: [3; 24],
        attempt: [n; 24],
        database_generation: 4,
        binding_revision: 5,
        batch_generation: n as u64,
    };
    let key = Key {
        instance: [8; 24],
        id: 1,
        revision: 1,
        kind: 15,
        dictionary: 1,
        source: 1,
    };

    let object = Object::new(key, &[6; 2944]).unwrap();
    for (capacity, first) in [(4096, 13), (HEADER + 10 * WIDTH, 10)] {
        let mut t = Transfer::new(b, object);
        let mut buf = vec![0; capacity];
        for (n, offset, count, code, status) in [
            (1, 0, first, 8, Status::Verify),
            (2, first, 15 - first, 8, Status::Send),
            (3, 0, first, 1, Status::Send),
            (4, first, 15 - first, 1, Status::Stored),
        ] {
            let sent = a(n);
            let size = t.plan(&sent, &mut buf).expect("bounded summary");
            assert_eq!(size, HEADER + count * WIDTH);
            for (i, part) in buf[HEADER..size].chunks_exact(WIDTH).enumerate() {
                assert_eq!(Fragment::decode(part).unwrap().index(), offset + i);
            }
            let len = size - WIDTH;
            let mut short = buf[..len].to_vec();
            short[..HEADER].copy_from_slice(
                &atomfast_core::batch::request_header(&sent, count - 1, len).unwrap(),
            );
            assert_eq!(
                t.accept(
                    Some(&sent),
                    &sent,
                    &short,
                    &reply(&sent, &short, &vec![code; count - 1])
                ),
                None
            );
            assert_eq!(
                t.accept(
                    Some(&sent),
                    &sent,
                    &buf[..size],
                    &reply(&sent, &buf, &vec![code; count])
                ),
                Some(status)
            );
        }
    }
}
