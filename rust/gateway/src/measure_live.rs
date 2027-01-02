//! One locally selected detector per live series. The journal is the only
//! authority for slot allocation and restart state. Scratch stays with owner.
use super::{Driver, Flash, Page, Running, Scanner};
use crate::{
    afm_store::{
        self,
        measure_store::checkpoint::{Checkpoint, MAX_SEGMENTS},
        Descriptor,
    },
    measure_request::Command,
    measure_session::{self, Input, Session},
    measure_space::{Group, Space},
};
use atomfast_core::{
    measure_plan::SavedPlan,
    measurement::{Counts, Event, Phase, Segment, Start},
};
#[derive(Debug, PartialEq)]
pub enum MeasureError<E> {
    Busy,
    State,
    Clock,
    Source,
    Space,
    Storage(afm_store::Error<E>),
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MeasureState {
    pub id: u64,
    pub phase: Phase,
    pub result: u32,
    pub attempt: u32,
    pub progress: Option<Counts>,
    pub total: Counts,
}
pub(super) struct Live {
    id: u64,
    plan: SavedPlan,
    config: u64,
    device: u64,
    selection: u64,
    session: Session,
    budget: Group,
    other: u32,
    watermark: u64,
}
fn error<E>(e: measure_session::Error, storage: Option<afm_store::Error<E>>) -> MeasureError<E> {
    if let Some(e) = storage {
        // Never turn a failed publication into a local fault. Even capacity
        // exhaustion here is a journal error, not a refused reservation.
        return MeasureError::Storage(e);
    }
    match e {
        measure_session::Error::Capacity(_) => MeasureError::Space,
        _ => MeasureError::State,
    }
}
impl<'a, D: Driver, S: Scanner, F: Flash> Running<'a, D, S, F> {
    pub fn attach_segments(&mut self, buf: &'a mut [Segment]) -> bool {
        if self.live.is_some() || buf.len() < MAX_SEGMENTS {
            return false;
        }
        self.trail = Some(buf);
        true
    }
    pub fn measuring(&self) -> bool {
        self.live
            .as_ref()
            .is_some_and(|l| l.session.reservation().2.primary != 0)
    }
    pub fn measure_state(&self) -> Option<MeasureState> {
        let l = self.live.as_ref()?;
        let s = l.session.series();
        let (result, attempt) = s.number();
        Some(MeasureState {
            id: l.id,
            phase: s.phase(),
            result,
            attempt,
            progress: s.progress(),
            total: s.total(),
        })
    }
    pub fn measure_command(
        &mut self,
        now: u64,
        cmd: Command,
        d: &mut Descriptor,
        m: &mut Page,
        p: &mut Page,
    ) -> Result<u64, MeasureError<F::Error>> {
        if let Command::Start(plan) = cmd {
            if self.measuring() {
                return Err(MeasureError::Busy);
            }
            if self.trail.is_none() {
                return Err(MeasureError::Space);
            }
            match plan.start {
                Start::Calendar(due) => {
                    let utc = self.wall().at(now).ok_or(MeasureError::Clock)?;
                    if due < utc || due.abs_diff(utc) > 31 * 86400 * 1_000_000 {
                        return Err(MeasureError::State);
                    }
                }
                Start::History { .. } => return Err(MeasureError::State),
                _ => (),
            }
            let a = self.active().ok_or(MeasureError::Source)?;
            let (source, _, dict) = self.resolved.ok_or(MeasureError::Source)?;
            let b = self.ble_snapshot(now).ok_or(MeasureError::Source)?;
            if !b.current
                || !b.connected
                || a.selection.device != Some(source.device)
                || a.generation != source.config_revision
                || !b.last.is_some_and(|r| {
                    r.session.device == source.device
                        && r.session.selection == a.selection.revision
                        && now
                            .checked_sub(r.at_us)
                            .is_some_and(|dt| dt < atomfast_core::ledger::STALE_US)
                })
            {
                return Err(MeasureError::Source);
            }
            if self
                .gateway
                .radio()
                .is_none_or(|r| r.pending().is_some() || r.selection() != a.selection)
            {
                return Err(MeasureError::Busy);
            }
            let (id, saved, mut budget, other) = self
                .journal
                .new_series(dict, plan, d, m, p)
                .map_err(MeasureError::Storage)?;
            let mut space = Space::restored(&mut budget, other).map_err(|_| MeasureError::Space)?;
            let mut fault = None;
            let session =
                Session::start(&mut space, plan, now, self.wall().at(now), |session, _| {
                    let c = Checkpoint {
                        series: id,
                        config: a.generation,
                        plan: saved,
                        session,
                        closed: &[],
                    };
                    fault = self.journal.save_measure_step(c, None, d, m, p).err();
                    fault.is_none()
                })
                .map_err(|e| error(e, fault))?;
            self.live = Some(Live {
                id,
                plan: saved,
                config: a.generation,
                device: source.device,
                selection: a.selection.revision,
                session,
                budget,
                other,
                watermark: now,
            });
            return Ok(id);
        }
        let (id, e) = match cmd {
            Command::Pause(i) => (i, Event::Pause),
            Command::Resume(i) => (i, Event::Resume { slots: 0 }),
            Command::Stop(i) => (i, Event::Stop),
            _ => return Err(MeasureError::State),
        };
        if !self.measuring()
            || self
                .live
                .as_ref()
                .is_none_or(|l| l.id != id || l.watermark > now)
        {
            return Err(MeasureError::State);
        }
        self.feed(now, e, d, m, p)?;
        Ok(id)
    }
    fn feed(
        &mut self,
        t: u64,
        e: Event,
        d: &mut Descriptor,
        m: &mut Page,
        p: &mut Page,
    ) -> Result<(), MeasureError<F::Error>> {
        Self::apply_live(
            &mut self.live,
            &mut self.trail,
            Input::At(t, e),
            |c, a, _| self.journal.save_measure_step(c, a, d, m, p),
        )
    }
    fn apply_live(
        live: &mut Option<Live>,
        segments: &mut Option<&mut [Segment]>,
        input: Input,
        mut publish: impl FnMut(
            Checkpoint<'_>,
            Option<&atomfast_core::measurement::Attempt>,
            bool,
        ) -> Result<(), afm_store::Error<F::Error>>,
    ) -> Result<(), MeasureError<F::Error>> {
        let l = live.as_mut().ok_or(MeasureError::State)?;
        let trail = segments.as_deref_mut().ok_or(MeasureError::Space)?;
        let t = match input {
            Input::At(t, _) => t,
            Input::Interrupt => l.watermark,
        };
        if t < l.watermark {
            return Err(MeasureError::State);
        }
        loop {
            let n = l.session.reservation().3 as usize;
            if n >= MAX_SEGMENTS && matches!(input, Input::At(_, Event::Resume { .. })) {
                return Err(MeasureError::Space);
            }
            let mut space =
                Space::restored(&mut l.budget, l.other).map_err(|_| MeasureError::Space)?;
            let mut fault = None;
            let out = l
                .session
                .apply(&mut space, input, |session, _, step| {
                    let mut end = n;
                    if let Some(s) = step.segment {
                        let Some(slot) = trail.get_mut(n) else {
                            return false;
                        };
                        *slot = s;
                        end += 1;
                    }
                    let c = Checkpoint {
                        series: l.id,
                        config: l.config,
                        plan: l.plan,
                        session,
                        closed: &trail[..end],
                    };
                    fault = publish(c, step.attempt.as_ref(), step.consumed).err();
                    fault.is_none()
                })
                .map_err(|e| error(e, fault))?;
            l.watermark = if out.consumed {
                t
            } else {
                out.attempt.ok_or(MeasureError::State)?.end_us
            };
            if out.consumed
                || l.session.reservation().2.primary == 0
                || matches!(input, Input::At(_, Event::Timer))
            {
                break;
            }
        }
        Ok(())
    }
    fn local_fault(cause: MeasureError<F::Error>) -> Result<(), MeasureError<F::Error>> {
        match cause {
            MeasureError::Clock
            | MeasureError::Space
            | MeasureError::State
            | MeasureError::Source => (),
            other => return Err(other),
        }
        Ok(())
    }
    /// Interrupt only after the failed transition rolled back. No sample
    /// belongs to the attempt past the last durable watermark. If closing
    /// fails, leave the handoff pending and propagate the original I/O fault.
    pub(super) fn interrupt_local(
        &mut self,
        cause: MeasureError<F::Error>,
        d: &mut Descriptor,
        m: &mut Page,
        p: &mut Page,
    ) -> Result<(), MeasureError<F::Error>> {
        Self::local_fault(cause)?;
        Self::apply_live(
            &mut self.live,
            &mut self.trail,
            Input::Interrupt,
            |c, a, _| self.journal.save_measure_step(c, a, d, m, p),
        )
    }
    pub(super) fn measure_diagnostic(
        &mut self,
        pending: crate::radio_task::Pending,
        d: &mut Descriptor,
        m: &mut Page,
        p: &mut Page,
    ) -> Result<(), MeasureError<F::Error>> {
        let Some(backlog) = pending.coverage_fault() else {
            return Ok(());
        };
        let Some(l) = self.live.as_ref() else {
            return Ok(());
        };
        if !self.measuring()
            || l.device != pending.session.device
            || l.selection != pending.session.selection
            || pending.at_us < l.watermark
            || matches!(
                l.session.series().phase(),
                Phase::Paused | Phase::Absent(_) | Phase::Calendar
            )
        {
            return Ok(());
        }
        // The receiver counted callbacks, not independently verified positions.
        // Preserve the count in ingress diagnostics only.
        match self.feed(pending.at_us, Event::Uncertain { backlog }, d, m, p) {
            Ok(()) => Ok(()),
            Err(e) => self.interrupt_local(e, d, m, p),
        }
    }
    pub(super) fn measure_idle(
        &mut self,
        now: u64,
        release: bool,
        d: &mut Descriptor,
        m: &mut Page,
        p: &mut Page,
    ) -> Result<(), MeasureError<F::Error>> {
        match self.advance_idle(now, release, d, m, p) {
            Ok(()) => Ok(()),
            Err(e) => self.interrupt_local(e, d, m, p),
        }
    }
    // Activate once, before the packet at the crossing. A pending packet
    // from before the clock was set has no usable UTC and remains raw only.
    fn calendar(
        &mut self,
        t: u64,
        d: &mut Descriptor,
        m: &mut Page,
        p: &mut Page,
    ) -> Result<(), MeasureError<F::Error>> {
        let Some(l) = self.live.as_ref() else {
            return Ok(());
        };
        if l.session.series().phase() != Phase::Calendar || t < l.watermark {
            return Ok(());
        }
        let Start::Calendar(due) = l.plan.plan.start else {
            return Err(MeasureError::State);
        };
        if let Some(utc) = self.wall().at(t).filter(|u| *u >= due) {
            self.feed(t, Event::Clock(utc), d, m, p)?;
        }
        Ok(())
    }
    fn advance_idle(
        &mut self,
        now: u64,
        release: bool,
        d: &mut Descriptor,
        m: &mut Page,
        p: &mut Page,
    ) -> Result<(), MeasureError<F::Error>> {
        if !self.measuring() {
            return Ok(());
        }
        self.calendar(now, d, m, p)?;
        let l = self.live.as_ref().ok_or(MeasureError::State)?;
        if release {
            return self.feed(now, Event::Disconnect, d, m, p);
        }
        if let Some(due) = l
            .session
            .series()
            .next_timer()
            .map_err(|_| MeasureError::Clock)?
        {
            if due <= now {
                return self.feed(due, Event::Timer, d, m, p);
            }
        }
        Ok(())
    }
    pub(super) fn measure_packet(
        &mut self,
        r: atomfast_core::ledger::Reading,
        seq: u64,
        targets: [u32; 3],
        raw: crate::registration::Raw,
        d: &mut Descriptor,
        m: &mut Page,
        p: &mut Page,
        gate: &crate::cold::RingGate,
    ) -> Result<crate::raw_writer::Receipt, super::CycleError<D::Error, F::Error>> {
        use super::CycleError;
        let mut raw = Some(raw);
        let mut include = false;
        if self.measuring() {
            let l = self.live.as_ref().ok_or(CycleError::Route)?;
            if r.session.device != l.device
                || r.session.selection != l.selection
                || self.active().is_none_or(|a| a.generation != l.config)
            {
                self.interrupt_local(MeasureError::Source, d, m, p)
                    .map_err(CycleError::Measure)?;
            } else {
                // Samples captured before the last command belong only to raw.
                if let Err(e) = self.calendar(r.at_us, d, m, p) {
                    self.interrupt_local(e, d, m, p)
                        .map_err(CycleError::Measure)?;
                }
                include = self.measuring()
                    && self.live.as_ref().is_some_and(|l| {
                        r.at_us >= l.watermark
                            && !matches!(
                                l.session.series().phase(),
                                Phase::Paused | Phase::Calendar
                            )
                    });
            }
        }
        let task = self.gateway.radio().ok_or(CycleError::Route)?;
        let journal = &mut self.journal;
        if include {
            let mut input = Input::At(
                r.at_us,
                Event::Packet {
                    seq,
                    sample: r.value,
                },
            );
            loop {
                let mut written = None;
                let result =
                    Self::apply_live(&mut self.live, &mut self.trail, input, |c, a, consumed| {
                        // A deadline before the packet may close a previous attempt.
                        // Only the transition consuming this sample owns its raw slot.
                        if !consumed {
                            return journal.save_measure_step(c, a, d, m, p);
                        }
                        let out = super::write_packet(
                            task,
                            journal,
                            targets,
                            raw.take().ok_or(afm_store::Error::Conflict)?,
                            d,
                            p,
                            m,
                            gate,
                            Some((c, a)),
                        );
                        let success = out.is_ok();
                        written = Some(out);
                        if success {
                            Ok(())
                        } else {
                            Err(afm_store::Error::Conflict)
                        }
                    });
                if let Some(out) = written {
                    let receipt = out?;
                    result.map_err(CycleError::Measure)?;
                    return Ok(receipt);
                }
                match result {
                    Ok(()) => break,
                    Err(e) if matches!(input, Input::At(..)) => {
                        // No raw write has been attempted. Publish the interruption
                        // and raw slot together, excluding this sample from counts.
                        Self::local_fault(e).map_err(CycleError::Measure)?;
                        input = Input::Interrupt;
                    }
                    Err(e) => return Err(CycleError::Measure(e)),
                }
            }
        }
        let (task, journal) = self.handoff(seq).ok_or(CycleError::Route)?;
        super::write_packet(
            task,
            journal,
            targets,
            raw.ok_or(CycleError::Route)?,
            d,
            p,
            m,
            gate,
            None,
        )
    }
}
