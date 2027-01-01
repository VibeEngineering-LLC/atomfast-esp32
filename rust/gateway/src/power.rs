//! M1 has no supply monitor. These states are not telemetry from the Plus2.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Monitoring {
    NotInstalled,
}

pub const POWER_MONITOR: Monitoring = Monitoring::NotInstalled;
