//! Per-subscription FIFO. The producer and consumer serialize only push/pop.
//! Decode and perform I/O outside that critical section. Drain through the
//! loss marker before replacing the subscription or advancing its clock.
use crate::ble_frame::Frame;
use atomfast_core::decoder::Session;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Overflow {
    pub session: Session,
    pub first_us: u64,
    pub last_us: u64,
    /// Callback count, including malformed input. Not a count of measurements.
    pub callbacks: u64,
    pub saturated: bool,
}

#[derive(Debug, Clone, Copy)]
pub enum Event {
    Data(Frame),
    Loss(Overflow),
}

#[derive(Debug, PartialEq, Eq)]
#[must_use]
pub enum Push {
    Queued,
    Foreign,
    Reversed,
    Overflow,
}

pub struct Inbox<const N: usize> {
    session: Session,
    slots: [Option<(Frame, Option<Overflow>)>; N],
    head: usize,
    len: usize,
    watermark: u64,
    pending: Option<Overflow>,
}

impl<const N: usize> Inbox<N> {
    pub fn new(session: Session, subscribed_us: u64) -> Self {
        const {
            assert!(N > 0);
        }
        Self {
            session,
            slots: [None; N],
            head: 0,
            len: 0,
            watermark: subscribed_us,
            pending: None,
        }
    }

    pub fn push(&mut self, frame: Frame) -> Push {
        if frame.session != self.session {
            return Push::Foreign;
        }
        if frame.at_us < self.watermark {
            return Push::Reversed;
        }
        self.watermark = frame.at_us;
        if self.len == N {
            let last = (self.head + N - 1) % N;
            let (_, after) = self.slots[last].as_mut().expect("full queue has a tail");
            let loss = after.get_or_insert(Overflow {
                session: self.session,
                first_us: frame.at_us,
                last_us: frame.at_us,
                callbacks: 0,
                saturated: false,
            });
            loss.last_us = frame.at_us;
            if let Some(count) = loss.callbacks.checked_add(1) {
                loss.callbacks = count;
            } else {
                loss.saturated = true;
            }
            return Push::Overflow;
        }
        let tail = (self.head + self.len) % N;
        self.slots[tail] = Some((frame, None));
        self.len += 1;
        Push::Queued
    }

    /// Loss metadata belongs to the preceding frame and never occupies a
    /// data slot. Report it before returning the next frame.
    pub fn pop(&mut self) -> Option<Event> {
        if let Some(loss) = self.pending.take() {
            return Some(Event::Loss(loss));
        }
        let (frame, after) = self.slots[self.head].take()?;
        self.pending = after;
        self.head = (self.head + 1) % N;
        self.len -= 1;
        Some(Event::Data(frame))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    const S: Session = Session {
        selection: 1,
        connection: 2,
        device: 3,
    };
    fn frame(us: u64) -> Frame {
        Frame::capture(S, us, 12, &[0; 13])
    }

    #[test]
    fn loss_precedes_later_data_across_wrap() {
        let mut q = Inbox::<2>::new(S, 0);
        assert_eq!(q.push(frame(1)), Push::Queued);
        assert_eq!(q.push(frame(2)), Push::Queued);
        assert_eq!(q.push(frame(3)), Push::Overflow);
        assert_eq!(q.push(frame(4)), Push::Overflow);
        assert!(matches!(q.pop(),Some(Event::Data(f)) if f.at_us==1));
        assert!(matches!(q.pop(),Some(Event::Data(f)) if f.at_us==2));
        assert_eq!(q.push(frame(4)), Push::Queued);
        assert!(
            matches!(q.pop(),Some(Event::Loss(l)) if (l.first_us,l.last_us,l.callbacks,l.saturated)==(3,4,2,false))
        );
        assert!(matches!(q.pop(),Some(Event::Data(f)) if f.at_us==4));
        assert!(q.pop().is_none());
    }

    #[test]
    fn later_loss_does_not_merge_across_an_accepted_frame() {
        let mut q = Inbox::<1>::new(S, 10);
        assert_eq!(q.push(frame(9)), Push::Reversed);
        let mut old = frame(900);
        old.session.connection = 1;
        assert_eq!(q.push(old), Push::Foreign);
        assert_eq!(q.push(frame(10)), Push::Queued);
        assert_eq!(q.push(frame(11)), Push::Overflow);
        assert!(matches!(q.pop(), Some(Event::Data(_))));
        assert!(matches!(q.pop(),Some(Event::Loss(l)) if l.callbacks==1));
        assert_eq!(q.push(frame(12)), Push::Queued);
        assert_eq!(q.push(frame(13)), Push::Overflow);
        assert!(matches!(q.pop(),Some(Event::Data(f)) if f.at_us==12));
        assert!(matches!(q.pop(),Some(Event::Loss(l)) if l.first_us==13 && l.callbacks==1));
    }
}
