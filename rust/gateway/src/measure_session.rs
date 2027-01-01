//! One measurement series. Commit its segment, attempt, cursor and reservation
//! as a single publication. On ambiguous I/O stop and recover the root first.
use crate::measure_space::{Counts, Error as Capacity, Group, Key, Space};
use atomfast_core::measurement::{Error as Fault, Event, Phase, Plan, Series, Step};
#[derive(Debug, PartialEq)]
pub enum Error {
    Capacity(Capacity),
    Series(Fault),
    State,
    Publish,
}
impl From<Capacity> for Error {
    fn from(e: Capacity) -> Self {
        Self::Capacity(e)
    }
}
impl From<Fault> for Error {
    fn from(e: Fault) -> Self {
        Self::Series(e)
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Session {
    key: Key,
    plan: Plan,
    state: Series,
    held: Counts,
    closed: u64,
}
#[derive(Clone, Copy)]
pub enum Input {
    At(u64, Event),
    /// Use only the last durable watermark, including after a local fault.
    Interrupt,
}
impl Session {
    pub fn reservation(&self) -> (Key, Plan, Counts, u64) {
        (self.key, self.plan, self.held, self.closed)
    }
    pub fn series(&self) -> &Series {
        &self.state
    }
    pub fn start(
        space: &mut Space<'_>,
        plan: Plan,
        at: u64,
        utc: Option<i64>,
        publish: impl FnOnce(&Self, Group) -> bool,
    ) -> Result<Self, Error> {
        space.candidate(|space| {
            let primary = space.reserve_plan(&plan)?;
            let state = Series::new(plan, at, utc, primary)?;
            let next = Self {
                key: space.group().key,
                plan,
                state,
                held: Counts {
                    primary,
                    continuation: 0,
                },
                closed: 0,
            };
            if !publish(&next, space.group()) {
                return Err(Error::Publish);
            }
            Ok(next)
        })
    }
    /// Resume slot hints from outside the ledger are ignored. The caller
    /// re-presents the same input on a committed timer cut with consumed=false.
    pub fn apply(
        &mut self,
        space: &mut Space<'_>,
        input: Input,
        publish: impl FnOnce(&Self, Group, &Step) -> bool,
    ) -> Result<Step, Error> {
        let (next, out) = space.candidate(|space| {
            let promises = space.promised();
            if self.key != space.group().key
                || self.held.primary == 0
                || self.held.primary > promises.primary
                || self.held.continuation > promises.continuation
            {
                return Err(Error::State);
            }
            let mut next = *self;
            let out = match input {
                Input::Interrupt => next.state.interrupt()?,
                Input::At(t, mut e) => {
                    if matches!(e, Event::Resume { .. }) {
                        if next.state.phase() != Phase::Paused {
                            return Err(Error::State);
                        }
                        let slots = space.reserve_resume(next.closed)?;
                        next.held.continuation += slots;
                        e = Event::Resume { slots };
                    }
                    let step = next.state.step(t, e)?;
                    // Only reserve when the last slot would actually be consumed. A
                    // tentative replay has no external effects and sees the identical input.
                    if next.plan.results == 0 && next.state.phase() == Phase::JournalFull {
                        match space.reserve_plan(&next.plan) {
                            Ok(n) => {
                                next.held.primary += n;
                                next.state = self.state;
                                next.state.reserve_next()?;
                                next.state.step(t, e)?
                            }
                            Err(Capacity::Full) => step,
                            Err(e) => return Err(e.into()),
                        }
                    } else {
                        step
                    }
                }
            };
            if let Some(seg) = out.segment {
                if next.closed.checked_add(1) != Some(seg.index) {
                    return Err(Error::State);
                }
                next.closed = seg.index;
            }
            let mut used = Counts::default();
            let mut released = Counts::default();
            if let Some(a) = out.attempt {
                if a.segments != next.closed
                    || a.segments == 0
                    || (a.segments - 1).div_ceil(3) != u64::from(next.held.continuation)
                {
                    return Err(Error::State);
                }
                used.primary = 1;
                used.continuation = next.held.continuation;
                next.held.primary -= 1;
                next.held.continuation = 0;
                next.closed = 0;
                // Early success frees unused retries, even during a long series.
                if next.plan.results != 0 && next.plan.retry_invalid && a.valid {
                    released.primary = 3 - a.attempt;
                    next.held.primary = next
                        .held
                        .primary
                        .checked_sub(released.primary)
                        .ok_or(Error::State)?;
                }
            }
            if matches!(
                next.state.phase(),
                Phase::Stopped | Phase::Complete | Phase::JournalFull | Phase::Interrupted
            ) {
                released.primary += next.held.primary;
                released.continuation = next.held.continuation;
                next.held = Counts::default()
            }
            space.settle(used, released)?;
            if !publish(&next, space.group(), &out) {
                return Err(Error::Publish);
            }
            Ok((next, out))
        })?;
        *self = next;
        Ok(out)
    }
}
