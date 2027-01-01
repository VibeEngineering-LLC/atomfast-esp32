//! One worker, one outstanding query. Only the numeric cookie crosses
//! the SDK queue. Cancellation detaches even if the SDK never calls back.
use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use std::{net::Ipv4Addr, sync::Mutex};

pub(crate) fn dns_name(name: &str) -> bool {
    name.len() <= 253
        && name.bytes().any(|b| b.is_ascii_alphabetic())
        && name.split('.').all(|s| {
            (1..=63).contains(&s.len())
                && !s.starts_with('-')
                && !s.ends_with('-')
                && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

const SLICE_US: u64 = 10_000;
struct Slot {
    serial: u32,
    name: [u8; 64],
    reply: Option<Ipv4Addr>,
}
pub(crate) struct Resolver {
    slot: Mutex<Slot>,
    active: AtomicU32,
    ready: AtomicU32,
}

impl Resolver {
    pub(crate) const fn new() -> Self {
        Self {
            slot: Mutex::new(Slot {
                serial: 0,
                name: [0; 64],
                reply: None,
            }),
            active: AtomicU32::new(0),
            ready: AtomicU32::new(0),
        }
    }
    // Called on tcpip_thread. Copy while holding the slot. Never wait
    // for the worker or hold a lock across a call into lwIP.
    pub(crate) fn name(&self, id: u32) -> Option<[u8; 64]> {
        let slot = self.slot.try_lock().ok()?;
        (slot.serial == id && self.active.load(SeqCst) == id).then_some(slot.name)
    }
    pub(crate) fn finish(&self, id: u32, reply: Option<Ipv4Addr>) {
        let Ok(mut slot) = self.slot.try_lock() else {
            return;
        };
        if id == slot.serial && self.active.load(SeqCst) == id && self.ready.load(SeqCst) != id {
            slot.reply = reply;
            drop(slot);
            self.ready.store(id, SeqCst);
        }
    }
    pub(crate) fn resolve(
        &self,
        host: &str,
        mut left: impl FnMut() -> Option<u64>,
        post: impl FnOnce(u32) -> bool,
        mut sleep: impl FnMut(u64),
    ) -> Option<Ipv4Addr> {
        if left()? == 0 || host.len() >= 64 || !dns_name(host) {
            return None;
        }
        let id = {
            let mut slot = self.slot.try_lock().ok()?;
            if self.active.load(SeqCst) != 0 {
                return None;
            }
            slot.serial = slot.serial.checked_add(1)?;
            slot.name.fill(0);
            slot.name[..host.len()].copy_from_slice(host.as_bytes());
            slot.reply = None;
            self.active.store(slot.serial, SeqCst);
            slot.serial
        };
        let mut answer = None;
        if post(id) {
            while let Some(us) = left().filter(|&us| us > 0) {
                if self.ready.load(SeqCst) == id {
                    answer = self.slot.try_lock().ok().and_then(|s| s.reply);
                    break;
                }
                sleep(us.min(SLICE_US));
            }
        }
        self.active.store(0, SeqCst);
        left().filter(|&us| us > 0).and(answer)
    }
}

// poll uses integer milliseconds. Never round a sub-ms remainder up
// or poll in a zero-timeout loop. Recheck cancellation after wakeup.
#[cfg(any(test, not(feature = "f1-local")))]
pub(crate) fn connected(
    mut left: impl FnMut() -> Option<u64>,
    mut poll: impl FnMut(u64) -> Option<bool>,
) -> bool {
    while let Some(us) = left().filter(|&us| us >= 1000) {
        match poll(us.min(SLICE_US) / 1000) {
            Some(true) => return left().is_some_and(|us| us > 0),
            Some(false) => (),
            None => break,
        }
    }
    false
}
#[cfg(test)]
mod tests {
    use super::*;
    use core::cell::Cell;

    const IP: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);
    #[test]
    fn lost_callback_timeout_then_late_delivery_during_sntp() {
        let dns = Resolver::new();
        let first = Cell::new(0);
        let left = Cell::new(25_000);
        assert_eq!(
            dns.resolve(
                "db.test",
                || Some(left.get()),
                |id| {
                    first.set(id);
                    true
                },
                |us| left.set(left.get() - us)
            ),
            None
        );
        assert_eq!(left.get(), 0);
        assert!(dns.name(first.get()).is_none());
        let mut slept = false;
        assert_eq!(
            dns.resolve(
                "pool.ntp.org",
                || Some(200),
                |id| {
                    assert_ne!(id, first.get());
                    assert_eq!(&dns.name(id).unwrap()[..13], b"pool.ntp.org\0");
                    dns.finish(first.get(), Some(Ipv4Addr::LOCALHOST));
                    true
                },
                |_| {
                    assert!(!slept);
                    slept = true;
                    dns.finish(dns.active.load(SeqCst), Some(IP));
                }
            ),
            Some(IP)
        );
        assert!(slept);
    }

    #[test]
    fn cancel_on_wake_even_with_a_reply_and_retry() {
        let dns = Resolver::new();
        let live = Cell::new(true);
        let id = Cell::new(0);
        assert_eq!(
            dns.resolve(
                "a",
                || live.get().then_some(100),
                |i| {
                    id.set(i);
                    true
                },
                |_| {
                    dns.finish(id.get(), Some(IP));
                    live.set(false);
                }
            ),
            None
        );
        assert_eq!(
            dns.resolve(
                "a",
                || Some(500),
                |i| {
                    dns.finish(i, None);
                    true
                },
                |_| panic!()
            ),
            None
        );
        assert_eq!(
            dns.resolve(
                "a",
                || Some(500),
                |i| {
                    dns.finish(i, Some(IP));
                    true
                },
                |_| panic!()
            ),
            Some(IP)
        );
    }

    #[test]
    fn invalid_inputs_queue_refusal_and_no_id_reuse() {
        let dns = Resolver::new();
        for host in ["", "a\0b", "192.0.2.1", &"a".repeat(64)] {
            assert_eq!(
                dns.resolve(host, || Some(2), |_| panic!(), |_| panic!()),
                None
            );
        }
        assert_eq!(dns.resolve("a", || None, |_| panic!(), |_| panic!()), None);
        assert_eq!(dns.resolve("a", || Some(2), |_| false, |_| panic!()), None);
        assert_eq!(dns.active.load(SeqCst), 0);
        dns.slot.lock().unwrap().serial = u32::MAX;
        assert_eq!(
            dns.resolve("a", || Some(2), |_| panic!(), |_| panic!()),
            None
        );
    }

    #[test]
    fn sdk_does_not_wait_for_slot_or_keep_a_borrow() {
        let dns = Resolver::new();
        let copy = Cell::new([0u8; 64]);
        assert_eq!(
            dns.resolve(
                "one",
                || Some(100),
                |id| {
                    copy.set(dns.name(id).unwrap());
                    let guard = dns.slot.lock().unwrap();
                    assert!(dns.name(id).is_none());
                    dns.finish(id, Some(Ipv4Addr::LOCALHOST));
                    drop(guard);
                    dns.finish(id, Some(IP));
                    dns.finish(id, None);
                    true
                },
                |_| panic!()
            ),
            Some(IP)
        );
        assert_eq!(
            dns.resolve(
                "two",
                || Some(100),
                |id| {
                    assert_eq!(&copy.get()[..4], b"one\0");
                    assert_eq!(&dns.name(id).unwrap()[..4], b"two\0");
                    false
                },
                |_| panic!()
            ),
            None
        );
    }

    #[test]
    fn stalled_connect_and_late_success() {
        let left = Cell::new(25_000);
        assert!(!connected(
            || Some(left.get()),
            |ms| {
                assert!((1..=10).contains(&ms));
                left.set(left.get() - ms * 1000);
                Some(false)
            }
        ));
        assert_eq!(left.get(), 0);
        assert!(!connected(|| Some(999), |_| panic!()));
        assert!(!connected(
            || Some(left.get() + 1000).filter(|_| left.get() == 0),
            |_| {
                left.set(1);
                Some(true)
            }
        ));
        assert!(connected(|| Some(1000), |_| Some(true)));
        assert!(!connected(|| Some(1000), |_| None));
    }
}
