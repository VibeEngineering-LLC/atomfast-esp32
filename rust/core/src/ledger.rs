//! Volatile ingress to the journal. A transition is not a durable commit.
//! The single writer publishes the next state only after accepting its events.
use crate::decoder::{DecodeError, Sample, Session};

pub const STALE_US: u64 = 6_000_000;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reading {
    pub session: Session,
    pub at_us: u64,
    pub value: Sample,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Interval {
    pub elapsed_us: u64,
    /// Legacy timing estimate only. Never a proven loss count.
    pub estimated_missing: u64,
    pub nominal: bool,
}

impl Interval {
    pub fn from_elapsed(elapsed_us: u64) -> Self {
        let ms = elapsed_us / 1_000;
        let estimated_missing = if ms > 6_000 {
            (ms + 1_000) / 2_000 - 1
        } else {
            0
        };
        Self {
            elapsed_us,
            estimated_missing,
            nominal: (1_000_000..3_000_000).contains(&elapsed_us),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Arrival {
    Reading(Reading, Option<Interval>),
    Rejected(DecodeError),
    Timer,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Update {
    /// Previous reading bounding a newly detected gap, emitted once.
    pub gap_after: Option<Reading>,
    pub arrival: Arrival,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimeReversed;

#[derive(Clone, Copy, Debug, Default)]
pub struct Ingress {
    last: Option<Reading>,
    watermark: Option<u64>,
    reported: bool,
}

impl Ingress {
    pub fn last(&self) -> Option<Reading> {
        self.last
    }

    pub fn stale(&self, now: u64) -> Result<Option<bool>, TimeReversed> {
        if self.watermark.is_some_and(|t| now < t) {
            return Err(TimeReversed);
        }
        Ok(self.last.map(|r| now - r.at_us >= STALE_US))
    }

    /// Use the timestamp captured on ingress. Process timers in the same
    /// ordered queue. A late callback must not advance the active watermark.
    pub fn accept(
        &mut self,
        session: Session,
        now: u64,
        decoded: Result<Sample, DecodeError>,
    ) -> Result<Update, TimeReversed> {
        use DecodeError::*;
        match decoded {
            Err(
                reason @ (NoSession | WrongDevice | StaleSelection | StaleConnection | WrongService
                | WrongCharacteristic),
            ) => Ok(Update {
                gap_after: None,
                arrival: Arrival::Rejected(reason),
            }),
            Err(reason) => {
                let mut update = self.tick(now)?;
                update.arrival = Arrival::Rejected(reason);
                Ok(update)
            }
            Ok(value) => {
                let mut update = self.tick(now)?;
                let interval = self
                    .last
                    .filter(|r| r.session == session)
                    .map(|r| Interval::from_elapsed(now - r.at_us));
                let reading = Reading {
                    session,
                    at_us: now,
                    value,
                };
                self.last = Some(reading);
                self.reported = false;
                update.arrival = Arrival::Reading(reading, interval);
                Ok(update)
            }
        }
    }

    pub fn tick(&mut self, now: u64) -> Result<Update, TimeReversed> {
        self.stale(now)?;
        self.watermark = Some(now);
        let gap_after = self
            .last
            .filter(|r| !self.reported && now - r.at_us > STALE_US);
        self.reported |= gap_after.is_some();
        Ok(Update {
            gap_after,
            arrival: Arrival::Timer,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timing_does_not_prove_loss() {
        for (us, nominal, estimate) in [
            (0, false, 0),
            (999_999, false, 0),
            (1_000_000, true, 0),
            (2_999_999, true, 0),
            (3_000_000, false, 0),
            (6_000_000, false, 0),
            (6_000_999, false, 0),
            (6_001_000, false, 2),
            (7_000_000, false, 3),
        ] {
            let interval = Interval::from_elapsed(us);
            assert_eq!(
                (interval.nominal, interval.estimated_missing),
                (nominal, estimate)
            );
        }
        assert!(Interval::from_elapsed(u64::MAX).estimated_missing > 0);
    }
}
