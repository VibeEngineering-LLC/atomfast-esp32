use atomfast_core::exchange::{Attempt, Kind, Operation, Outcome::*, Position};
use atomfast_gateway::delivery::{match_reply, Error};
use atomfast_server::ingest::response;

const A: Attempt = Attempt {
    target: [1; 24],
    session: [2; 24],
    grant: [3; 24],
    attempt: [4; 24],
    database_generation: 5,
    binding_revision: 6,
    batch_generation: 7,
    worker: 1,
};
fn pos(seq: u64) -> Position {
    Position {
        instance: [9; 24],
        stream: 3,
        seq,
        version: 1,
        source_revision: 7,
        kind: Kind::Raw,
        operation: Operation::Insert,
    }
}

#[test]
fn wire_order_and_witness_are_independent() {
    let rows = [pos(21), pos(22), pos(23)];
    let mut data = response(
        &A,
        &[(rows[0], Stored), (rows[1], Witnessed), (rows[2], Conflict)],
    )
    .unwrap();
    assert_eq!(data.len(), 320);
    assert_eq!(&data[120..128], &[2, 1, 1, 3, 64, 1, 0, 0]);
    assert_eq!(&data[152..160], &[3, 0, 0, 0, 21, 0, 0, 0]);
    assert_eq!(&data[184..192], &[1, 1, 1, 0, 0, 0, 0, 0]);
    data[128..].rotate_left(64);
    let out = match_reply(Some(&A), &A, &rows, &data).unwrap();
    assert_eq!(out[..3], [Some(Stored), Some(Witnessed), Some(Conflict)]);
    data[128 + 59] = 2;
    assert_eq!(
        match_reply(Some(&A), &A, &rows, &data).unwrap()[..3],
        [Some(Stored), None, Some(Conflict)]
    );
}

#[test]
fn envelope_and_binding_must_match_before_applying_any_row() {
    let rows = [pos(1)];
    let mut data = response(&A, &[(rows[0], Witnessed)]).unwrap();
    let newer = Attempt {
        database_generation: 6,
        ..A
    };
    assert_eq!(
        match_reply(Some(&newer), &A, &rows, &data),
        Err(Error::NoGrant)
    );
    assert_eq!(match_reply(None, &A, &rows, &data), Err(Error::NoGrant));
    for i in 0..128 {
        data[i] ^= 1;
        assert_eq!(
            match_reply(Some(&A), &A, &rows, &data),
            Err(Error::InvalidEnvelope)
        );
        data[i] ^= 1;
    }
    for end in 0..data.len() {
        assert_eq!(
            match_reply(Some(&A), &A, &rows, &data[..end]),
            Err(Error::InvalidEnvelope)
        );
    }
    for i in 128..186 {
        data[i] ^= 1;
        assert_eq!(match_reply(Some(&A), &A, &rows, &data).unwrap()[0], None);
        data[i] ^= 1;
    }
}

#[test]
fn duplicate_or_substitution_does_not_confirm_either_key() {
    let rows = [pos(1), pos(2), pos(3)];
    let mut data = response(&A, &rows.map(|p| (p, Witnessed))).unwrap();
    data[128 + 60] = 1;
    let out = match_reply(Some(&A), &A, &rows, &data).unwrap();
    assert_eq!(out[..3], [None, None, Some(Witnessed)]);
    data[128 + 60] = 0;
    data[128 + 28] = 2;
    assert_eq!(
        match_reply(Some(&A), &A, &rows, &data).unwrap()[..3],
        [None, None, Some(Witnessed)]
    );
    data[128 + 60] = 3;
    assert_eq!(
        match_reply(Some(&A), &A, &rows, &data),
        Err(Error::AmbiguousIndex)
    );
}

#[test]
fn check_limits_and_outcomes() {
    let rows: [Position; 64] = std::array::from_fn(|i| pos(i as u64 + 1));
    let mut data = response(&A, &rows.map(|p| (p, Witnessed))).unwrap();
    assert_eq!(
        match_reply(Some(&A), &A, &rows, &data).unwrap(),
        [Some(Witnessed); 64]
    );
    data[128 + 63 * 64 + 58..128 + 63 * 64 + 60].copy_from_slice(&[6, 6]);
    assert_eq!(match_reply(Some(&A), &A, &rows, &data), Err(Error::NoGrant));
    assert!(response(&A, &[]).is_none());
    assert!(response(&A, &[(pos(1), Stored); 65]).is_none());
    assert!(response(&A, &[(pos(1), NotFound)]).is_none());
    let verify = Position {
        operation: Operation::Verify,
        ..pos(1)
    };
    for outcome in [
        Stored,
        Witnessed,
        MissingDependency,
        Conflict,
        Retry,
        Invalid,
        NotFound,
    ] {
        let data = response(&A, &[(verify, outcome)]).unwrap();
        assert_eq!(
            match_reply(Some(&A), &A, &[verify], &data).unwrap()[0],
            Some(outcome)
        );
    }
}
