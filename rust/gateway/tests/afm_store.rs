use atomfast_core::afm::{Change, Slot};
use atomfast_gateway::{
    afm_store::*,
    media::{Media, PAGE},
};
#[path = "support/flash.rs"]
mod flash;
use flash::{Chip, FMT, ID};
fn slot(v: u8) -> Slot {
    let mut b = [0; 192];
    b[..24].copy_from_slice(&ID);
    b[24] = 1;
    b[28] = 1;
    b[36] = 1;
    b[94] = 64;
    b[96] = v;
    b
}
fn edit(page: u16, index: usize, change: Change, slot: &Slot) -> Edit<'_> {
    Edit {
        page,
        index,
        change,
        slot,
    }
}
fn seed() -> Chip {
    let mut c = Chip::default();
    let mut m = Media::new(&mut c).unwrap();
    let mut b = [0; PAGE];
    let mut s = Store::provision(&mut m, FMT, ID, &[0; DESCRIPTOR], &mut b).unwrap();
    s.commit(
        1,
        &[
            edit(0, 0, Change::Insert, &slot(1)),
            edit(1, 0, Change::Insert, &slot(2)),
        ],
        &[1; DESCRIPTOR],
        |_| true,
        &mut b,
    )
    .unwrap();
    s.restore(&mut b).unwrap();
    c.n = 0;
    c
}
#[test]
fn cuts_at_every_erase_and_program() {
    let seed = seed();
    for cut in 1..=12 {
        for limit in [0, 37, 2051, PAGE] {
            let mut c = seed.clone();
            c.cut = cut;
            c.limit = limit;
            let mut b = [0; PAGE];
            {
                let mut m = Media::new(&mut c).unwrap();
                let mut s = Store::mount(&mut m, FMT, ID, &mut b, |_| true).unwrap();
                let r = s
                    .commit(
                        3,
                        &[
                            edit(0, 0, Change::Replace, &slot(3)),
                            edit(1, 0, Change::Replace, &slot(4)),
                        ],
                        &[2; DESCRIPTOR],
                        |_| true,
                        &mut b,
                    )
                    .and_then(|_| s.restore(&mut b));
                assert!(matches!(r, Err(Error::Media(_))));
                assert_eq!(s.read_page(0, &mut b), Err(Error::Reload));
            }
            let new = cut > 6 || cut == 6 && limit == PAGE;
            let v = if new { 2 } else { 1 };
            let mut uncertain = false;
            for pass in 0..2 {
                let mut m = Media::new(&mut c).unwrap();
                let mut s = Store::mount(&mut m, FMT, ID, &mut b, |_| true).unwrap();
                if pass == 1 {
                    assert!(!s.staged());
                    assert_eq!(s.uncertain(), uncertain);
                }
                if cut <= 4 {
                    assert!(!s.uncertain());
                }
                uncertain = s.uncertain();
                assert_eq!(s.active_descriptor(&mut b).unwrap(), &[v; DESCRIPTOR]);
                for i in 0..2 {
                    s.read_page(i, &mut b).unwrap();
                    assert_eq!(b[160], 2 * v - 1 + i as u8);
                }
                s.restore(&mut b).unwrap();
                if uncertain {
                    assert_eq!(
                        s.commit(s.generation(), &[], &[0; DESCRIPTOR], |_| true, &mut b),
                        Err(Error::Uncertain)
                    );
                }
            }
        }
    }
}
#[test]
fn guards_and_fallback() {
    let mut c = seed();
    let mut m = Media::new(&mut c).unwrap();
    let mut b = [0; PAGE];
    assert!(Store::mount(&mut m, FMT, [6; 24], &mut b, |_| true).is_err());
    assert!(Store::provision(&mut m, FMT, ID, &[0; DESCRIPTOR], &mut b).is_err());
    let mut s = Store::mount(&mut m, FMT, ID, &mut b, |_| true).unwrap();
    let data = slot(9);
    let e = |id| edit(id, 0, Change::Replace, &data);
    let d = [2; DESCRIPTOR];
    for edits in [
        vec![],
        vec![e(1), e(0)],
        vec![e(0), e(0)],
        vec![e(0), e(1), e(2)],
    ] {
        assert_eq!(
            s.commit(3, &edits, &d, |_| true, &mut b),
            Err(Error::InvalidEdit)
        );
    }
    assert_eq!(
        s.commit(3, &[e(0)], &d, |_| false, &mut b),
        Err(Error::Dependencies)
    );
    assert_eq!(
        s.commit(2, &[e(0)], &d, |_| true, &mut b),
        Err(Error::Conflict)
    );
    s.commit(3, &[e(0)], &d, |_| true, &mut b).unwrap();
    assert_eq!(
        s.commit(4, &[e(0)], &d, |_| true, &mut b),
        Err(Error::Conflict)
    );
    let mut s = Store::mount(&mut m, FMT, ID, &mut b, |v| v[0] == 1).unwrap();
    assert!(s.uncertain());
    s.read_page(0, &mut b).unwrap();
    assert_eq!(b[160], 1);
    c.pages.get_mut(&(38 * 4096)).unwrap()[160] ^= 1;
    let mut m = Media::new(&mut c).unwrap();
    let s = Store::mount(&mut m, FMT, ID, &mut b, |_| true).unwrap();
    assert!(s.uncertain());
    assert_eq!(s.generation(), 3);
}

use status::{Binding, Patch, State, Status, SLOTS};
const OLD: Binding = Binding {
    target: [1; 24],
    database_generation: 3,
    revision: 2,
    medium: [4; 16],
};
const NEW: Binding = Binding {
    target: [2; 24],
    database_generation: 4,
    revision: 3,
    medium: [5; 16],
};
const READY: Status = Status {
    state: State::Ready,
    internal: true,
    card: false,
    correction: false,
};
const ACK: Status = Status {
    state: State::Witnessed,
    internal: true,
    card: true,
    correction: true,
};
fn patch(slot: usize, expected: Status, next: Status) -> Patch {
    Patch {
        slot,
        expected,
        next,
    }
}
fn with_status() -> Chip {
    let mut chip = Chip::default();
    let mut m = Media::new(&mut chip).unwrap();
    let mut p = [0; PAGE];
    let mut d = [0; DESCRIPTOR];
    assert!(status::initialize(&mut d, OLD));
    let mut s = Store::provision(&mut m, FMT, ID, &d, &mut p).unwrap();
    let data = slot(5);
    let insert = edit(0, 0, Change::Insert, &data);
    assert_eq!(
        s.commit(1, &[insert], &d, |_| true, &mut p),
        Err(Error::Dependencies)
    );
    s.prepare_status(1, OLD, &[patch(0, Status::EMPTY, READY)], &mut d, &mut p)
        .unwrap();
    s.commit(
        1,
        &[edit(0, 0, Change::Insert, &data)],
        &d,
        |_| true,
        &mut p,
    )
    .unwrap();
    s.restore(&mut p).unwrap();
    s.apply_status(3, OLD, &[patch(0, READY, ACK)], &mut d, &mut p)
        .unwrap();
    chip.n = 0;
    chip
}
#[test]
fn target_change_requires_complete_walk_after_remount() {
    let mut c = with_status();
    let mut m = Media::new(&mut c).unwrap();
    let mut p = [0; PAGE];
    let mut d = [0; DESCRIPTOR];
    let mut s = Store::mount(&mut m, FMT, ID, &mut p, |_| true).unwrap();
    assert_eq!(s.status(OLD, 0, true, &mut d, &mut p), Ok(ACK));
    assert_eq!(
        s.status(OLD, 0, false, &mut d, &mut p),
        Ok(Status { card: false, ..ACK })
    );
    assert!(s.status(NEW, 0, true, &mut d, &mut p).is_err());
    assert_eq!(
        s.apply_status(3, OLD, &[patch(0, ACK, READY)], &mut d, &mut p),
        Err(Error::Conflict)
    );
    s.begin_rebind(4, OLD, NEW, &mut d, &mut p).unwrap();
    for complete in [false, true] {
        let mut s = Store::mount(&mut m, FMT, ID, &mut p, |_| true).unwrap();
        assert!(s.status(NEW, 0, true, &mut d, &mut p).is_err());
        assert!(s.status(OLD, 0, true, &mut d, &mut p).is_err());
        assert_eq!(s.resume_rebind(NEW, &mut d, &mut p), Ok(complete));
    }
    let mut s = Store::mount(&mut m, FMT, ID, &mut p, |_| true).unwrap();
    assert_eq!(
        s.status(NEW, 0, true, &mut d, &mut p),
        Ok(Status {
            state: State::Unknown,
            card: false,
            ..ACK
        })
    );
    assert!(s.status(OLD, 0, true, &mut d, &mut p).is_err());
    s.read_page(0, &mut p).unwrap();
    assert_eq!(&p[64..256], &slot(5));
}
#[test]
fn status_map_limits_and_shadow_rotation() {
    let mut c = with_status();
    let mut m = Media::new(&mut c).unwrap();
    let mut p = [0; PAGE];
    let mut d = [0; DESCRIPTOR];
    let mut s = Store::mount(&mut m, FMT, ID, &mut p, |_| true).unwrap();
    let group: Vec<_> = (1..=9)
        .map(|i| patch(1008 * i, Status::EMPTY, READY))
        .collect();
    assert_eq!(
        s.prepare_status(4, OLD, &group, &mut d, &mut p),
        Err(Error::InvalidEdit)
    );
    assert_eq!(s.generation(), 4);
    s.prepare_status(4, OLD, &group[..8], &mut d, &mut p)
        .unwrap();
    assert_eq!(s.status(OLD, 1008, true, &mut d, &mut p), Ok(Status::EMPTY));
    assert!(s
        .prepare_status(
            4,
            OLD,
            &[patch(SLOTS, Status::EMPTY, READY)],
            &mut d,
            &mut p
        )
        .is_err());
    s.prepare_status(
        4,
        OLD,
        &[patch(SLOTS - 1, Status::EMPTY, READY)],
        &mut d,
        &mut p,
    )
    .unwrap();
    assert_eq!(
        s.apply_status(4, OLD, &[patch(1, Status::EMPTY, ACK)], &mut d, &mut p),
        Err(Error::InvalidEdit)
    );
    s.prepare_status(4, OLD, &[patch(1, Status::EMPTY, READY)], &mut d, &mut p)
        .unwrap();
    assert_eq!(
        s.commit(
            4,
            &[edit(0, 0, Change::Replace, &slot(9))],
            &d,
            |_| true,
            &mut p
        ),
        Err(Error::Dependencies)
    );
    for i in 0..20 {
        let (before, after) = if i % 2 == 0 {
            (ACK, READY)
        } else {
            (READY, ACK)
        };
        s.apply_status(4 + i, OLD, &[patch(0, before, after)], &mut d, &mut p)
            .unwrap();
    }
    let mut s = Store::mount(&mut m, FMT, ID, &mut p, |_| true).unwrap();
    assert_eq!(s.status(OLD, 0, true, &mut d, &mut p), Ok(ACK));
    assert_eq!(
        s.status(OLD, SLOTS - 1, true, &mut d, &mut p),
        Ok(Status::EMPTY)
    );
}
#[test]
fn torn_status_change_never_exposes_a_mixed_target() {
    let initial = with_status();
    for cut in 1..=4 {
        for limit in [0, 101, PAGE] {
            let mut c = initial.clone();
            let mut p = [0; PAGE];
            let mut d = [0; DESCRIPTOR];
            let mut m = Media::new(&mut c).unwrap();
            let mut s = Store::mount(&mut m, FMT, ID, &mut p, |_| true).unwrap();
            s.begin_rebind(4, OLD, NEW, &mut d, &mut p).unwrap();
            c.n = 0;
            c.cut = cut;
            c.limit = limit;
            let mut m = Media::new(&mut c).unwrap();
            let mut s = Store::mount(&mut m, FMT, ID, &mut p, |_| true).unwrap();
            assert!(s.resume_rebind(NEW, &mut d, &mut p).is_err());
            let mut s = Store::mount(&mut m, FMT, ID, &mut p, |_| true).unwrap();
            assert!(s.status(OLD, 0, true, &mut d, &mut p).is_err());
            assert!(s.status(NEW, 0, true, &mut d, &mut p).is_err());
            if !s.uncertain() {
                for _ in 0..2 {
                    if s.resume_rebind(NEW, &mut d, &mut p).unwrap() {
                        break;
                    }
                }
                assert_eq!(
                    s.status(NEW, 0, true, &mut d, &mut p).unwrap().state,
                    State::Unknown
                );
            }
        }
    }
}

use atomfast_core::exchange::{Attempt, Kind, Operation, Position};
use batch::{Action, Batch, Held, Scratch};
const SENT: Attempt = Attempt {
    target: OLD.target,
    session: [2; 24],
    grant: [3; 24],
    attempt: [4; 24],
    database_generation: 3,
    binding_revision: 2,
    batch_generation: 7,
    worker: 0,
};
const POS: Position = Position {
    instance: ID,
    stream: 0,
    seq: 0,
    version: 1,
    kind: Kind::Raw,
    operation: Operation::Insert,
    source_revision: 6,
};

#[test]
fn durable_reply_requires_same_session_and_original() {
    for scenario in 0..5 {
        let mut c = with_status();
        let mut m = Media::new(&mut c).unwrap();
        let mut p = [0; PAGE];
        let mut d = [0; DESCRIPTOR];
        let mut pair = [[0; PAGE]; 2];
        let mut patches = std::array::from_fn(|_| patch(0, READY, READY));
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
        let mut s = Store::mount(&mut m, FMT, ID, &mut p, |_| true).unwrap();
        let sending = Status {
            state: State::Sending,
            ..READY
        };
        s.apply_status(4, OLD, &[patch(0, ACK, sending)], &mut d, &mut p)
            .unwrap();
        let data = slot(5);
        let held = [Held {
            slot: 0,
            original: &data,
            reference: 9,
            checksum: 42,
            digest: [7; 32],
            source_revision: 6,
        }];
        let b = Batch {
            binding: OLD,
            attempt: &SENT,
            positions: &[POS],
            held: &held,
        };
        let mut response = [0; 192];
        response[..128].copy_from_slice(&SENT.response_header(1).unwrap());
        response[128..186].copy_from_slice(&POS.identity());
        response[186] = if scenario == 1 { 1 } else { 2 };
        let step = s
            .batch_step(5, &b, Action::Reserve, Some(&SENT), || true, work!())
            .unwrap();
        assert_eq!(step.phase, 0);
        assert_eq!(pair[0][208], 2);
        assert_eq!(pair[1][186], 1);
        let other = Attempt { worker: 1, ..SENT };
        let overlapping = Batch {
            attempt: &other,
            ..b
        };
        assert_eq!(
            s.batch_step(
                6,
                &overlapping,
                Action::Reserve,
                Some(&other),
                || true,
                work!()
            ),
            Err(Error::Conflict)
        );
        assert!(s
            .batch_step(6, &b, Action::Reply(&response), None, || true, work!())
            .is_err());
        assert_eq!(
            s.batch_step(
                6,
                &b,
                Action::Reply(&response),
                Some(&SENT),
                || true,
                work!()
            )
            .unwrap()
            .phase,
            1
        );
        assert_eq!(s.status(OLD, 0, true, &mut d, &mut p), Ok(sending));
        if scenario == 2 {
            s = Store::mount(&mut m, FMT, ID, &mut p, |_| true).unwrap();
            assert_eq!(
                s.batch_step(7, &b, Action::Apply, Some(&SENT), || true, work!()),
                Err(Error::Conflict)
            );
        }
        if scenario == 3 {
            let mut calls = 0;
            assert_eq!(
                s.batch_step(
                    7,
                    &b,
                    Action::Apply,
                    Some(&SENT),
                    || {
                        calls += 1;
                        calls == 1
                    },
                    work!()
                ),
                Err(Error::Dependencies)
            );
            assert_eq!(s.generation(), 7);
            assert_eq!(s.status(OLD, 0, true, &mut d, &mut p), Ok(sending));
        }
        if scenario == 4 {
            s.prepare_status(7, OLD, &[patch(0, sending, READY)], &mut d, &mut p)
                .unwrap();
            assert_eq!(
                s.commit(
                    7,
                    &[edit(0, 0, Change::Replace, &slot(10))],
                    &d,
                    |_| true,
                    &mut p
                ),
                Err(Error::Conflict)
            );
            assert_eq!(s.status(OLD, 0, true, &mut d, &mut p), Ok(sending));
        }
        if scenario == 3 {
            assert_eq!(
                s.batch_step(7, &b, Action::Apply, Some(&SENT), || true, work!()),
                Err(Error::Conflict)
            );
        }
        let action = if scenario >= 2 {
            Action::Abandon
        } else {
            Action::Apply
        };
        let done = s
            .batch_step(7, &b, action, Some(&SENT), || true, work!())
            .unwrap();
        assert_eq!((done.phase, done.applied, done.step), (3, 1, 1));
        let state = match scenario {
            0 => State::Witnessed,
            1 => State::Stored,
            _ => State::Unknown,
        };
        let mut restored = Store::mount(&mut m, FMT, ID, &mut p, |_| true).unwrap();
        assert_eq!(
            restored.status(OLD, 0, true, &mut d, &mut p).unwrap().state,
            state
        );
        assert!(restored.release_batch(8, &b, work!(), |_| false).is_err());
        restored.release_batch(8, &b, work!(), |_| true).unwrap();
        assert_eq!(restored.generation(), 9);
    }
}
