use atomfast_core::{
    decoder::{DecodeError, Notification, Session, CHARACTERISTIC, SERVICE},
    ledger::{Arrival, TimeReversed},
};
use atomfast_gateway::ble::Receiver;

fn online() -> (Receiver, Session) {
    let mut receiver = Receiver::default();
    assert!(receiver.select(1, Some(17)));
    let session = receiver.begin().unwrap();
    assert!(receiver.subscribed(session));
    (receiver, session)
}

fn zero(session: Session) -> Notification<'static> {
    Notification {
        session,
        service: SERVICE,
        characteristic: CHARACTERISTIC,
        version: 1,
        payload: &[0; 13],
    }
}

#[test]
fn invalid_does_not_refresh_and_timeout_fires_once() {
    let (mut rx, session) = online();
    let event = zero(session);
    assert_eq!(rx.current().stale(0), Ok(None));
    rx.notify(0, event).unwrap();
    let original = rx.current().last().unwrap();
    assert_eq!(original.value.cps, 0.0);
    let short = Notification {
        payload: &[0; 12],
        ..event
    };
    assert_eq!(
        rx.notify(5_999_999, short).unwrap().arrival,
        Arrival::Rejected(DecodeError::WrongLength)
    );
    assert_eq!(rx.current().last(), Some(original));
    assert_eq!(rx.current().stale(5_999_999), Ok(Some(false)));
    assert_eq!(rx.current().stale(6_000_000), Ok(Some(true)));
    assert_eq!(rx.tick(6_000_000).unwrap().gap_after, None);
    assert_eq!(rx.tick(6_000_001).unwrap().gap_after, Some(original));
    assert_eq!(rx.tick(6_000_100).unwrap().gap_after, None);
    let update = rx.notify(6_001_000, event).unwrap();
    assert_eq!(update.gap_after, None);
    let Arrival::Reading(_, Some(interval)) = update.arrival else {
        panic!()
    };
    assert_eq!(interval.estimated_missing, 2);
    assert!(!interval.nominal);
    assert_eq!(rx.current().stale(6_001_000), Ok(Some(false)));
    assert!(rx.notify(13_000_000, event).unwrap().gap_after.is_some());
}

#[test]
fn stale_callbacks_and_clock_reversal_cannot_advance_the_series() {
    let (mut rx, old) = online();
    rx.notify(5, zero(old)).unwrap();
    assert!(rx.disconnected(old));
    assert_eq!(rx.current().last(), None);
    let next = rx.begin().unwrap();
    assert!(rx.subscribed(next));
    let update = rx.notify(8_000_000, zero(next)).unwrap();
    assert!(matches!(update.arrival, Arrival::Reading(_, None)));
    assert_eq!(update.gap_after, None);
    let valid = rx.current().last();
    assert_eq!(
        rx.notify(u64::MAX, zero(old)).unwrap().arrival,
        Arrival::Rejected(DecodeError::StaleConnection)
    );
    assert_eq!(rx.notify(7_999_999, zero(next)), Err(TimeReversed));
    assert!(!rx.disconnected(old));
    assert!(!rx.select(1, None));
    assert_eq!(rx.current().last(), valid);
    let second = rx.notify(10_000_000, zero(next)).unwrap();
    assert!(matches!(second.arrival, Arrival::Reading(_, Some(i)) if i.nominal));
    assert!(rx.select(2, None));
    assert_eq!(rx.current().last(), None);
}

#[test]
fn over_range_is_a_rejection_even_at_the_gap_boundary() {
    let (mut rx, source) = online();
    let mut bytes = [0; 13];
    bytes[5..9].copy_from_slice(&0x447a0001u32.to_le_bytes());
    rx.notify(0, zero(source)).unwrap();
    let last = rx.current().last();
    let update = rx
        .notify(
            6_001_000,
            Notification {
                payload: &bytes,
                ..zero(source)
            },
        )
        .unwrap();
    assert_eq!(update.arrival, Arrival::Rejected(DecodeError::OverRange));
    assert_eq!(update.gap_after, last);
    assert_eq!(rx.current().last(), last);
}
