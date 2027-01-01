//! Bounded callback handoff. One serialized native producer, one owner.
//! If a data event does not fit, freeze delivery until the accepted prefix
//! and its loss report are consumed. Losing a control transition also
//! invalidates the driver state and requires explicit recovery.
use std::sync::{
    atomic::{AtomicU32, Ordering},
    mpsc::{self, Receiver, SyncSender, TryRecvError},
};

const FAULT: u32 = 1 << 31;
const MAX: u32 = FAULT - 1;

pub struct Producer<T> {
    queue: SyncSender<T>,
    loss: AtomicU32,
}

pub struct Consumer<T>(Receiver<T>);

#[derive(Debug, PartialEq, Eq)]
pub enum Read<T> {
    Item(T),
    Gap {
        callbacks: u32,
        saturated: bool,
        control_lost: bool,
    },
    Empty,
}

pub fn channel<T>(slots: usize) -> (Producer<T>, Consumer<T>) {
    let (tx, rx) = mpsc::sync_channel(slots);
    (
        Producer {
            queue: tx,
            loss: AtomicU32::new(0),
        },
        Consumer(rx),
    )
}

impl<T> Producer<T> {
    /// No waits for capacity, no device or journal calls from here.
    pub fn offer(&self, value: T, control: bool) {
        self.try_offer(value, control);
    }
    pub(crate) fn try_offer(&self, value: T, control: bool) -> bool {
        if self.loss.load(Ordering::Acquire) == 0 && self.queue.try_send(value).is_ok() {
            return true;
        }
        self.lost(control);
        false
    }

    pub fn lost(&self, control: bool) {
        let _ = self
            .loss
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                let count = n & MAX;
                Some(
                    (n & FAULT)
                        | if control {
                            FAULT | count
                        } else {
                            (count + 1).min(MAX)
                        },
                )
            });
    }
}

impl<T> Consumer<T> {
    pub fn next(&self, producer: &Producer<T>) -> Read<T> {
        // Observe the barrier before probing the FIFO. No inserts are
        // possible behind it until the single consumer acknowledges it.
        let barrier = producer.loss.load(Ordering::Acquire);
        match self.0.try_recv() {
            Ok(v) => Read::Item(v),
            Err(TryRecvError::Empty) if barrier == 0 => Read::Empty,
            Err(_) => {
                let n = producer.loss.swap(0, Ordering::AcqRel);
                Read::Gap {
                    callbacks: n & MAX,
                    saturated: (n & MAX) == MAX,
                    control_lost: n & FAULT != 0,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accepted_prefix_then_gap_then_resumption() {
        let (tx, rx) = channel(2);
        tx.offer(1, false);
        tx.offer(2, true);
        tx.offer(3, false);
        assert_eq!(rx.next(&tx), Read::Item(1));
        tx.offer(4, false);
        assert_eq!(rx.next(&tx), Read::Item(2));
        assert_eq!(
            rx.next(&tx),
            Read::Gap {
                callbacks: 2,
                saturated: false,
                control_lost: false
            }
        );
        tx.offer(5, false);
        assert_eq!(rx.next(&tx), Read::Item(5));
        assert_eq!(rx.next(&tx), Read::Empty);
    }
    #[test]
    fn control_failure_is_not_a_measurement() {
        let (tx, rx) = channel(1);
        tx.offer(1, false);
        tx.offer(2, true);
        tx.offer(3, false);
        assert_eq!(rx.next(&tx), Read::Item(1));
        assert_eq!(
            rx.next(&tx),
            Read::Gap {
                callbacks: 1,
                saturated: false,
                control_lost: true
            }
        );
        tx.loss.store(MAX, Ordering::Release);
        tx.lost(false);
        tx.lost(true);
        assert_eq!(
            rx.next(&tx),
            Read::Gap {
                callbacks: MAX,
                saturated: true,
                control_lost: true
            }
        );
    }
}
