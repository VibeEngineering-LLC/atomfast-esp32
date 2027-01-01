//! SHT45-AD1B, Sensirion SHT4x v7.3 §1 and §§4.1–4.7.
//! One Queue request per physical transfer (including STOP). No heater.
//! The adapter must keep the selected controller fixed, pair each response
//! with its request and report NACK, incomplete I/O or bus reset as Fault.
use super::{Binding, Bus, Outcome, Queue, Request, Sensor};
use atomfast_core::channel::{Channel, Input, Raw};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Write(u8),
    ReadSix,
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

/// Raw channel inputs only. No calibration or suitability for protection implied.
pub struct Sample {
    pub binding: Binding,
    pub revision: u64,
    pub read_us: u64,
    words: [u16; 2],
}

impl Sample {
    pub fn inputs(&self) -> [Input; 2] {
        let [t, rh] = self.words.map(f64::from);
        [
            Input {
                channel: Channel::Temperature,
                raw: Raw::Present(-45.0 + 175.0 * t / 65535.0),
            },
            Input {
                channel: Channel::Humidity,
                raw: Raw::Present((-6.0 + 125.0 * rh / 65535.0).clamp(0.0, 100.0)),
            },
        ]
    }
}

#[derive(Clone, Copy)]
enum Phase {
    Identify,
    Serial,
    Measure,
    Read,
    Recheck([u16; 2], u64),
    Confirm([u16; 2], u64),
}

#[derive(Clone, Copy)]
pub(super) struct Cycle {
    phase: Phase,
    start: Option<u64>,
}

impl Cycle {
    const NEW: Self = Self {
        phase: Phase::Identify,
        start: None,
    };

    pub(super) fn reset(&mut self) -> Option<u64> {
        core::mem::replace(self, Self::NEW).start
    }
}

fn word([hi, lo, check]: [u8; 3]) -> Option<u16> {
    let mut crc = 0xffu8;
    for byte in [hi, lo] {
        crc ^= byte;
        for _ in 0..8 {
            crc = (crc << 1) ^ if crc & 0x80 != 0 { 0x31 } else { 0 };
        }
    }
    (crc == check).then_some(u16::from_be_bytes([hi, lo]))
}

fn decode(data: &[u8]) -> Option<[u16; 2]> {
    let &[a, b, c, d, e, f] = data else {
        return None;
    };
    Some([word([a, b, c])?, word([d, e, f])?])
}

fn matches_id(data: &[u8], binding: Binding) -> bool {
    decode(data).is_some_and(|[hi, lo]| (u64::from(hi) << 16 | u64::from(lo)) == binding.identity)
}

impl Queue {
    /// Only after explicit selection, physical model/position verification
    /// and separate warm-up clearance (08 §10). Identity is the two approved
    /// serial words in wire order, never learned from the first response.
    /// Use configure(sensor, newer_revision, None, now) to disable.
    pub fn enable_sht45(&mut self, binding: Binding, revision: u64, now: u64) -> bool {
        if !matches!(binding.sensor, Sensor::IndoorSht45 | Sensor::OutdoorSht45)
            || u32::try_from(binding.identity).is_err()
            || !self.configure(binding.sensor, revision, Some(binding), now)
        {
            return false;
        }
        self.slots[0].sht45 = Some(Cycle::NEW);
        true
    }

    fn active_cycle(&self, r: Request) -> Option<Cycle> {
        let slot = &self.slots[0];
        if self.pending != Some(r)
            || slot.revision != Some(r.revision)
            || slot.binding != Some(r.binding)
        {
            return None;
        }
        slot.sht45
    }

    /// Dispatch only the action returned for the current Queue::start token.
    pub fn sht45_action(&self, r: Request) -> Option<(Bus, u8, Action)> {
        use Phase::*;
        let action = match self.active_cycle(r)?.phase {
            Identify | Recheck(..) => Action::Write(0x89),
            Measure => Action::Write(0xfd),
            Serial | Read | Confirm(..) => Action::ReadSix,
        };
        Some((self.bus, 0x44, action))
    }

    /// No read is scheduled during conversion. Other slots remain eligible.
    pub fn sht45_finish(&mut self, r: Request, now: u64, reply: Reply<'_>) -> Event {
        use Phase::*;
        let Some(mut cycle) = self.active_cycle(r) else {
            if self.index(r.binding.sensor) == Some(0) {
                self.finish(r, now, false);
            }
            return Event::Rejected(Outcome::Obsolete);
        };
        if !(r.started_us..=r.started_us.saturating_add(Self::TRANSFER_US)).contains(&now) {
            return Event::Rejected(self.finish(r, now, false));
        }
        let mut due = now;
        cycle.phase = match (cycle.phase, reply) {
            (Identify, Reply::Ack) => {
                cycle.start = Some(r.started_us);
                Serial
            }
            (Serial, Reply::Data(bytes)) if matches_id(bytes, r.binding) => Measure,
            (Measure, Reply::Ack) => {
                // Fig. 1: wait 10 ms from completed write (tMEAS,h max 8.3 ms).
                let Some(ready) = now.checked_add(10_000) else {
                    return Event::Rejected(self.finish(r, now, false));
                };
                due = ready;
                Read
            }
            (Read, Reply::Data(bytes)) => {
                let Some(words) = decode(bytes) else {
                    return Event::Rejected(self.finish(r, now, false));
                };
                Recheck(words, now)
            }
            (Recheck(words, at), Reply::Ack) => Confirm(words, at),
            (Confirm(words, read_us), Reply::Data(bytes)) if matches_id(bytes, r.binding) => {
                return match self.complete(r, now, true, true) {
                    Outcome::Accepted => Event::Sample(Sample {
                        binding: r.binding,
                        revision: r.revision,
                        read_us,
                        words,
                    }),
                    other => Event::Rejected(other),
                };
            }
            _ => return Event::Rejected(self.finish(r, now, false)),
        };
        self.pending = None;
        self.slots[0].sht45 = Some(cycle);
        self.slots[0].due = due;
        Event::Pending
    }
}
