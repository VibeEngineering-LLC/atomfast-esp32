//! One pair of buses for one mounted journal. An approved dictionary row
//! identifies a channel but never authorizes physical access on its own.
use super::{Driver, Flash, Page, Running, Scanner};
use crate::{
    afm_store::{Descriptor, Error},
    catalog::environment::Environment,
    placement::{Failure, PAGES},
    poll::{
        self,
        turn::{Adapter, Buses, Event},
        Sensor,
    },
};
use atomfast_core::afm::{Slot, SLOTS};
use core::num::NonZeroU64;

#[derive(PartialEq)]
pub(super) enum State {
    Unclaimed,
    Active,
    PollingFailed,
    Stopped,
}

/// Supplied by the physical owner only after the corresponding Queue::enable_*
/// preconditions have been checked, including warm-up and device continuity.
pub enum Permit {
    Sht45,
    Scd43 { warmup_us: NonZeroU64 },
    Bmp580 { address: u8, chip: u8 },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome {
    Stored { stream: u32, seq: u64, order: u64 },
    Rejected(poll::Request, poll::Outcome),
}

/// Keep outside the acquisition stack. Do not reuse an adapter with outstanding
/// callbacks. Disable each channel before shutdown and quiesce the hardware.
pub struct Poller<A> {
    io: A,
    buses: Buses,
    instance: [u8; 24],
    boot: u64,
    now: u64,
    indices: [u32; 4],
    pending: [Option<Event>; 2],
    completed: [Option<Outcome>; 2],
    attempted: Option<Slot>,
}

impl<A: Adapter> Poller<A> {
    /// Revoke an outstanding operation even after a storage failure.
    pub fn disable(&mut self, sensor: Sensor, revision: u64, now: u64) -> bool {
        if now < self.now || !self.buses.disable(sensor, revision, now, &mut self.io) {
            return false;
        }
        self.now = now;
        self.indices[sensor as usize] = 0;
        true
    }

    /// On error keep both unread events and any successful first result.
    pub fn pending(&self) -> &[Option<Event>; 2] {
        &self.pending
    }
    pub fn completed(&self) -> &[Option<Outcome>; 2] {
        &self.completed
    }
    /// Compare this exact candidate with the recovered journal before restart.
    pub fn attempted(&self) -> Option<&Slot> {
        self.attempted.as_ref()
    }
}

impl<D: Driver, S: Scanner, F: Flash> Running<'_, D, S, F> {
    /// After a failed poll, do not use any journal service if this is true.
    /// Otherwise the independent BLE path can continue on the unchanged root.
    pub fn environment_recovery_required(&self) -> bool {
        self.environment == State::Stopped || !self.journal.settled()
    }

    /// Exactly one owner per boot. No enabled channels on return.
    pub fn environment<A: Adapter>(&mut self, io: A) -> Option<Poller<A>> {
        if self.environment != State::Unclaimed {
            return None;
        }
        self.environment = State::Active;
        Some(Poller {
            io,
            buses: Buses::new(),
            instance: self.journal.instance(),
            boot: self.boot(),
            now: 0,
            indices: [0; 4],
            pending: [None, None],
            completed: [None, None],
            attempted: None,
        })
    }

    fn check_environment<A>(&self, poller: &Poller<A>, now: u64) -> Result<(), Failure<F::Error>> {
        if self.environment_recovery_required() {
            return Err(Error::Uncertain.into());
        }
        if self.environment != State::Active
            || poller.instance != self.journal.instance()
            || poller.boot != self.boot()
            || now < poller.now
        {
            return Err(Failure::Mismatch);
        }
        Ok(())
    }

    pub fn enable_environment<A: Adapter>(
        &mut self,
        poller: &mut Poller<A>,
        now: u64,
        index: u32,
        approved: Environment,
        permit: Permit,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<(), Failure<F::Error>> {
        self.check_environment(poller, now)?;
        if approved.config_revision > self.active().map_or(0, |a| a.generation)
            || self.journal.environment_row(index, d, p)? != approved
        {
            return Err(Failure::Mismatch);
        }
        let b = approved.binding;
        let rev = approved.revision;
        let io = &mut poller.io;
        let ok = match permit {
            Permit::Sht45 => poller.buses.enable_sht45(b, rev, now, io),
            Permit::Scd43 { warmup_us } => poller.buses.enable_scd43(b, rev, now, warmup_us, io),
            Permit::Bmp580 { address, chip } => {
                poller.buses.enable_bmp580(b, rev, now, address, chip, io)
            }
        };
        if !ok {
            return Err(Failure::Mismatch);
        }
        poller.indices[b.sensor as usize] = index;
        poller.now = now;
        Ok(())
    }

    /// Run between BLE handoffs. Process internal then external in registration
    /// order. After an append error retire both buses. Check
    /// environment_recovery_required before continuing BLE acquisition.
    pub fn poll_environment<A: Adapter>(
        &mut self,
        poller: &mut Poller<A>,
        now: u64,
        targets: [u32; 3],
        d: &mut Descriptor,
        map: &mut Page,
        p: &mut Page,
    ) -> Result<[Option<Outcome>; 2], Failure<F::Error>> {
        self.check_environment(poller, now)?;
        if poller.indices == [0; 4] {
            return Ok([None, None]);
        }
        if targets[2] == 0
            || targets.into_iter().map(u64::from).sum::<u64>() != (PAGES * SLOTS) as u64
        {
            return Err(crate::placement::Error::Targets.into());
        }
        poller.now = now;
        poller.completed = [None, None];
        poller.pending = poller.buses.tick(now, &mut poller.io);
        for (i, pending) in poller.pending.iter_mut().enumerate() {
            let Some(event) = pending.as_ref() else {
                continue;
            };
            let (sensor, read_us) = match event {
                Event::Rejected(r, why) => {
                    poller.completed[i] = Some(Outcome::Rejected(*r, *why));
                    *pending = None;
                    continue;
                }
                Event::Sht45(s) => (s.binding.sensor, s.read_us),
                Event::Scd43(s) => (s.binding.sensor, s.read_us),
                Event::Bmp580(s) => (s.binding.sensor, s.read_us),
            };
            let generation = self.journal.generation();
            match self.journal.append_environment(
                poller.indices[sensor as usize],
                read_us,
                event,
                &mut poller.attempted,
                targets,
                d,
                map,
                p,
            ) {
                Ok((stream, seq, order)) => {
                    poller.completed[i] = Some(Outcome::Stored { stream, seq, order });
                    *pending = None;
                }
                Err(e) => {
                    poller.buses.cancel_pending(&mut poller.io);
                    if self.journal.settled() && self.journal.generation() == generation {
                        self.environment = State::PollingFailed;
                    } else {
                        self.environment = State::Stopped;
                        if let Some(task) = self.gateway.radio() {
                            task.stop_for_recovery();
                        }
                    }
                    return Err(e);
                }
            }
        }
        Ok(poller.completed)
    }
}
