//! Persist BLE handoffs before acknowledging them. The AFQ1 loss table
//! describes registered records only. Counts below are pre-registration.
use super::{
    events::{self, Event},
    registration, Descriptor, Error, Flash, Page, Store,
};
use crate::radio_task::{Pending, Record};
use atomfast_core::{
    decoder::DecodeError,
    ledger::{Arrival, STALE_US},
};
const BASE: usize = events::END;
pub(crate) const END: usize = BASE + 56;
const _: () = assert!(END <= super::DESCRIPTOR);
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Diagnostics {
    pub rejected: u64,
    pub callbacks: u64,
    pub saturated: bool,
    pub control_lost: bool,
    pub last_rejection: u8,
    pub open_seq: u64,
    pub open_boot: u64,
    pub begin_us: u64,
    ticket: u64,
}
fn get(b: &[u8], k: usize) -> u64 {
    u64::from_le_bytes(b[k..k + 8].try_into().unwrap())
}
fn put(b: &mut [u8], k: usize, v: u64) {
    b[k..k + 8].copy_from_slice(&v.to_le_bytes())
}
pub(crate) fn rejection(r: DecodeError) -> u8 {
    use DecodeError::*;
    match r {
        NoSession => 1,
        WrongDevice => 2,
        StaleSelection => 3,
        StaleConnection => 4,
        WrongService => 5,
        WrongCharacteristic => 6,
        UnsupportedFormat => 7,
        WrongLength => 8,
        InvalidRate => 9,
        OverRange => 10,
        InvalidDose => 11,
    }
}
pub(super) fn new_boot(d: &mut Descriptor) {
    put(d, BASE + 48, 0)
}
impl Diagnostics {
    pub(crate) fn read(d: &Descriptor, instance: [u8; 24]) -> Option<Self> {
        let m = &d[BASE..END];
        if m == [0; 56] {
            return Some(Self::default());
        }
        if &m[..5] != b"M1RX\x01" || m[5] > 3 || m[6] > 11 || m[7] != 0 {
            return None;
        }
        let state = Self {
            rejected: get(m, 8),
            callbacks: get(m, 16),
            saturated: m[5] & 1 != 0,
            control_lost: m[5] & 2 != 0,
            last_rejection: m[6],
            open_seq: get(m, 24),
            open_boot: get(m, 32),
            begin_us: get(m, 40),
            ticket: get(m, 48),
        };
        if (state.rejected == 0) != (state.last_rejection == 0)
            || (state.open_seq == 0) != (state.open_boot == 0)
            || (state.open_seq == 0 && state.begin_us != 0)
            || state.open_seq > registration::last(d, instance, 8)?
            || state.open_boot > registration::read(d, instance)?.boot
        {
            return None;
        }
        Some(state)
    }
    fn write(self, d: &mut Descriptor) {
        let m = &mut d[BASE..END];
        m[..5].copy_from_slice(b"M1RX\x01");
        m[5] = u8::from(self.saturated) | u8::from(self.control_lost) << 1;
        m[6] = self.last_rejection;
        for (i, v) in [
            self.rejected,
            self.callbacks,
            self.open_seq,
            self.open_boot,
            self.begin_us,
            self.ticket,
        ]
        .iter()
        .enumerate()
        {
            put(m, 8 + i * 8, *v)
        }
    }
}
/// True means a reading is still owed to AFM1.
impl<F: Flash> Store<'_, F> {
    pub fn diagnostics(&mut self, p: &mut Page) -> Result<Diagnostics, Error<F::Error>> {
        let instance = self.instance();
        Diagnostics::read(self.active_descriptor(p)?, instance).ok_or(Error::Dependencies)
    }
    pub(crate) fn record_ingress(
        &mut self,
        pending: Pending,
        before_raw: bool,
        revision: u64,
        config: u64,
        d: &mut Descriptor,
        map: &mut Page,
        p: &mut Page,
    ) -> Result<bool, Error<F::Error>> {
        if self.staged() || self.uncertain() || pending.ticket == 0 {
            return Err(Error::Conflict);
        }
        d.copy_from_slice(self.active_descriptor(p)?);
        let instance = self.instance();
        let boot = registration::read(d, instance)
            .ok_or(Error::Dependencies)?
            .boot;
        let mut state = Diagnostics::read(d, instance).ok_or(Error::Dependencies)?;
        if boot == 0 || pending.ticket < state.ticket {
            return Err(Error::Conflict);
        }
        let at = pending.at_us;
        let mut start = None;
        let mut reading = false;
        match pending.record {
            Record::Overflow {
                callbacks,
                saturated,
                control_lost,
            } => {
                if callbacks == 0 && !control_lost {
                    return Err(Error::Dependencies);
                }
                state.callbacks = state
                    .callbacks
                    .checked_add(u64::from(callbacks))
                    .ok_or(Error::Exhausted)?;
                state.saturated |= saturated;
                state.control_lost |= control_lost;
                start = Some((9u8, at));
            }
            Record::Update(u) => {
                if let Some(last) = u.gap_after {
                    let boundary = last
                        .at_us
                        .checked_add(STALE_US)
                        .ok_or(Error::Dependencies)?;
                    if boundary >= at {
                        return Err(Error::Dependencies);
                    }
                    start = Some((5, boundary));
                }
                match u.arrival {
                    Arrival::Reading(r, _) => {
                        if r.at_us != at || r.session != pending.session {
                            return Err(Error::Conflict);
                        }
                        reading = true;
                    }
                    Arrival::Rejected(reason) => {
                        state.rejected = state.rejected.checked_add(1).ok_or(Error::Exhausted)?;
                        state.last_rejection = rejection(reason);
                    }
                    Arrival::Timer if start.is_none() => return Err(Error::Dependencies),
                    Arrival::Timer => {}
                }
            }
        }
        if state.ticket == pending.ticket {
            return Ok(reading);
        }
        if before_raw {
            // Reserve the gap before the raw root can become durable. Keep
            // the previous ticket until readback so a retry sees the opening
            // but never treats the new sample as already accounted for.
            if !reading || start.is_none() {
                return Err(Error::Conflict);
            }
            if state.open_seq == 0 {
                let stream = self.device_stream(d, pending.session.device, config, revision, p)?;
                self.publish_interval(
                    state, boot, at, revision, config, stream, false, start, d, map, p,
                )?;
            }
            return Ok(true);
        }
        let close = reading && state.open_seq != 0;
        if state.open_seq != 0 {
            start = None
        }
        if !close && start.is_none() && reading {
            return Ok(true);
        }
        state.ticket = pending.ticket;
        if !close && start.is_none() {
            #[cfg(feature = "f1")]
            let previous = crate::f1_observer::records::Root::checked(p);
            state.write(d);
            self.publish_status(d, p)?;
            if self.diagnostics(p)? != state {
                return Err(Error::Dependencies);
            }
            #[cfg(feature = "f1")]
            {
                use crate::f1_observer::records::{time, transition, Root};
                if pending.observed != 0 && &p[64..] == d {
                    transition(
                        previous,
                        Root::checked(p),
                        2,
                        pending.observed,
                        None,
                        time(at),
                    );
                } else {
                    crate::f1_observer::live::lost(time(at));
                }
            }
            return Ok(false);
        }
        let stream = if close && cfg!(feature = "f1-local") {
            let opening = self.event(state.open_seq, d, map, p)?;
            u32::from_le_bytes(opening[120..124].try_into().unwrap())
        } else {
            self.device_stream(d, pending.session.device, config, revision, p)?
        };
        self.publish_interval(
            state, boot, at, revision, config, stream, reading, start, d, map, p,
        )?;
        Ok(reading)
    }
    /// A reading was published but its closure may have been interrupted.
    /// If the opening has already left the FIFO or the latest row precedes
    /// it, retain the open interval. Clocks from different boots never mix.
    pub(crate) fn finish_interrupted_gap(
        &mut self,
        boot: u64,
        at: u64,
        config: u64,
        order: u64,
        d: &mut Descriptor,
        map: &mut Page,
        p: &mut Page,
    ) -> Result<bool, Error<F::Error>> {
        let state = self.diagnostics(p)?;
        let opening = match self.event(state.open_seq, d, map, p) {
            Ok(row) => row,
            Err(Error::InvalidEdit) => return Ok(false),
            Err(e) => return Err(e),
        };
        if get(&opening, 16) >= order {
            return Ok(false);
        }
        let instance = self.instance();
        if state.open_boot == 0
            || state.open_boot > boot
            || registration::read(d, instance)
                .ok_or(Error::Dependencies)?
                .boot
                != boot
            || get(&opening, 24) != state.open_boot
            || get(&opening, 152) != state.open_boot
            || get(&opening, 80) != state.begin_us
            || !matches!(opening[64], 5 | 9)
            || opening[141] != 5
            || opening[96..120] != instance
            || !registration::is_raw_stream(u32::from_le_bytes(
                opening[120..124].try_into().unwrap(),
            ))
        {
            return Err(Error::Dependencies);
        }
        self.publish_interval(
            state,
            boot,
            at,
            crate::manifest::EVENT_DICTIONARY,
            config,
            u32::from_le_bytes(opening[120..124].try_into().unwrap()),
            true,
            None,
            d,
            map,
            p,
        )?;
        Ok(true)
    }
    /// Reconcile the last proven raw boundary before advancing the boot.
    /// This is unknown coverage, not a timestamp or cause for the reset.
    /// The event and its open pointer share a root, so a cut before Boot::begin
    /// cannot produce another opening when recovery runs again.
    pub(crate) fn open_boot_gap(
        &mut self,
        boot: u64,
        at: u64,
        config: u64,
        stream: u32,
        d: &mut Descriptor,
        map: &mut Page,
        p: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        d.copy_from_slice(self.active_descriptor(p)?);
        let instance = self.instance();
        let state = Diagnostics::read(d, instance).ok_or(Error::Dependencies)?;
        if boot == 0
            || registration::read(d, instance)
                .ok_or(Error::Dependencies)?
                .boot
                != boot
            || state.open_seq != 0
        {
            return Err(Error::Conflict);
        }
        self.publish_interval(
            state,
            boot,
            at,
            crate::manifest::EVENT_DICTIONARY,
            config,
            stream,
            false,
            Some((9, at)),
            d,
            map,
            p,
        )
    }
    fn publish_interval(
        &mut self,
        mut state: Diagnostics,
        boot: u64,
        at: u64,
        revision: u64,
        config: u64,
        stream: u32,
        reading: bool,
        start: Option<(u8, u64)>,
        d: &mut Descriptor,
        map: &mut Page,
        p: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        let instance = self.instance();
        let close = reading && state.open_seq != 0;
        #[cfg(feature = "f1-local")]
        if config == 0 {
            return Err(Error::Dependencies);
        }
        let next = registration::last(d, instance, 8)
            .and_then(|v| v.checked_add(1))
            .ok_or(Error::Exhausted)?;
        let mut payload = [0; 128];
        let mut code = 11u8;
        payload[32..56].copy_from_slice(&instance);
        if !registration::is_raw_stream(stream) {
            return Err(Error::Dependencies);
        }
        payload[56..60].copy_from_slice(&stream.to_le_bytes());
        payload[76] = 1;
        put(&mut payload, 8, 1);
        put(&mut payload, 88, boot);
        if close {
            payload[77] = 22;
            if state.open_boot == boot {
                if at < state.begin_us {
                    return Err(Error::Dependencies);
                }
                payload[77] |= 1;
                put(&mut payload, 16, state.begin_us)
            }
            put(&mut payload, 24, at);
            put(&mut payload, 96, state.open_seq);
            payload[104] = 1;
            state.open_seq = 0;
            state.begin_us = 0;
            state.open_boot = 0;
        } else {
            let (kind, begin) = start.ok_or(Error::Dependencies)?;
            code = kind;
            payload[77] = 5;
            put(&mut payload, 16, begin);
            if reading {
                payload[77] |= 2;
                put(&mut payload, 24, at)
            } else {
                state.open_seq = next;
                state.begin_us = begin;
                state.open_boot = boot
            }
        }
        payload[0] = code;
        payload[4] = code;
        let e = Event {
            next_seq: next,
            dictionary_revision: revision,
            config_revision: config,
            mono_us: at,
            payload: &payload,
        };
        #[cfg(feature = "f1-local")]
        let staged = super::catalog::source_change(
            d,
            self.generation().checked_add(1).ok_or(Error::Exhausted)?,
        );
        self.event_with_state(
            self.generation(),
            e,
            d,
            map,
            p,
            |b, r| b[64..] == payload && r == revision,
            |d| {
                #[cfg(feature = "f1-local")]
                if let Some(link) = staged {
                    super::catalog::apply_source(d, &link)
                }
                state.write(d)
            },
        )?;
        #[cfg(feature = "f1-local")]
        if let Some(link) = staged {
            let index = super::catalog::source_count(d);
            if super::catalog::source_change(d, self.generation()) != Some(link)
                || self.source(index, p)?.config_revision != config
                || super::catalog::stream_at(p, index) != Some(stream)
            {
                return Err(Error::Dependencies);
            }
        }
        if self.diagnostics(p)? != state {
            return Err(Error::Dependencies);
        }
        Ok(())
    }
}
