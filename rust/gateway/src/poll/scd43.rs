//! Sensirion SCD4x v1.7 §§3.1–3.6, 3.9.2, 3.10.2, 3.10.6, 3.12.
//! One transfer including STOP per request. The adapter must guarantee
//! continuity of the identified device while periodic mode is running:
//! neither serial nor variant may be queried in that mode. Report NACK,
//! disconnect, reset, uncertain continuity and incomplete transfers as Fault.
use super::{Binding, Bus, Outcome, Queue, Request, Sensor};
use atomfast_core::channel::{Channel, Input, Raw};
use core::num::NonZeroU64;

const UPDATE_US: u64 = 5_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Write([u8; 2]),
    ReadThree,
    ReadNine,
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
    ppm: u16,
}

impl Sample {
    /// Table 11. Only CO2 belongs to this source in M1.
    pub fn inputs(&self) -> [Input; 1] {
        [Input {
            channel: Channel::Co2,
            raw: Raw::Present(f64::from(self.ppm)),
        }]
    }
}

#[derive(Clone, Copy)]
enum Phase {
    Stop,
    Variant,
    Model,
    Identify,
    Serial,
    Start,
    Status,
    Ready,
    Measure,
    Read,
    Verified,
}

#[derive(Clone, Copy)]
pub(super) struct Cycle {
    phase: Phase,
    warmup_us: NonZeroU64,
    start: Option<u64>,
}

impl Cycle {
    pub(super) fn reset(&mut self) -> Option<u64> {
        use Phase::*;
        self.phase = match self.phase {
            Verified => Status,
            Variant | Model | Identify | Serial => Variant,
            // Start may have reached the device even if the ACK was lost.
            _ => Stop,
        };
        self.start.take()
    }
}

fn word(bytes: &[u8]) -> Option<u16> {
    let &[hi, lo, check] = bytes else { return None };
    let mut crc = 0xffu8;
    for byte in [hi, lo] {
        crc ^= byte;
        for _ in 0..8 {
            crc = (crc << 1) ^ if crc & 0x80 != 0 { 0x31 } else { 0 };
        }
    }
    (crc == check).then_some(u16::from_be_bytes([hi, lo]))
}

fn frame(bytes: &[u8]) -> Option<[u16; 3]> {
    if bytes.len() != 9 {
        return None;
    }
    Some([word(&bytes[..3])?, word(&bytes[3..6])?, word(&bytes[6..])?])
}

fn serial(bytes: &[u8]) -> Option<u64> {
    let [a, b, c] = frame(bytes)?.map(u64::from);
    Some(a << 32 | b << 16 | c)
}

impl Queue {
    /// Caller must establish powered-up idle, approve the binding and supply
    /// a validated upper bound W for this mode (08 §10). No default W.
    /// Disabling the slot cancels polling. The physical owner must separately
    /// restore idle before re-enabling, even after a controller restart.
    pub fn enable_scd43(
        &mut self,
        binding: Binding,
        revision: u64,
        now: u64,
        warmup_us: NonZeroU64,
    ) -> bool {
        if binding.sensor != Sensor::Scd43
            || binding.identity >> 48 != 0
            || u64::from(binding.period_us.get()) < UPDATE_US
            || now
                .checked_add(warmup_us.get())
                .and_then(|t| t.checked_add(UPDATE_US))
                .is_none()
            || !self.configure(binding.sensor, revision, Some(binding), now)
        {
            return false;
        }
        self.slots[1].scd43 = Some(Cycle {
            phase: Phase::Variant,
            warmup_us,
            start: None,
        });
        true
    }

    fn scd43_cycle(&self, r: Request) -> Option<Cycle> {
        let slot = &self.slots[1];
        if self.pending != Some(r)
            || slot.revision != Some(r.revision)
            || slot.binding != Some(r.binding)
        {
            return None;
        }
        slot.scd43
    }

    pub fn scd43_action(&self, r: Request) -> Option<(Bus, u8, Action)> {
        use Phase::*;
        let write = |cmd: u16| Action::Write(cmd.to_be_bytes());
        let action = match self.scd43_cycle(r)?.phase {
            Stop => write(0x3f86),
            Variant => write(0x202f),
            Identify => write(0x3682),
            Start => write(0x21b1),
            Status => write(0xe4b8),
            Measure => write(0xec05),
            Model | Ready => Action::ReadThree,
            Serial | Read => Action::ReadNine,
            Verified => return None,
        };
        Some((self.bus, 0x62, action))
    }

    pub fn scd43_finish(&mut self, r: Request, now: u64, reply: Reply<'_>) -> Event {
        use Phase::*;
        let Some(mut cycle) = self.scd43_cycle(r) else {
            if r.binding.sensor == Sensor::Scd43 {
                self.finish(r, now, false);
            }
            return Event::Rejected(Outcome::Obsolete);
        };
        if !(r.started_us..=r.started_us.saturating_add(Self::TRANSFER_US)).contains(&now)
            || cycle
                .start
                .is_some_and(|start| now.saturating_sub(start) >= UPDATE_US)
        {
            return Event::Rejected(self.finish(r, now, false));
        }
        let (phase, delay) = match (cycle.phase, reply) {
            (Stop, Reply::Ack) => (Variant, 500_000),
            (Variant, Reply::Ack) => (Model, 1000),
            (Model, Reply::Data(b)) if word(b).is_some_and(|v| v >> 12 == 5) => (Identify, 0),
            (Identify, Reply::Ack) => (Serial, 1000),
            (Serial, Reply::Data(b)) if serial(b) == Some(r.binding.identity) => (Start, 0),
            (Start, Reply::Ack) => {
                // Allow a whole signal update after warm-up.
                let Some(wait) = cycle.warmup_us.get().checked_add(UPDATE_US) else {
                    return Event::Rejected(self.finish(r, now, false));
                };
                (Status, wait)
            }
            (Status, Reply::Ack) => {
                cycle.start.get_or_insert(r.started_us);
                (Ready, 1000)
            }

            (Ready, Reply::Data(b)) => match word(b) {
                Some(v) if v & 0x07ff != 0 => (Measure, 0),
                // Normal update jitter. Leave one transfer budget for other
                // traffic and retain the original status deadline and cadence.
                Some(_) => (Status, Self::TRANSFER_US),
                None => return Event::Rejected(self.finish(r, now, false)),
            },
            (Measure, Reply::Ack) => (Read, 1000),
            (Read, Reply::Data(b)) => {
                let Some([ppm @ 0..=40_000, _, _]) = frame(b) else {
                    return Event::Rejected(self.finish(r, now, false));
                };
                cycle.phase = Verified;
                self.slots[1].scd43 = Some(cycle);
                return match self.complete(r, now, true, true) {
                    Outcome::Accepted => Event::Sample(Sample {
                        binding: r.binding,
                        revision: r.revision,
                        read_us: now,
                        ppm,
                    }),
                    other => Event::Rejected(other),
                };
            }
            _ => return Event::Rejected(self.finish(r, now, false)),
        };
        let Some(due) = now.checked_add(delay) else {
            return Event::Rejected(self.finish(r, now, false));
        };
        cycle.phase = phase;
        self.pending = None;
        self.slots[1].scd43 = Some(cycle);
        self.slots[1].due = due;
        Event::Pending
    }
}
