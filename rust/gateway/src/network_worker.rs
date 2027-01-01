//! One boot owner, one synchronous network consumer. A failed launch
//! leaves no sender and can be retried on a later station poll.
#[cfg(any(test, not(feature = "f1-local")))]
use core::sync::atomic::{AtomicBool, Ordering::Acquire};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
#[cfg(any(test, not(feature = "f1-local")))]
use std::sync::Arc;

#[cfg(all(feature = "f1-local", not(test)))]
pub(crate) type Request<T> = T;

pub(crate) struct Port<T> {
    sender: Option<SyncSender<Request<T>>>,
    retry: u64,
}

impl<T> Port<T> {
    pub(crate) fn new() -> Self {
        Self {
            sender: None,
            retry: 0,
        }
    }

    pub(crate) fn ensure(
        &mut self,
        now: u64,
        launch: impl FnOnce(Receiver<Request<T>>) -> bool,
    ) -> bool {
        if self.sender.is_some() {
            return true;
        }
        if now < self.retry {
            return false;
        }
        let (tx, rx) = sync_channel(1);
        if !launch(rx) {
            self.retry = now.saturating_add(30_000_000);
            return false;
        }
        self.sender = Some(tx);
        true
    }

    #[cfg(any(test, not(feature = "f1-local")))]
    pub(crate) fn offer(&self, request: Request<T>) -> Result<(), ()> {
        self.sender
            .as_ref()
            .ok_or(())?
            .try_send(request)
            .map_err(|_| ())
    }
}

#[cfg(any(test, not(feature = "f1-local")))]
pub(crate) struct Request<T> {
    pub(crate) epoch: u32,
    pub(crate) end: u64,
    pub(crate) stop: Arc<AtomicBool>,
    pub(crate) payload: T,
}

#[cfg(any(test, not(feature = "f1-local")))]
impl<T> Request<T> {
    // Avoid a second result frame above TLS in the size-optimized build.
    #[inline(always)]
    pub(crate) fn perform<R>(
        self,
        mut state: impl FnMut() -> (u32, Option<u64>),
        run: impl FnOnce(T, u64, &AtomicBool) -> R,
    ) -> Option<R> {
        let live = |(epoch, now): (u32, Option<u64>)| {
            epoch != 0
                && self.epoch == epoch
                && now.is_some_and(|t| t < self.end)
                && !self.stop.load(Acquire)
        };
        if !live(state()) {
            return None;
        }
        let result = run(self.payload, self.end, &self.stop);
        live(state()).then_some(result)
    }
}

pub(crate) fn apply_clock(
    pair: crate::time_inbox::Observation,
    generation: u32,
    since: u64,
    now: u64,
    wall: &mut crate::wall::Wall,
    until: &mut u64,
) {
    let before = *wall;
    pair.apply(generation, since, now, wall);
    if *wall != before {
        *until = if wall.synced() {
            crate::sntp::Schedule::after_sample(pair.received)
        } else {
            0
        };
    }
}

pub(crate) fn can_sample(
    schedule: &crate::sntp::Schedule,
    sample: &mut crate::memory::Interval,
    now: u64,
) -> bool {
    !schedule.ready(now.saturating_add(1_000_000)) && sample.due(now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sntp::{Reply, Schedule};
    use core::sync::atomic::Ordering::Release;

    fn task(v: u8) -> Request<u8> {
        Request {
            epoch: 7,
            end: 31,
            stop: Arc::new(AtomicBool::new(false)),
            payload: v,
        }
    }

    #[test]
    fn single_start_backoff_and_backpressure() {
        let mut port = Port::new();
        assert!(!port.ensure(1, |_| false));
        assert!(port.offer(task(0)).is_err());
        assert!(!port.ensure(30_000_000, |_| panic!()));
        let mut rx = None;
        assert!(port.ensure(30_000_001, |r| {
            rx = Some(r);
            true
        }));
        assert!(port.ensure(60_000_001, |_| panic!()));
        let rx = rx.unwrap();
        assert!(port.offer(task(1)).is_ok());
        assert!(port.offer(task(2)).is_err());
        assert_eq!(rx.try_recv().unwrap().payload, 1);
        assert!(port.offer(task(3)).is_ok());
        assert_eq!(rx.try_recv().unwrap().payload, 3);
        drop(rx);
        assert!(port.offer(task(4)).is_err());
    }

    #[test]
    fn no_expired_cross_epoch_or_cancelled_delivery() {
        for state in [(7, Some(31)), (7, None), (8, Some(30)), (0, Some(2))] {
            assert_eq!(task(1).perform(|| state, |_, _, _| panic!()), None::<u8>);
        }
        let q = task(2);
        q.stop.store(true, Release);
        assert_eq!(q.perform(|| (7, Some(1)), |_, _, _| panic!()), None::<u8>);
        assert_eq!(
            task(3).perform(
                || (7, Some(30)),
                |p, _, s| {
                    s.store(true, Release);
                    p
                }
            ),
            None
        );
        for late in [(7, Some(31)), (8, Some(30)), (7, None)] {
            let mut states = [(7, Some(29)), late].into_iter();
            assert_eq!(
                task(4).perform(|| states.next().unwrap(), |p, _, _| p),
                None
            );
        }
        assert_eq!(
            task(5).perform(|| (7, Some(30)), |p, d, _| p + d as u8),
            Some(36)
        );
    }

    #[test]
    fn no_sntp_deadline_crossing_and_delivery_resumes_after_retry() {
        let mut schedule = Schedule::new();
        assert!(!schedule.admits(1));
        schedule.finish(0, Reply::Failed);
        assert!(!schedule.admits(30_000_000));
        schedule.finish(30_000_000, Reply::Failed);
        assert!(schedule.admits(60_000_000));
        assert!(!schedule.admits(90_000_000));
        schedule.reconnect();
        assert!(!schedule.admits(0));
        schedule.finish(90_000_000, Reply::Sample(90_000_000, 1, 0, 0));
        let limit = Schedule::after_sample(90_000_000);
        assert!(schedule.admits(limit - 1));
        assert!(!schedule.admits(limit));
        assert!(!schedule.admits(limit + 1));
        assert_eq!(Schedule::after_sample(u64::MAX), u64::MAX);
    }
    #[test]
    fn lost_time_disables_new_work_until_an_accepted_sample() {
        use crate::{time_inbox::Observation, wall::Wall};
        let mut wall = Wall::default();
        let mut until = 0;
        let sample = Observation {
            link: 4,
            received: 1_000_000,
            utc: 1_700_000_000_000_000,
            elapsed: 1,
            server: 0,
        };
        apply_clock(sample, 4, 1, 1_000_000, &mut wall, &mut until);
        assert!(wall.synced());
        assert_eq!(until, 3_601_000_000);
        let fail = Observation {
            received: until,
            utc: 0,
            ..sample
        };
        apply_clock(fail, 4, 1, until, &mut wall, &mut until);
        assert!(!wall.synced());
        assert_eq!(until, 0);
        let retry = Observation {
            received: 3_631_000_000,
            ..sample
        };
        apply_clock(retry, 4, 1, retry.received, &mut wall, &mut until);
        assert!(wall.synced());
        assert_eq!(until, 7_231_000_000);
    }

    #[test]
    fn samples_between_busy_turns_without_using_the_sntp_reserve() {
        let mut schedule = Schedule::new();
        let mut sample = crate::memory::Interval(0);
        schedule.finish(0, Reply::Sample(0, 1, 0, 0));
        let mut count = 0;
        for i in 1..=120 {
            if can_sample(&schedule, &mut sample, i * 1_000_000) {
                count += 1;
            }
        }
        assert_eq!(count, 4);
        assert!(!can_sample(&schedule, &mut sample, 3_599_000_000));
        assert!(!can_sample(&schedule, &mut sample, 3_600_000_000));
    }
}
