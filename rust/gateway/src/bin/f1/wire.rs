//! Stop-and-wait binary link. UART0 115200 8N1, 128-byte S3 FIFO.
//! At line rate a drained FIFO holds 11.11 ms. Reject gaps over 10 ms
//! while consuming a frame, including both page boundaries of pair-v1.
//! This is a service policy, not evidence of target scheduling latency.
const POLL_US: i64 = 10_000;
const START_US: i64 = 60_000_000;
const CHUNK_US: i64 = 2_000_000;
const QUIET_US: i64 = 2_000;
pub(super) trait Io {
    fn now(&mut self) -> i64;
    fn read(&mut self) -> i32;
    fn write(&mut self, byte: u8) -> i32;
    fn idle(&mut self) -> bool;
    fn wait(&mut self);
}
pub(super) struct Wire<T> {
    io: T,
    last: Option<i64>,
}
impl<T: Io> Wire<T> {
    pub(super) fn new(io: T) -> Self {
        Self { io, last: None }
    }
    pub(super) fn receive(&mut self, bytes: &mut [u8]) -> Option<()> {
        let start = self.io.now();
        let mut end = start.checked_add(if self.last.is_none() {
            START_US
        } else {
            CHUNK_US
        })?;
        for b in bytes {
            loop {
                let now = self.io.now();
                if now < start || now >= end {
                    return None;
                }
                if let Some(previous) = self.last {
                    if !(0..=POLL_US).contains(&now.checked_sub(previous)?) {
                        return None;
                    }
                    self.last = Some(now);
                }
                match self.io.read() {
                    -2 => {
                        if self.last.is_none() {
                            self.io.wait()
                        }
                    }
                    value @ 0..=255 => {
                        if self.last.is_none() {
                            end = now.checked_add(CHUNK_US)?;
                        }
                        self.last = Some(now);
                        *b = value as u8;
                        break;
                    }
                    _ => return None,
                }
            }
        }
        Some(())
    }
    pub(super) fn boundary(&mut self) -> bool {
        let start = self.io.now();
        loop {
            if self.io.read() != -2 {
                return false;
            }
            let Some(elapsed) = self.io.now().checked_sub(start) else {
                return false;
            };
            if !(0..=POLL_US).contains(&elapsed) {
                return false;
            }
            if elapsed >= QUIET_US {
                self.last = None;
                return true;
            }
        }
    }
    pub(super) fn send(&mut self, bytes: &[u8]) -> Option<()> {
        let start = self.io.now();
        let end = start.checked_add(CHUNK_US)?;
        for &b in bytes {
            loop {
                if !(start..end).contains(&self.io.now()) || self.io.read() != -2 {
                    return None;
                }
                match self.io.write(b) {
                    1 => break,
                    0 => (),
                    _ => return None,
                }
            }
        }
        while !self.io.idle() {
            if !(start..end).contains(&self.io.now()) {
                return None;
            }
        }
        Some(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    #[derive(Default)]
    struct Fake {
        us: i64,
        data: VecDeque<i32>,
        tx: i32,
    }
    impl Io for Fake {
        fn now(&mut self) -> i64 {
            self.us += 50;
            self.us
        }
        fn read(&mut self) -> i32 {
            self.data.pop_front().unwrap_or(-2)
        }
        fn write(&mut self, _: u8) -> i32 {
            self.tx
        }
        fn idle(&mut self) -> bool {
            true
        }
        fn wait(&mut self) {
            self.us += 10_000;
        }
    }
    #[test]
    fn invalid_or_incomplete_rx_never_succeeds() {
        for v in [-1, -3, 256, -2] {
            let mut f = Wire::new(Fake {
                data: [1, v].into(),
                ..Default::default()
            });
            assert!(f.receive(&mut [0; 2]).is_none());
        }
    }
    #[test]
    fn input_boundary_and_service_interval() {
        let mut f = Wire::new(Fake {
            data: [1, 2, 3].into(),
            ..Default::default()
        });
        let mut data = [0; 2];
        f.receive(&mut data).unwrap();
        assert_eq!(data, [1, 2]);
        assert!(!f.boundary());
        let mut f = Wire::new(Fake {
            data: [1, 2].into(),
            ..Default::default()
        });
        f.receive(&mut [0; 1]).unwrap();
        f.io.us += 10_001;
        assert!(f.receive(&mut [0; 1]).is_none());
    }
    #[test]
    fn bounded_tx_or_transport_fault() {
        for status in [0, -1, 1] {
            let mut f = Wire::new(Fake {
                tx: status,
                ..Default::default()
            });
            assert_eq!(f.send(&[2; 256]).is_some(), status == 1);
        }
    }
}
