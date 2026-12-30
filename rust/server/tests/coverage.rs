use atomfast_server::coverage::{project, Error, Fact::*, Kind::*, Span};
fn known(first: u64, last: u64) -> Span {
    Span {
        first,
        last,
        fact: Confirmed(Main),
    }
}
#[test]
fn reservation_does_not_prove_loss() {
    let base = [
        known(1, 8),
        known(17, 17),
        Span {
            first: 9,
            last: 16,
            fact: Reserved,
        },
    ];
    let x = project(17, 17, base).unwrap();
    assert_eq!(
        (
            x.prefix,
            x.registrations,
            x.unknown,
            x.reserved_unknown,
            x.lost
        ),
        (8, 9, 8, 8, 0)
    );
    let late = base.into_iter().chain([known(9, 9), known(12, 12)]);
    let y = project(17, 17, late.clone()).unwrap();
    assert_eq!(
        (y.prefix, y.registrations, y.unknown, y.lost),
        (9, 11, 6, 0)
    );
    assert_eq!(
        y.spans[1],
        Span {
            first: 10,
            last: 11,
            fact: Reserved
        }
    );
    assert_eq!(
        y.spans[3],
        Span {
            first: 13,
            last: 16,
            fact: Reserved
        }
    );
    assert_eq!(project(17, 17, late.clone().rev().chain(late)).unwrap(), y);
    let z = project(
        17,
        17,
        base.into_iter().chain([Span {
            first: 10,
            last: 10,
            fact: Lost(Main),
        }]),
    )
    .unwrap();
    assert_eq!((z.prefix, z.lost, z.unknown), (8, 1, 7));
}
#[test]
fn reserved_event_has_only_one_outcome() {
    let initial = [known(1, 16), known(18, 18)];
    let x = project(18, 18, initial).unwrap();
    assert_eq!(
        (
            x.upper,
            x.examined,
            x.prefix,
            x.registrations,
            x.unknown,
            x.lost
        ),
        (18, 18, 16, 17, 1, 0)
    );
    for (kind, counters) in [
        (Cancelled, [1, 0, 0]),
        (Expired, [0, 1, 0]),
        (Inapplicable, [0, 0, 1]),
    ] {
        let event = Span {
            first: 17,
            last: 17,
            fact: Confirmed(kind),
        };
        let y = project(18, 18, initial.into_iter().chain([event, event])).unwrap();
        assert_eq!(
            (y.prefix, y.registrations, y.unknown, y.lost),
            (18, 18, 0, 0)
        );
        assert_eq!([y.cancelled, y.expired, y.inapplicable], counters);
        assert_eq!(
            project(18, 18, [event, known(17, 17)]),
            Err(Error::Conflict)
        );
    }
}
#[test]
fn missing_part_is_not_a_second_missing_measurement() {
    let main = Span {
        first: 41,
        last: 41,
        fact: Incomplete,
    };
    let mut part = Span {
        first: 42,
        last: 42,
        fact: Lost(Part),
    };
    let x = project(43, 43, [known(1, 40), main, part, known(43, 43)]).unwrap();
    assert_eq!(
        (
            x.prefix,
            x.incomplete,
            x.lost,
            x.lost_parts,
            x.parts,
            x.registrations
        ),
        (40, 1, 1, 1, 1, 42)
    );
    part.fact = Confirmed(Part);
    let y = project(43, 43, [known(1, 41), part, known(43, 43)]).unwrap();
    assert_eq!(
        (y.prefix, y.registrations, y.parts, y.confirmed),
        (43, 42, 1, 43)
    );
}
#[test]
fn bounds_and_unexamined_tail() {
    let n = u64::MAX;
    let x = project(n, n, [known(1, n)]).unwrap();
    assert_eq!(x.prefix, n);
    let y = project(n, 5, [known(1, 3)]).unwrap();
    assert_eq!((y.upper, y.examined, y.prefix, y.unknown), (n, 5, 3, 2));
    for bad in [known(0, 1), known(5, 3), known(2, 6)] {
        assert_eq!(project(n, 5, [bad]), Err(Error::Bounds));
    }
    assert_eq!(project(0, 1, []), Err(Error::Bounds));
    assert_eq!(project(0, 0, []).unwrap().prefix, 0);
}
