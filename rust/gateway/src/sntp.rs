//! One unicast SNTP exchange. DNS and socket I/O run outside acquisition.
//! No local calendar is needed. T1/T4 use the same boot's microseconds,
//! T2/T3 use the server's epoch. The echo is a nonce, not a time estimate.
use core::time::Duration;
use std::net::{SocketAddr, UdpSocket};
pub const MIN: i64 = 1_577_836_800_000_000;
pub const MAX: i64 = 4_102_444_800_000_000;
const UNIX: u32 = 2_208_988_800;
const MILLION: u64 = 1_000_000;
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Reply {
    /// Local receive tick, estimated UTC, elapsed exchange and remote processing (µs).
    Sample(u64, i64, u32, u32),
    BackOff,
    Failed,
}
fn unpack(bytes: &[u8]) -> Option<i64> {
    let word = u64::from_be_bytes(bytes.try_into().ok()?);
    if word == 0 {
        return None;
    }
    // The supported Unix interval spans the NTP rollover once.
    let seconds = ((word >> 32) as u32).wrapping_sub(UNIX);
    let fraction = (u64::from(word as u32) * MILLION) >> 32;
    let value = (u64::from(seconds) * MILLION + fraction) as i64;
    (MIN..=MAX).contains(&value).then_some(value)
}
fn parse(bytes: &[u8], nonce: [u8; 8], sent: u64, received: u64) -> Reply {
    if bytes.len() != 48
        || nonce == [0; 8]
        || bytes[24..32] != nonce
        || bytes[0] & 7 != 4
        || !matches!((bytes[0] >> 3) & 7, 3 | 4)
    {
        return Reply::Failed;
    }
    if bytes[1] == 0 {
        return Reply::BackOff;
    }
    if bytes[0] >> 6 == 3 || bytes[1] > 15 {
        return Reply::Failed;
    }
    let (Some(t2), Some(t3), Some(elapsed)) = (
        unpack(&bytes[32..40]),
        unpack(&bytes[40..48]),
        received.checked_sub(sent),
    ) else {
        return Reply::Failed;
    };
    if elapsed > 3 * MILLION || t3 < t2 || t3 - t2 > elapsed as i64 {
        return Reply::Failed;
    }
    let utc = t3 + (elapsed as i64 - (t3 - t2)) / 2;
    if utc > MAX {
        return Reply::Failed;
    }
    Reply::Sample(received, utc, elapsed as u32, (t3 - t2) as u32)
}
pub fn exchange(peer: SocketAddr, nonce: [u8; 8], mut now: impl FnMut() -> Option<u64>) -> Reply {
    fn once(
        peer: SocketAddr,
        nonce: [u8; 8],
        now: &mut impl FnMut() -> Option<u64>,
    ) -> Option<Reply> {
        let socket = UdpSocket::bind((std::net::Ipv4Addr::UNSPECIFIED, 0)).ok()?;
        socket.connect(peer).ok()?;
        let timeout = Some(Duration::from_secs(3));
        socket.set_read_timeout(timeout).ok()?;
        socket.set_write_timeout(timeout).ok()?;
        let mut request = [0; 48];
        request[0] = 0x23;
        request[40..].copy_from_slice(&nonce);
        let sent = now()?;
        if socket.send(&request).ok()? != 48 {
            return None;
        }
        let mut bytes = [0; 49];
        let n = socket.recv(&mut bytes).ok()?;
        let received = now()?;
        Some(parse(&bytes[..n], nonce, sent, received))
    }
    once(peer, nonce, &mut now).unwrap_or(Reply::Failed)
}
pub struct Schedule {
    next: u64,
    retry: u64,
    hold: bool,
}
impl Schedule {
    pub fn new() -> Self {
        Self {
            next: 0,
            retry: 30,
            hold: false,
        }
    }
    pub fn ready(&self, now: u64) -> bool {
        now >= self.next
    }
    #[cfg(any(test, not(feature = "f1-local")))]
    pub(crate) fn admits(&self, end: u64) -> bool {
        end < self.next
    }
    // Receipt precedes completion of the worker turn. This bound lets
    // the owner defer a ticket without sharing a mutable schedule.
    pub(crate) fn after_sample(received: u64) -> u64 {
        received.saturating_add(3600 * MILLION)
    }
    pub fn reconnect(&mut self) {
        if !self.hold {
            self.next = 0;
        }
    }
    pub fn finish(&mut self, now: u64, r: Reply) {
        self.hold = r == Reply::BackOff;
        let wait = if r == Reply::Failed {
            let d = self.retry;
            self.retry = (d * 2).min(900);
            d
        } else {
            self.retry = 30;
            self.next = Self::after_sample(now);
            return;
        };
        self.next = now.saturating_add(wait * MILLION);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const N: [u8; 8] = [17; 8];
    fn packet() -> [u8; 48] {
        let mut b = [0; 48];
        b[0] = 0x24;
        b[1] = 2;
        b[24..32].copy_from_slice(&N);
        // 2036 rollover with exactly 1/4 second of server processing.
        b[32..40].copy_from_slice(&0xffff_ffff_e000_0000u64.to_be_bytes());
        b[40..].copy_from_slice(&0x0000_0000_2000_0000u64.to_be_bytes());
        b
    }
    #[test]
    fn crossing_era_uses_only_half_the_network_delay() {
        assert_eq!(
            parse(&packet(), N, 23, 350023),
            Reply::Sample(350023, 2085978496175000, 350000, 250000)
        );
        assert_eq!(parse(&packet(), N, 23, 200023), Reply::Failed);
        assert_eq!(parse(&packet(), N, 23, 22), Reply::Failed);
        assert_eq!(parse(&packet(), N, 23, 3000024), Reply::Failed);
    }
    #[test]
    fn reject_bad_echo_server_and_timestamps() {
        for (i, v) in [
            (0, 0xe4),
            (0, 0x23),
            (0, 0x14),
            (1, 16),
            (24, 0),
            (32, 0x11),
            (40, 0xab),
        ] {
            let mut b = packet();
            b[i] = v;
            assert_eq!(parse(&b, N, 0, 500000), Reply::Failed, "{i}");
        }
        let mut b = packet();
        b[1] = 0;
        assert_eq!(parse(&b, N, 0, 500000), Reply::BackOff);
        assert_eq!(parse(&b[..47], N, 0, 500000), Reply::Failed);
        assert_eq!(parse(&[0; 49], N, 0, 500000), Reply::Failed);
    }
    #[test]
    fn retry_ceiling_and_kod_survive_reconnect() {
        let mut s = Schedule::new();
        for d in [30, 60, 120, 240, 480, 900, 900] {
            let now = s.next;
            s.finish(now, Reply::Failed);
            assert_eq!(s.next - now, d * MILLION);
        }
        s.reconnect();
        assert!(s.ready(0));
        s.finish(0, Reply::BackOff);
        s.reconnect();
        assert!(!s.ready(3600 * MILLION - 1));
        assert!(s.ready(3600 * MILLION));
    }
    #[test]
    fn loopback_request_and_echo() {
        let socket = UdpSocket::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let peer = socket.local_addr().unwrap();
        let worker = std::thread::spawn(move || {
            let mut b = [0; 49];
            let (n, from) = socket.recv_from(&mut b).unwrap();
            assert_eq!(n, 48);
            assert_eq!(b[0], 0x23);
            assert_eq!(b[40..48], N);
            socket.send_to(&packet(), from).unwrap();
        });
        let mut ticks = [23, 350023].into_iter();
        let r = exchange(peer, N, || ticks.next());
        worker.join().unwrap();
        assert_eq!(r, Reply::Sample(350023, 2085978496175000, 350000, 250000));
    }
}
