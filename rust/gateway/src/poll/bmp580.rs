//! Bosch BMP5 SensorAPI v1.5.0, forced pressure measurement only.
//! The owner must independently verify BMP580 model, instance, location,
//! warm-up and configuration. CHIP_ID is shared across a sensor family.
//! Keep exclusive, continuous access to this instance throughout the cycle.
//! Before any I/O verify the physical binding. Report interruptions, resets,
//! NACKs and partial transfers as Fault. Never infer identity from the address.
use super::{Binding, Bus, Outcome, Queue, Request, Sensor};
use atomfast_core::channel::{Channel, Input, Raw};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    /// Register and exact byte count, one combined transaction.
    Read(u8, u8),
    /// Register and value.
    Write(u8, u8),
}

pub enum Reply<'a> {
    Ack,
    Data(&'a [u8]),
    Fault,
}

pub enum Event {
    Pending,
    Rejected(Outcome),
    Sample(Sample),
}

pub struct Sample {
    pub binding: Binding,
    pub revision: u64,
    pub read_us: u64,
    pressure_pa: f64,
}

impl Sample {
    pub fn inputs(&self) -> [Input; 1] {
        [Input {
            channel: Channel::Pressure,
            raw: Raw::Present(self.pressure_pa),
        }]
    }
}

#[derive(Clone, Copy)]
enum Phase {
    Chip,
    Status,
    Config,
    Source,
    Baseline,
    Force,
    Ready,
    Data,
}

#[derive(Clone, Copy)]
pub(super) struct Cycle {
    address: u8,
    chip: u8,
    odr: u8,
    phase: Phase,
    start: Option<u64>,
}

impl Cycle {
    pub(super) fn reset(&mut self) -> Option<u64> {
        self.phase = Phase::Chip;
        self.odr = 0;
        self.start.take()
    }
}

impl Queue {
    /// Explicit admission only, after independent owner checks. The adapter
    /// must supply an initialized sensor in standby with deep standby disabled,
    /// pressure and data-ready enabled, and approved oversampling/filtering.
    /// chip is the expected family ID from the approved configuration.
    pub fn enable_bmp580(
        &mut self,
        binding: Binding,
        revision: u64,
        now: u64,
        address: u8,
        chip: u8,
    ) -> bool {
        if binding.sensor != Sensor::Bmp580
            || !matches!(address, 0x46 | 0x47)
            || !matches!(chip, 0x50 | 0x51)
            || !self.configure(binding.sensor, revision, Some(binding), now)
        {
            return false;
        }
        self.slots[1].bmp580 = Some(Cycle {
            address,
            chip,
            odr: 0,
            phase: Phase::Chip,
            start: None,
        });
        true
    }

    fn bmp580_cycle(&self, r: Request) -> Option<Cycle> {
        let slot = &self.slots[1];
        if self.pending != Some(r)
            || slot.revision != Some(r.revision)
            || slot.binding != Some(r.binding)
        {
            return None;
        }
        slot.bmp580
    }

    pub fn bmp580_action(&self, r: Request) -> Option<(Bus, u8, Action)> {
        use Phase::*;
        let cycle = self.bmp580_cycle(r)?;
        let action = match cycle.phase {
            Chip => Action::Read(0x01, 1),
            Status => Action::Read(0x28, 1),
            Config => Action::Read(0x36, 2),
            Source => Action::Read(0x15, 1),
            Baseline | Ready => Action::Read(0x27, 1),
            Force => Action::Write(0x37, cycle.odr | 2),
            Data => Action::Read(0x1d, 6),
        };
        Some((self.bus, cycle.address, action))
    }

    /// observed_identity comes from the adapter's independent instance
    /// check, never from Request. None means continuity cannot be verified.
    pub fn bmp580_finish(
        &mut self,
        r: Request,
        now: u64,
        observed_identity: Option<u64>,
        reply: Reply<'_>,
    ) -> Event {
        use Phase::*;
        let Some(mut cycle) = self.bmp580_cycle(r) else {
            if r.binding.sensor == Sensor::Bmp580 {
                self.finish(r, now, false);
            }
            return Event::Rejected(Outcome::Obsolete);
        };
        let start = cycle.start.unwrap_or(r.started_us);
        if observed_identity != Some(r.binding.identity)
            || !(r.started_us..=r.started_us.saturating_add(Self::TRANSFER_US)).contains(&now)
            || now.saturating_sub(start) >= 2 * u64::from(r.binding.period_us.get())
        {
            return Event::Rejected(self.finish(r, now, false));
        }
        let mut due = now;
        cycle.phase = match (cycle.phase, reply) {
            (Chip, Reply::Data([id])) if *id == cycle.chip => {
                cycle.start = Some(r.started_us);
                Status
            }
            // NVM ready, no NVM or command errors.
            (Status, Reply::Data([s])) if s & 0x0e == 2 => Config,
            (Config, Reply::Data([osr, odr])) if osr & 0x40 != 0 && odr & 0x83 == 0x80 => {
                cycle.odr = *odr;
                Source
            }
            (Source, Reply::Data([src])) if src & 1 != 0 => Baseline,
            // Require a fresh DRDY transition, reject an intervening reset.
            (Baseline, Reply::Data([s])) if s & 0x11 == 0 => Force,
            (Force, Reply::Ack) => {
                // One queue transfer interval is our scheduling choice,
                // not a guaranteed conversion duration. DRDY is mandatory.
                let Some(next) = now.checked_add(Self::TRANSFER_US) else {
                    return Event::Rejected(self.finish(r, now, false));
                };
                due = next;
                Ready
            }
            (Ready, Reply::Data([s])) if s & 0x11 == 1 => Data,
            (Data, Reply::Data([_, _, _, lo, mid, hi])) => {
                let pressure_pa = f64::from(u32::from_le_bytes([*lo, *mid, *hi, 0])) / 64.;
                // Limit reported values to the project's characterized range.
                if !(30_000.0..=110_000.0).contains(&pressure_pa) {
                    return Event::Rejected(self.finish(r, now, false));
                }
                return match self.complete(r, now, true, true) {
                    Outcome::Accepted => Event::Sample(Sample {
                        binding: r.binding,
                        revision: r.revision,
                        read_us: now,
                        pressure_pa,
                    }),
                    other => Event::Rejected(other),
                };
            }
            _ => return Event::Rejected(self.finish(r, now, false)),
        };
        self.pending = None;
        self.slots[1].bmp580 = Some(cycle);
        self.slots[1].due = due;
        Event::Pending
    }
}
