use atomfast_core::decoder;
use decoder::{decode, DecodeError, Notification, Sample, Session, CHARACTERISTIC, SERVICE};

#[path = "../src/tests.rs"]
mod contract;

#[derive(Default)]
struct Consumer {
    active: Option<Session>,
    last: Option<(u64, Sample)>,
}

impl Consumer {
    fn select(&mut self, next: Option<Session>) {
        if next != self.active {
            self.last = None;
            self.active = next;
        }
    }

    fn accept(&mut self, now: u64, event: Notification<'_>) -> Result<(), DecodeError> {
        let sample = decode(self.active, event)?;
        self.last = Some((now, sample));
        Ok(())
    }
}

#[test]
fn reading_and_timestamp_follow_the_subscription() {
    let mut sink = Consumer::default();
    let session = Session { device: 17, selection: 3, connection: 8 };
    let bytes = [0, 0xee, 0xee, 0xe1, 0x3c, 7, 0x7a, 0xba, 0x3d, 38, 0, 64, 25];
    let event = Notification {
        session, service: SERVICE, characteristic: CHARACTERISTIC,
        version: 1, payload: &bytes,
    };
    sink.select(Some(session));
    assert_eq!(sink.last, None);
    sink.accept(1, event).unwrap();
    let first = sink.last.unwrap();
    assert_eq!((first.0, first.1.raw), (1, bytes));
    let short = Notification { payload: &bytes[..12], ..event };
    assert_eq!(sink.accept(2, short), Err(DecodeError::WrongLength));
    assert_eq!(sink.last, Some(first));
    sink.accept(3, event).unwrap();
    assert_eq!(sink.last, Some((3, first.1)));

    let next = Session { connection: 9, ..session };
    sink.select(Some(next));
    assert_eq!(sink.accept(4, event), Err(DecodeError::StaleConnection));
    assert_eq!(sink.last, None);
    let zero = Notification { session: next, payload: &[0; 13], ..event };
    sink.accept(5, zero).unwrap();
    assert_eq!(sink.last.unwrap().1.battery_pct, Some(0));
    let mut unknown = [0; 13];
    unknown[11] = 255;
    sink.accept(6, Notification { payload: &unknown, ..zero }).unwrap();
    let last = sink.last.unwrap();
    assert_eq!((last.0, last.1.battery_pct, last.1.raw), (6, None, unknown));
    let mut excess = bytes;
    excess[5..9].copy_from_slice(&0x447a0001u32.to_le_bytes());
    let over = Notification { payload: &excess, ..zero };
    assert_eq!(sink.accept(7, over), Err(DecodeError::OverRange));
    assert_eq!(sink.last, Some(last));
    sink.select(None);
    assert_eq!(sink.accept(8, zero), Err(DecodeError::NoSession));
    assert_eq!(sink.last, None);
    let fresh = Session { selection: 4, connection: 10, ..session };
    sink.select(Some(fresh));
    sink.accept(9, Notification { session: fresh, ..event }).unwrap();
    assert_eq!(sink.last, Some((9, first.1)));
}
