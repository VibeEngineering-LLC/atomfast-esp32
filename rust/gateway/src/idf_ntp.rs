//! Single board network owner. The detached worker owns no application
//! references and exits when its sole sender is dropped. Only station
//! epochs permit queries.
#[cfg(not(feature = "f1-local"))]
use super::probe::{deliver, Delivery};
use crate::network_worker::{apply_clock, can_sample};
use crate::{
    network_worker::{Port, Request},
    sntp::{self, Reply, Schedule},
    time_inbox::{Inbox, Observation},
    wall::Wall,
};
use core::{
    sync::atomic::{
        AtomicU32,
        Ordering::{Acquire, Release},
    },
    time::Duration,
};
use esp_idf_sys as sys;
use std::{
    net::{Ipv4Addr, SocketAddr},
    sync::mpsc::{Receiver, RecvTimeoutError},
    thread,
};

static LINK: AtomicU32 = AtomicU32::new(0);
static INBOX: Inbox = Inbox::new();
fn ticks() -> Option<u64> {
    // SAFETY: ESP timer is initialized before the application task.
    u64::try_from(unsafe { sys::esp_timer_get_time() }).ok()
}
pub(super) fn current(link: u32) -> bool {
    link != 0 && LINK.load(Acquire) == link
}
#[inline(never)]
fn fetch(link: u32) -> Reply {
    // Bound name lookup independently of the UDP exchange and its RTT.
    let Some(end) = ticks().and_then(|t| t.checked_add(3_000_000)) else {
        return Reply::Failed;
    };
    let Some(ip) = super::wait::resolve("pool.ntp.org", || {
        if !current(link) {
            return None;
        }
        end.checked_sub(ticks()?).filter(|&n| n > 0)
    }) else {
        return Reply::Failed;
    };
    let peer = SocketAddr::from((ip, 123));
    if LINK.load(Acquire) != link {
        return Reply::Failed;
    }
    let mut nonce = [0u8; 8];
    // SAFETY: fixed writable buffer, the SDK retains no pointer.
    unsafe { sys::esp_fill_random(nonce.as_mut_ptr().cast(), nonce.len()) };
    sntp::exchange(peer, nonce, ticks)
}
#[cfg(not(feature = "f1-local"))]
use {core::sync::atomic::AtomicBool, std::sync::Arc};
#[cfg(not(feature = "f1-local"))]
type Job = std::vec::Vec<Delivery>;
#[cfg(feature = "f1-local")]
type Job = ();

fn run(rx: Receiver<Request<Job>>) {
    let mut last = 0;
    let mut schedule = Schedule::new();
    let mut sample = crate::memory::Interval(0);
    loop {
        // A job wakes us immediately. Always recheck the station and the
        // SNTP schedule after waking, even under continuous load.
        let request = match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(q) => Some(q),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        #[cfg(feature = "f1-local")]
        let _ = request;
        let link = LINK.load(Acquire);
        if link == 0 {
            continue;
        }
        if link != last {
            schedule.reconnect();
            last = link;
        }
        let Some(now) = ticks() else {
            continue;
        };
        if !schedule.ready(now) {
            #[cfg(not(feature = "f1-local"))]
            if let Some(q) = request {
                if schedule.admits(q.end) {
                    deliver(q, || (LINK.load(Acquire), ticks()));
                }
            }
            // Keep the next two poll periods clear. No heap walk in
            // acquisition, supervision, DNS or the timed SNTP exchange.
            if let Some(at) = ticks() {
                if LINK.load(Acquire) == link && can_sample(&schedule, &mut sample, at) {
                    crate::memory::idle_sample(at);
                }
            }
            continue;
        }
        #[cfg(not(feature = "f1-local"))]
        drop(request);
        let mut reply = fetch(link);
        let end = ticks().unwrap_or(now);
        if LINK.load(Acquire) == link {
            match reply {
                Reply::Sample(m, t, elapsed, server) => {
                    if !INBOX.offer(Observation {
                        link,
                        received: m,
                        utc: t,
                        elapsed,
                        server,
                    }) {
                        reply = Reply::Failed;
                    }
                }
                _ => {
                    INBOX.offer(Observation {
                        link,
                        received: end,
                        utc: 0,
                        elapsed: 0,
                        server: 0,
                    });
                }
            }
        }
        schedule.finish(end, reply);
    }
}

pub struct Service {
    addr: Option<Ipv4Addr>,
    generation: u32,
    since: u64,
    port: Port<Job>,
    until: u64,
    pending: Option<Observation>,
}
impl Service {
    pub fn new() -> Self {
        Self {
            addr: None,
            generation: 0,
            since: 0,
            port: Port::new(),
            until: 0,
            pending: None,
        }
    }
    pub fn link(&mut self, addr: Option<Ipv4Addr>, now: u64) -> bool {
        if addr.is_some() {
            self.port.ensure(now, |rx| {
                let ok = thread::Builder::new()
                    .stack_size(crate::memory::NETWORK_STACK)
                    .spawn(move || run(rx))
                    .is_ok();
                if !ok {
                    std::eprintln!("M1 network worker unavailable");
                }
                ok
            });
        }
        if self.addr == addr {
            return false;
        }
        LINK.store(0, Release);
        self.addr = addr;
        self.until = 0;
        self.pending = None;
        INBOX.take();
        self.since = now;
        if addr.is_some() {
            if let Some(epoch) = self.generation.checked_add(1) {
                self.generation = epoch;
                LINK.store(epoch, Release);
            }
        }
        true
    }
    #[cfg(not(feature = "f1-local"))]
    pub(super) fn admits(&self, end: u64) -> bool {
        end < self.until
    }
    #[cfg(not(feature = "f1-local"))]
    pub(super) fn offer(
        &self,
        end: u64,
        stop: Arc<AtomicBool>,
        payload: Delivery,
    ) -> Result<(), ()> {
        if !self.admits(end) {
            return Err(());
        }
        // Keep the endpoint and channel handles off the receiver stack.
        let mut work = std::vec::Vec::new();
        work.try_reserve_exact(1).map_err(|_| ())?;
        work.push(payload);
        self.port.offer(Request {
            epoch: self.generation,
            end,
            stop,
            payload: work,
        })
    }
    pub fn apply(&mut self, now: u64, wall: &mut Wall) {
        if self.addr.is_none() {
            return;
        }
        if let Some(pair) = self.pending.take().or_else(|| INBOX.take()) {
            if pair.link != self.generation {
                return;
            }
            if pair.received > now {
                self.pending = Some(pair);
                return;
            }
            apply_clock(
                pair,
                self.generation,
                self.since,
                now,
                wall,
                &mut self.until,
            );
        }
    }
}
