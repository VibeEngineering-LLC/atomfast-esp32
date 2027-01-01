//! One nonblocking start or poll per bus per tick. Use one persistent adapter
//! and one monotonic microsecond clock for all calls. Disable channels before
//! dropping either owner. A new owner must have no outstanding callbacks.
use super::{bmp580, scd43, sht45, Binding, Bus, Outcome, Queue, Request, Sensor};
use core::{num::NonZeroU64, task::Poll};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    Sht45(sht45::Action),
    Scd43(scd43::Action),
    Bmp580(bmp580::Action),
}

/// Return the actual completed token. The optional identity is mandatory
/// for every BMP580 transfer, including writes. It must come from an
/// independent instance check, never the request, address or family ID.
pub enum Reply<'a> {
    Ack(Request, Option<u64>),
    Data(Request, Option<u64>, &'a [u8]),
    Fault,
}

/// All calls must return promptly. Keep controller and buffers separate per
/// request.binding.sensor.bus(). Preserve instance continuity between transfers.
/// Never infer admission from discovery or perform unrequested transactions.
pub trait Adapter {
    /// Validate physical binding before I/O. Start only the given action
    /// with STOP and an independent Queue::TRANSFER_US hardware deadline.
    /// False means no outstanding operation. Refuse while recovery is pending.
    fn start(&mut self, request: Request, address: u8, action: Action) -> bool;
    /// Ready retires this operation. Return Fault on reset, uncertain
    /// continuity, partial transfer, NACK or any transport failure.
    fn poll(&mut self, request: Request) -> Poll<Reply<'_>>;
    /// Revoke this token immediately. Discard late completions. Quiesce or
    /// recover only the affected controller within Queue::RECOVERY_US.
    fn cancel(&mut self, request: Request);
}

pub enum Event {
    Sht45(sht45::Sample),
    Scd43(scd43::Sample),
    Bmp580(bmp580::Sample),
    Rejected(Request, Outcome),
}

pub struct Buses {
    internal: Queue,
    external: Queue,
}

impl Default for Buses {
    fn default() -> Self {
        Self::new()
    }
}

impl Buses {
    pub fn new() -> Self {
        Self {
            internal: Queue::new(Bus::Internal),
            external: Queue::new(Bus::External),
        }
    }

    fn queue(&mut self, sensor: Sensor) -> &mut Queue {
        match sensor.bus() {
            Bus::Internal => &mut self.internal,
            Bus::External => &mut self.external,
        }
    }

    /// Only after all Queue::enable_sht45 owner checks.
    pub fn enable_sht45(
        &mut self,
        b: Binding,
        revision: u64,
        now: u64,
        io: &mut impl Adapter,
    ) -> bool {
        let q = self.queue(b.sensor);
        if !q.enable_sht45(b, revision, now) {
            return false;
        }
        revoke(q, b.sensor, io);
        true
    }

    /// Requires verified idle and warm-up clearance per Queue::enable_scd43.
    pub fn enable_scd43(
        &mut self,
        b: Binding,
        revision: u64,
        now: u64,
        warmup_us: NonZeroU64,
        io: &mut impl Adapter,
    ) -> bool {
        let q = self.queue(b.sensor);
        if !q.enable_scd43(b, revision, now, warmup_us) {
            return false;
        }
        revoke(q, b.sensor, io);
        true
    }

    /// Requires verified instance and configuration per Queue::enable_bmp580.
    pub fn enable_bmp580(
        &mut self,
        b: Binding,
        revision: u64,
        now: u64,
        address: u8,
        chip: u8,
        io: &mut impl Adapter,
    ) -> bool {
        let q = self.queue(b.sensor);
        if !q.enable_bmp580(b, revision, now, address, chip) {
            return false;
        }
        revoke(q, b.sensor, io);
        true
    }

    /// Cancel pending I/O on this slot only. The physical owner handles
    /// device shutdown and must re-establish idle before re-enabling.
    pub fn disable(
        &mut self,
        sensor: Sensor,
        revision: u64,
        now: u64,
        io: &mut impl Adapter,
    ) -> bool {
        let q = self.queue(sensor);
        if !q.configure(sensor, revision, None, now) {
            return false;
        }
        revoke(q, sensor, io);
        true
    }

    /// Terminal storage failure. The runtime retires this pair of queues,
    /// including channels already at the maximum revision.
    pub(crate) fn cancel_pending(&mut self, io: &mut impl Adapter) {
        for q in [&mut self.internal, &mut self.external] {
            if let Some(r) = q.pending.take() {
                io.cancel(r);
            }
        }
    }

    pub fn stale(&self, sensor: Sensor, now: u64) -> Option<bool> {
        match sensor.bus() {
            Bus::Internal => self.internal.stale(sensor, now),
            Bus::External => self.external.stale(sensor, now),
        }
    }

    /// [internal, external]. None means no terminal event on this tick.
    /// Samples carry driver timestamps. No calibration or publication here.
    pub fn tick(&mut self, now: u64, io: &mut impl Adapter) -> [Option<Event>; 2] {
        [
            step(&mut self.internal, now, io),
            step(&mut self.external, now, io),
        ]
    }
}

// Called only after configure has replaced the slot and validated revision.
fn revoke(q: &mut Queue, sensor: Sensor, io: &mut impl Adapter) {
    if let Some(r) = q.pending.filter(|r| r.binding.sensor == sensor) {
        q.pending = None;
        io.cancel(r);
    }
}

fn step(q: &mut Queue, now: u64, io: &mut impl Adapter) -> Option<Event> {
    if let Some(r) = q.pending {
        if now < r.started_us {
            return None;
        }
        let outcome = q.expire(now);
        if outcome != Outcome::Pending {
            io.cancel(r);
            return Some(Event::Rejected(r, outcome));
        }
        return match io.poll(r) {
            Poll::Pending => None,
            Poll::Ready(reply) => complete(q, r, now, reply),
        };
    }
    let r = q.start(now)?;
    let action = match r.binding.sensor {
        Sensor::IndoorSht45 | Sensor::OutdoorSht45 => q
            .sht45_action(r)
            .map(|(bus, a, op)| (bus, a, Action::Sht45(op))),
        Sensor::Scd43 => q
            .scd43_action(r)
            .map(|(bus, a, op)| (bus, a, Action::Scd43(op))),
        Sensor::Bmp580 => q
            .bmp580_action(r)
            .map(|(bus, a, op)| (bus, a, Action::Bmp580(op))),
    };
    if action.is_some_and(|(bus, address, op)| bus == q.bus && io.start(r, address, op)) {
        None
    } else {
        Some(Event::Rejected(r, q.finish(r, now, false)))
    }
}

fn complete(q: &mut Queue, r: Request, now: u64, reply: Reply<'_>) -> Option<Event> {
    let (observed, data) = match reply {
        Reply::Ack(token, id) if token == r => (id, None),
        Reply::Data(token, id, bytes) if token == r => (id, Some(bytes)),
        _ => return Some(Event::Rejected(r, q.finish(r, now, false))),
    };
    if observed.is_some_and(|id| id != r.binding.identity) {
        return Some(Event::Rejected(r, q.finish(r, now, false)));
    }
    match r.binding.sensor {
        Sensor::IndoorSht45 | Sensor::OutdoorSht45 => {
            let reply = data.map_or(sht45::Reply::Ack, sht45::Reply::Data);
            match q.sht45_finish(r, now, reply) {
                sht45::Event::Pending => None,
                sht45::Event::Rejected(outcome) => Some(Event::Rejected(r, outcome)),
                sht45::Event::Sample(s) => Some(Event::Sht45(s)),
            }
        }
        Sensor::Scd43 => {
            let reply = data.map_or(scd43::Reply::Ack, scd43::Reply::Data);
            match q.scd43_finish(r, now, reply) {
                scd43::Event::Pending => None,
                scd43::Event::Rejected(outcome) => Some(Event::Rejected(r, outcome)),
                scd43::Event::Sample(s) => Some(Event::Scd43(s)),
            }
        }
        Sensor::Bmp580 => {
            let reply = data.map_or(bmp580::Reply::Ack, bmp580::Reply::Data);
            match q.bmp580_finish(r, now, observed, reply) {
                bmp580::Event::Pending => None,
                bmp580::Event::Rejected(outcome) => Some(Event::Rejected(r, outcome)),
                bmp580::Event::Sample(s) => Some(Event::Bmp580(s)),
            }
        }
    }
}
