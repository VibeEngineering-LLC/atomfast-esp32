use super::{Request, Wall};

const UTC_US: i64 = 1_700_000_000_000_000;

fn synced_wall() -> Wall {
    let mut wall = Wall::default();
    wall.network(true, Some((10, UTC_US)));
    wall
}

#[test]
fn unknown_browser_and_manual_time_cannot_start_a_session() {
    assert!(Wall::default().session(10, 20).is_none());
    for manual in [false, true] {
        let mut wall = Wall::default();
        let request = Request {
            epoch_ms: UTC_US / 1000,
            manual,
        };
        wall.set(10, request, &mut std::string::String::new())
            .unwrap();
        assert_eq!(wall.at(10), Some(UTC_US));
        assert!(wall.session(10, 20).is_none());
    }
}

#[test]
fn utc_bounds_round_outwards_and_preserve_exact_seconds() {
    let wall = synced_wall();
    let second = UTC_US / 1_000_000;
    let exact = wall.session(10, 1_000_010).unwrap();
    assert_eq!(exact.bounds(), (second, second + 1));
    let crossing = wall.session(1_000_009, 1_000_011).unwrap();
    assert_eq!(crossing.bounds(), (second, second + 2));
}

#[test]
fn monotonic_window_is_half_open_even_within_one_second() {
    let wall = synced_wall();
    let session = wall.session(20, 30).unwrap();
    assert!(!session.valid(wall, 19));
    assert!(session.valid(wall, 20));
    assert!(session.valid(wall, 29));
    assert!(!session.valid(wall, 30));
    assert!(!session.valid(wall, 31));
}

#[test]
fn both_endpoints_must_be_representable_and_ordered() {
    let wall = synced_wall();
    assert!(wall.session(9, 20).is_none());
    assert!(wall.session(20, 20).is_none());
    assert!(wall.session(20, 19).is_none());
    assert!(wall.session(10, u64::MAX).is_none());
    let last = 10 + (i64::MAX - UTC_US) as u64;
    assert_eq!(wall.at(last), Some(i64::MAX));
    assert!(wall.session(last, last + 1).is_none());
}

#[test]
fn fresh_ntp_revision_invalidates_session_even_without_a_time_step() {
    let mut wall = synced_wall();
    let session = wall.session(10, 30).unwrap();
    let utc = wall.at(20).unwrap();
    wall.network(true, Some((20, utc)));
    assert!(wall.session(20, 30).is_some());
    assert!(!session.valid(wall, 20));
}

#[test]
fn reconnect_without_a_sample_cannot_restore_session() {
    let mut wall = synced_wall();
    let session = wall.session(10, 30).unwrap();
    wall.network(false, None);
    assert!(!session.valid(wall, 15));
    assert!(wall.session(15, 30).is_none());
    wall.network(true, None);
    assert!(!session.valid(wall, 16));
    assert!(wall.session(16, 30).is_none());
    wall.network(true, Some((20, UTC_US + 10)));
    assert!(!session.valid(wall, 20));
    assert!(wall.session(20, 30).is_some());
}
