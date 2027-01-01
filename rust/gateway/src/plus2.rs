//! Connection policy for a previously selected Plus2. The adapter supplies
//! the peer address and type from private configuration. No automatic pairing.
//! Reference: gateway C2 (975c802), main/ble_sel.h and main/ble_gw.c.

/// Active discovery only on explicit selection. Values in 0.625 ms units.
pub const ACTIVE_SCAN_INTERVAL: u16 = 0x03c0;
pub const ACTIVE_SCAN_WINDOW: u16 = 0x03c0;
pub const DISCOVERY_MS: u32 = 20_000;
pub const TX_REQUEST_DBM: i8 = 20;
pub const NOTIFY_CCCD: [u8; 2] = [1, 0];
pub const SILENCE_LIMIT_US: u64 = 10_000_000;

/// Observed values for diagnostics only. Let the peer and controller
/// negotiate these parameters. A different result is not a decoding error.
#[derive(Debug, PartialEq, Eq)]
pub struct Link {
    pub interval_ms: u32,
    pub latency: u16,
    pub timeout_ms: u32,
    pub mtu: u16,
}

pub const C2_OBSERVED: Link = Link {
    interval_ms: 2000,
    latency: 0,
    timeout_ms: 6000,
    mtu: 23,
};

#[derive(Default)]
pub(super) struct Retry {
    failures: u8,
}

impl Retry {
    pub(super) fn delay_ms(&self) -> u32 {
        // M1 O-4 allows 40 s for recovery including discovery and first data.
        600u32 << self.failures
    }

    pub(super) fn open_failed(&mut self) -> u32 {
        let wait = self.delay_ms();
        self.failures = (self.failures + 1).min(4);
        wait
    }
}
