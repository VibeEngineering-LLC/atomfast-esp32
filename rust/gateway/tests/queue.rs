use atomfast_core::decoder::Session;
use atomfast_gateway::{
    ble_frame::Frame,
    inbox::{Event, Inbox, Push},
};
use std::collections::VecDeque;
const S: Session = Session {
    device: 1,
    selection: 1,
    connection: 1,
};
fn frame(i: u16) -> Frame {
    Frame::capture(S, u64::from(i / 3), i, &[0; 13])
}

#[test]
fn overflow_cannot_permanently_displace_data() {
    let mut q = Inbox::<1>::new(S, 0);
    assert_eq!(q.push(frame(0)), Push::Queued);
    assert_eq!(q.push(frame(1)), Push::Overflow);
    assert!(matches!(q.pop(), Some(Event::Data(_))));
    assert_eq!(q.push(frame(2)), Push::Queued);
    assert!(matches!(q.pop(),Some(Event::Loss(l)) if l.callbacks==1));
    assert!(matches!(q.pop(),Some(Event::Data(f)) if f.handle==2));
}

fn compare<const N: usize>(q: &mut Inbox<N>, log: &mut VecDeque<(u16, bool)>) {
    match q.pop() {
        None => assert!(log.is_empty()),
        Some(Event::Data(f)) => assert_eq!(log.pop_front(), Some((f.handle, true))),
        Some(Event::Loss(l)) => {
            assert_eq!(l.session, S);
            assert!(!l.saturated && l.callbacks > 0);
            assert_eq!(l.first_us, frame(log.front().unwrap().0).at_us);
            for j in 0..l.callbacks {
                let (i, accepted) = log.pop_front().unwrap();
                assert!(!accepted);
                assert!(frame(i).at_us <= l.last_us);
                if j + 1 == l.callbacks {
                    assert_eq!(frame(i).at_us, l.last_us);
                }
            }
        }
    }
}

fn enumerate<const N: usize>() -> (usize, usize) {
    let (mut cases, mut ops) = (0, 0);
    for len in 0..=12 {
        for mask in 0..1usize << len {
            cases += 1;
            ops += len;
            let mut q = Inbox::<N>::new(S, 0);
            let mut log = VecDeque::new();
            for i in 0..len {
                if mask & (1 << i) == 0 {
                    compare(&mut q, &mut log);
                } else {
                    let fits = log.iter().filter(|x| x.1).count() < N;
                    assert_eq!(
                        q.push(frame(i as u16)),
                        if fits { Push::Queued } else { Push::Overflow }
                    );
                    log.push_back((i as u16, fits));
                }
            }
            while !log.is_empty() {
                compare(&mut q, &mut log);
            }
            assert!(q.pop().is_none());
        }
    }
    (cases, ops)
}
#[test]
fn fifo_conserves_every_callback_in_order() {
    for total in [enumerate::<1>(), enumerate::<2>(), enumerate::<3>()] {
        assert_eq!(total, (8191, 90114));
    }
}
