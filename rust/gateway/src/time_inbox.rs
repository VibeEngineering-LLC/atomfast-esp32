//! One nonblocking SNTP handoff. The UDP worker offers one observation and the
//! owner loop takes it. An occupied slot preserves the earlier observation.
use core::sync::atomic::{
    AtomicU32,
    Ordering::{Acquire, Relaxed, Release},
};

const EMPTY: u32 = 0;
const BUSY: u32 = 1;
const READY: u32 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Observation {
    pub link: u32,
    pub received: u64,
    pub utc: i64,
    pub elapsed: u32,
    pub server: u32,
}
impl Observation {
    pub(crate) fn apply(self, link: u32, since: u64, now: u64, wall: &mut crate::wall::Wall) {
        if self.link != link
            || link == 0
            || self.received <= since
            || self.received > now
            || self.received - since < u64::from(self.elapsed)
            || self.server > self.elapsed
        {
            return;
        }
        if self.utc == 0 {
            wall.network(false, None);
            return;
        }
        let wait = now - self.received;
        if let Some(utc) = i64::try_from(wait)
            .ok()
            .and_then(|d| self.utc.checked_add(d))
        {
            wall.install_sample(now, utc, self.elapsed, self.server, wait);
        }
    }
}
pub struct Inbox {
    link: AtomicU32,
    elapsed: AtomicU32,
    server: AtomicU32,
    state: AtomicU32,
    mono_lo: AtomicU32,
    mono_hi: AtomicU32,
    utc_lo: AtomicU32,
    utc_hi: AtomicU32,
}

impl Default for Inbox {
    fn default() -> Self {
        Self::new()
    }
}

impl Inbox {
    pub const fn new() -> Self {
        Self {
            state: AtomicU32::new(EMPTY),
            link: AtomicU32::new(0),
            elapsed: AtomicU32::new(0),
            server: AtomicU32::new(0),
            mono_lo: AtomicU32::new(0),
            mono_hi: AtomicU32::new(0),
            utc_lo: AtomicU32::new(0),
            utc_hi: AtomicU32::new(0),
        }
    }

    /// Claim EMPTY once. Acquire pairs with the previous consumer's release
    /// so the observation words cannot be overwritten until all reads have completed.
    pub fn offer(&self, sample: Observation) -> bool {
        if self
            .state
            .compare_exchange(EMPTY, BUSY, Acquire, Relaxed)
            .is_err()
        {
            return false;
        }
        let (mono, utc) = (sample.received, sample.utc);
        self.link.store(sample.link, Relaxed);
        self.elapsed.store(sample.elapsed, Relaxed);
        self.server.store(sample.server, Relaxed);
        self.mono_lo.store(mono as u32, Relaxed);
        self.mono_hi.store((mono >> 32) as u32, Relaxed);
        self.utc_lo.store(utc as u32, Relaxed);
        self.utc_hi.store(((utc as u64) >> 32) as u32, Relaxed);
        self.state.store(READY, Release);
        true
    }

    /// Only a successful acquisition of READY observes the published words.
    /// Keep BUSY until all fields have been copied.
    pub fn take(&self) -> Option<Observation> {
        self.state
            .compare_exchange(READY, BUSY, Acquire, Relaxed)
            .ok()?;
        let mono =
            u64::from(self.mono_lo.load(Relaxed)) | (u64::from(self.mono_hi.load(Relaxed)) << 32);
        let utc =
            u64::from(self.utc_lo.load(Relaxed)) | (u64::from(self.utc_hi.load(Relaxed)) << 32);
        let sample = Observation {
            link: self.link.load(Relaxed),
            received: mono,
            utc: utc as i64,
            elapsed: self.elapsed.load(Relaxed),
            server: self.server.load(Relaxed),
        };
        self.state.store(EMPTY, Release);
        Some(sample)
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::{sync::Barrier, thread};

    #[test]
    fn old_connection_and_delayed_install() {
        let inbox = Inbox::new();
        let mut wall = crate::wall::Wall::default();
        let sample = Observation {
            link: 1,
            received: 450001,
            utc: 1700000000000000,
            elapsed: 350001,
            server: 250000,
        };
        assert!(inbox.offer(sample));
        assert!(!inbox.offer(Observation { link: 2, ..sample }));
        let saved = inbox.take().unwrap();
        assert_eq!(saved, sample);
        // A stale publisher can race a link transition even after the slot was drained.
        saved.apply(2, 1, 450101, &mut wall);
        assert_eq!(wall.at(450101), None);
        saved.apply(1, 100001, 450101, &mut wall);
        assert_eq!(wall.at(450101), None);
        saved.apply(1, 1, 450000, &mut wall);
        assert_eq!(wall.at(450101), None);
        saved.apply(1, 1, 450101, &mut wall);
        assert_eq!(wall.at(450100), None);
        assert_eq!(wall.at(450101), Some(sample.utc + 100));
        let mut text = std::string::String::new();
        wall.fields(450101, &mut text).unwrap();
        for field in [
            r#""ntp_exchange_us":350001"#,
            r#""ntp_server_us":250000"#,
            r#""ntp_path_us":100001"#,
            r#""ntp_install_delay_us":100"#,
        ] {
            assert!(text.contains(field), "{text}");
        }
        let failure = Observation {
            link: 0,
            received: 450123,
            utc: 0,
            elapsed: 0,
            server: 0,
        };
        failure.apply(1, 1, 450130, &mut wall);
        assert!(wall.synced());
        Observation { link: 1, ..failure }.apply(1, 1, 450130, &mut wall);
        assert!(!wall.synced());
    }
    fn pair(received: u64, utc: i64) -> Observation {
        Observation {
            link: received as u32,
            received,
            utc,
            elapsed: (received >> 32) as u32,
            server: utc as u32,
        }
    }
    #[test]
    fn full_slot_preserves_original_pair_and_can_be_reused() {
        let inbox = Inbox::new();
        assert_eq!(inbox.take(), None);
        for (mono, utc) in [
            (0, 0),
            (u64::MAX, i64::MIN),
            (1 << 32, i64::MAX),
            (0xfedc_ba98_7654_3210, -0x0123_4567_89ab_cdef),
        ] {
            assert!(inbox.offer(pair(mono, utc)));
            assert!(!inbox.offer(pair(!mono, !utc)));
            assert_eq!(inbox.take(), Some(pair(mono, utc)));
            assert_eq!(inbox.take(), None);
        }
    }

    #[test]
    fn neither_side_touches_a_partially_transferred_pair() {
        let inbox = Inbox::new();
        inbox.state.store(BUSY, Relaxed);
        inbox.utc_hi.store(42, Relaxed);
        assert!(!inbox.offer(pair(1, 2)));
        assert_eq!(inbox.take(), None);
        assert_eq!(inbox.state.load(Relaxed), BUSY);
        assert_eq!(inbox.utc_hi.load(Relaxed), 42);
    }

    #[test]
    fn concurrent_consumer_receives_exactly_the_accepted_sequence() {
        let inbox = Inbox::new();
        let start = Barrier::new(2);
        // Bounded loops with no retries. Compare the actual accepted and
        // received subsequences even when one thread is scheduled first.
        thread::scope(|scope| {
            let producer = scope.spawn(|| {
                let mut accepted = std::vec::Vec::new();
                start.wait();
                for i in 1..=32768u64 {
                    let mono = (i << 32) | (!i & 0xffff_ffff);
                    let utc = mono.rotate_left(21) as i64;
                    if inbox.offer(pair(mono, utc)) {
                        accepted.push(pair(mono, utc));
                    }
                }
                accepted
            });
            let mut received = std::vec::Vec::new();
            start.wait();
            for _ in 0..32768 {
                if let Some(pair) = inbox.take() {
                    received.push(pair);
                }
            }
            let accepted = producer.join().unwrap();
            if let Some(pair) = inbox.take() {
                received.push(pair);
            }
            assert!(!accepted.is_empty());
            assert_eq!(received.len(), accepted.len());
            for (actual, expected) in received.iter().zip(&accepted) {
                assert_eq!(actual, expected);
            }
            assert_eq!(inbox.take(), None);
        });
    }
}
