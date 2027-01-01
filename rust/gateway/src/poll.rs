//! Fixed M1 routes. The adapter maps a verified physical identity to a token.
//! Conversion and warm-up waits are outside these single-transfer deadlines.

pub mod bmp580;
pub mod record;
pub mod scd43;
pub mod sht45;
pub mod turn;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Bus {
    Internal,
    External,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Sensor {
    IndoorSht45,
    Scd43,
    OutdoorSht45,
    Bmp580,
}

impl Sensor {
    pub const fn bus(self) -> Bus {
        match self {
            Self::IndoorSht45 | Self::Scd43 => Bus::Internal,
            Self::OutdoorSht45 | Self::Bmp580 => Bus::External,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Binding {
    pub sensor: Sensor,
    pub identity: u64,
    pub period_us: core::num::NonZeroU32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Request {
    pub binding: Binding,
    pub revision: u64,
    pub started_us: u64,
    serial: u64,
}

#[derive(Default)]
struct Slot {
    sht45: Option<sht45::Cycle>,
    scd43: Option<scd43::Cycle>,
    bmp580: Option<bmp580::Cycle>,
    revision: Option<u64>,
    binding: Option<Binding>,
    due: u64,
    enabled_at: u64,
    last: Option<u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome {
    Accepted,
    Failed,
    Obsolete,
    Timeout,
    Pending,
}

pub struct Queue {
    bus: Bus,
    slots: [Slot; 2],
    next: usize,
    serial: u64,
    pending: Option<Request>,
}

impl Queue {
    pub const TRANSFER_US: u64 = 50_000;
    pub const RECOVERY_US: u64 = 200_000;

    pub fn new(bus: Bus) -> Self {
        Self {
            bus,
            slots: Default::default(),
            next: 0,
            serial: 0,
            pending: None,
        }
    }

    fn index(&self, sensor: Sensor) -> Option<usize> {
        if self.bus != sensor.bus() {
            return None;
        }
        Some(match sensor {
            Sensor::IndoorSht45 | Sensor::OutdoorSht45 => 0,
            Sensor::Scd43 | Sensor::Bmp580 => 1,
        })
    }

    /// A detected device is never enabled implicitly. Retain the revision on
    /// disable so a replayed enable cannot silently resurrect a channel.
    pub fn configure(
        &mut self,
        sensor: Sensor,
        revision: u64,
        binding: Option<Binding>,
        now: u64,
    ) -> bool {
        let Some(i) = self.index(sensor) else {
            return false;
        };
        if binding.is_some_and(|b| b.sensor != sensor)
            || self.slots[i].revision.is_some_and(|r| revision <= r)
        {
            return false;
        }
        self.slots[i] = Slot {
            revision: Some(revision),
            binding,
            due: now,
            enabled_at: now,
            ..Slot::default()
        };
        true
    }

    pub fn enabled(&self) -> bool {
        self.slots.iter().any(|slot| slot.binding.is_some())
    }

    pub fn stale(&self, sensor: Sensor, now: u64) -> Option<bool> {
        let s = &self.slots[self.index(sensor)?];
        let age = now.checked_sub(s.last.unwrap_or(s.enabled_at))?;
        Some(age >= 2 * u64::from(s.binding?.period_us.get()))
    }

    /// Call expire before scheduling. One transfer per bus, round-robin on ties.
    pub fn start(&mut self, now: u64) -> Option<Request> {
        if self.pending.is_some() {
            return None;
        }
        for offset in 0..2 {
            let i = (self.next + offset) % 2;
            let s = &self.slots[i];
            let Some(binding) = s.binding else { continue };
            if now < s.due {
                continue;
            }
            self.serial = self.serial.checked_add(1)?;
            let request = Request {
                binding,
                revision: s.revision?,
                started_us: now,
                serial: self.serial,
            };
            self.next = 1 - i;
            self.pending = Some(request);
            return Some(request);
        }
        None
    }

    pub fn expire(&mut self, now: u64) -> Outcome {
        if let Some(r) = self.pending {
            if now.saturating_sub(r.started_us) > Self::TRANSFER_US {
                return self.finish(r, now, false);
            }
        }
        Outcome::Pending
    }

    /// Only Accepted authorizes publication. The adapter validates identity,
    /// device status, warm-up and data integrity before reporting success.
    pub fn finish(&mut self, r: Request, now: u64, valid: bool) -> Outcome {
        self.complete(r, now, valid, false)
    }

    fn complete(&mut self, r: Request, now: u64, valid: bool, verified: bool) -> Outcome {
        if self.pending != Some(r) || now < r.started_us {
            return Outcome::Obsolete;
        }
        self.pending = None;
        let Some(i) = self.index(r.binding.sensor) else {
            return Outcome::Obsolete;
        };
        let s = &mut self.slots[i];
        if s.revision != Some(r.revision) || s.binding != Some(r.binding) {
            return Outcome::Obsolete;
        }
        let period = u64::from(r.binding.period_us.get());
        // An active driver requires verified completion even before its
        // first measurement has a start timestamp.
        let (cycle_start, needs_verification) = if let Some(cycle) = &mut s.sht45 {
            (cycle.reset(), true)
        } else if let Some(cycle) = &mut s.scd43 {
            (cycle.reset(), true)
        } else if let Some(cycle) = &mut s.bmp580 {
            (cycle.reset(), true)
        } else {
            (None, false)
        };
        let late = now - r.started_us > Self::TRANSFER_US;
        if late || !valid || (needs_verification && !verified) {
            s.due = now.saturating_add(period.min(5_000_000));
            return if late {
                Outcome::Timeout
            } else {
                Outcome::Failed
            };
        }
        s.last = Some(now);
        s.due = cycle_start.unwrap_or(r.started_us).saturating_add(period);
        Outcome::Accepted
    }
}

#[cfg(test)]
mod tests {
    use super::{Sensor::*, *};
    fn binding(sensor: Sensor) -> Binding {
        Binding {
            sensor,
            identity: 7,
            period_us: 5_000_000.try_into().unwrap(),
        }
    }

    #[test]
    fn independent_queues_and_recovery() {
        let mut a = Queue::new(Bus::Internal);
        let mut b = Queue::new(Bus::External);
        assert_eq!(a.start(0), None);
        assert!(!a.configure(OutdoorSht45, 1, Some(binding(OutdoorSht45)), 0));
        assert!(a.configure(IndoorSht45, 1, Some(binding(IndoorSht45)), 0));
        assert!(b.configure(OutdoorSht45, 1, Some(binding(OutdoorSht45)), 0));
        let blocked = b.start(0).unwrap();
        let normal = a.start(0).unwrap();
        assert_eq!(a.finish(blocked, 0, true), Outcome::Obsolete);
        assert_eq!(a.finish(normal, 50_000, true), Outcome::Accepted);
        assert_eq!(b.expire(50_001), Outcome::Timeout);
        assert!(b.enabled());
        assert_eq!(b.stale(OutdoorSht45, 10_000_000), Some(true));
        let retry = b.start(10_000_000).unwrap();
        assert_eq!(b.finish(blocked, 10_000_010, true), Outcome::Obsolete);
        assert_eq!(b.finish(retry, 10_000_020, true), Outcome::Accepted);
        assert_eq!(b.stale(OutdoorSht45, 10_000_020), Some(false));
    }

    #[test]
    fn disabled_and_superseded_responses_never_publish() {
        let mut q = Queue::new(Bus::Internal);
        q.configure(Scd43, 1, Some(binding(Scd43)), 0);
        let first = q.start(0).unwrap();
        assert!(q.configure(Scd43, 2, None, 10));
        assert!(!q.configure(Scd43, 1, Some(binding(Scd43)), 11));
        assert_eq!(q.finish(first, 20, true), Outcome::Obsolete);
        assert!(!q.enabled());
        assert_eq!(q.stale(Scd43, 20), None);
        assert_eq!(q.start(20), None);
    }
}
