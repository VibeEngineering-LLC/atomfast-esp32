//! G/clock, M1 (ВР-01/02, docs/08.md §§17, 19–20).
//! Drivers validate samples and journal corrections. No host or receipt clock.

use atomfast_core::time::{offset_us_v1, Anchor, Derived, Mark, Segment, TimeError};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Origin {
    Rtc = 1,
    Ntp = 2,
    Browser = 3,
    #[cfg(test)]
    Synthetic = 4,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Quality {
    Unknown = 0,
    Rtc = 1,
    Ntp = 2,
    Browser = 3,
    Derived = 4,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rtc {
    Missing,
    Invalid,
    Stopped,
    Valid(i64),
}

/// Inputs for one observation. Only validated NTP and explicit browser input
/// are supplied. A missing reading leaves the original mark in the ledger.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sources {
    pub rtc: Rtc,
    pub ntp_us: Option<i64>,
    pub browser_us: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reading {
    Unknown,
    Rtc(i64),
    Ntp(i64),
    Browser(i64),
}

impl Reading {
    pub fn quality(self) -> Quality {
        match self {
            Self::Unknown => Quality::Unknown,
            Self::Rtc(_) => Quality::Rtc,
            Self::Ntp(_) => Quality::Ntp,
            Self::Browser(_) => Quality::Browser,
        }
    }

    pub fn sample(self) -> Option<(Origin, i64)> {
        match self {
            Self::Unknown => None,
            Self::Rtc(t) => Some((Origin::Rtc, t)),
            Self::Ntp(t) => Some((Origin::Ntp, t)),
            Self::Browser(t) => Some((Origin::Browser, t)),
        }
    }
}

impl Sources {
    pub fn select(self) -> Reading {
        match self.rtc {
            Rtc::Valid(t) => Reading::Rtc(t),
            _ => self.setting(),
        }
    }

    /// Candidate for an explicit clock setting, even with a working RTC.
    /// The driver must confirm the write and recheck validity before use.
    pub fn setting(self) -> Reading {
        if let Some(t) = self.ntp_us {
            Reading::Ntp(t)
        } else if let Some(t) = self.browser_us {
            Reading::Browser(t)
        } else {
            Reading::Unknown
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Reason {
    Boot = 1,
    Step = 2,
    Discontinuity = 3,
}

/// Event at the first tick of the new epoch. Keep previous events immutable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Boundary {
    pub first: Mark,
    pub previous_epoch: Option<u32>,
    pub reason: Reason,
}

impl Boundary {
    pub fn boot(instance: [u8; 24], boot: u64) -> Self {
        Self {
            first: Mark {
                instance,
                boot,
                jump_epoch: 0,
                mono_us: 0,
            },
            previous_epoch: None,
            reason: Reason::Boot,
        }
    }

    fn valid(self) -> bool {
        match self.reason {
            Reason::Boot => {
                self.previous_epoch.is_none()
                    && self.first.jump_epoch == 0
                    && self.first.mono_us == 0
            }
            _ => {
                self.first.jump_epoch.checked_sub(1) == self.previous_epoch
                    && self.previous_epoch.is_some()
            }
        }
    }

    /// Return the closed interval and event to append together. When
    /// continuity is lost the last proven end can precede the next start.
    pub fn advance(
        self,
        end_us: u64,
        next_us: u64,
        reason: Reason,
    ) -> Result<(Segment, Self), TimeError> {
        if !self.valid()
            || end_us <= self.first.mono_us
            || next_us < end_us
            || reason == Reason::Boot
            || (reason == Reason::Step && end_us != next_us)
        {
            return Err(TimeError::Incompatible);
        }
        let previous = self.first.jump_epoch;
        let next = Self {
            first: Mark {
                mono_us: next_us,
                jump_epoch: previous.checked_add(1).ok_or(TimeError::OutOfRange)?,
                ..self.first
            },
            previous_epoch: Some(previous),
            reason,
        };
        Ok((
            Segment {
                start_us: self.first.mono_us,
                end_us,
                jump_epoch: previous,
            },
            next,
        ))
    }
}

/// One immutable clocks object and its dictionary association. Acknowledgement
/// covers both. Storage publishes them atomically and retains old revisions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Binding {
    pub dictionary_revision: u64,
    pub anchor: Anchor,
    pub origin: Origin,
    pub quality: Quality,
    pub boundary: Boundary,
    pub confirmed: bool,
}

impl Binding {
    fn snapshot(&self) -> Result<Segment, TimeError> {
        let segment = self.anchor.segment.ok_or(TimeError::MissingEvidence)?;
        let at = self.anchor.at;
        let valid_source = match self.origin {
            Origin::Rtc => self.quality == Quality::Rtc,
            Origin::Ntp => self.quality == Quality::Ntp,
            Origin::Browser => self.quality == Quality::Browser,
            #[cfg(test)]
            Origin::Synthetic => self.quality != Quality::Unknown,
        };
        if !valid_source
            || !self.boundary.valid()
            || self.boundary.first
                != (Mark {
                    mono_us: segment.start_us,
                    ..at
                })
            || segment.jump_epoch != at.jump_epoch
            || !(segment.start_us..segment.end_us).contains(&at.mono_us)
        {
            return Err(TimeError::Incompatible);
        }
        Ok(segment)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reference {
    pub dictionary_revision: u64,
    pub clock_id: u64,
    pub clock_revision: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Estimate<'a> {
    pub binding: &'a Binding,
    pub time: Derived<'a>,
}

impl Estimate<'_> {
    pub const QUALITY: Quality = Quality::Derived;
}

/// Resolve against the complete journal for this boot, including its
/// documented boundaries. Never select a neighbour or the newest revision.
/// MissingEvidence leaves a debt, Incompatible quarantines a conflict.
pub fn resolve(
    mark: Mark,
    reference: Reference,
    proven: Option<(Boundary, u64)>,
    journal: &[Binding],
) -> Result<Estimate<'_>, TimeError> {
    use TimeError::{Incompatible, MissingEvidence};
    let boot = journal
        .iter()
        .filter(|b| b.anchor.at.instance == mark.instance && b.anchor.at.boot == mark.boot);
    let mut selected = None;
    for b in boot
        .clone()
        .filter(|b| b.dictionary_revision == reference.dictionary_revision)
    {
        if (b.anchor.id, b.anchor.revision) != (reference.clock_id, reference.clock_revision) {
            return Err(Incompatible);
        }
        if b.confirmed {
            selected = Some(b);
        }
    }
    let binding = selected.ok_or(MissingEvidence)?;
    let segment = binding.snapshot()?;
    // Even before a replacement anchor arrives, the correction journal
    // limits new bindings. Replaying old versions uses their original evidence.
    let (event, proven_end_us) = proven.ok_or(MissingEvidence)?;
    if event != binding.boundary || segment.end_us > proven_end_us {
        return Err(Incompatible);
    }
    for other in boot {
        let a = &other.anchor;
        if (a.id, a.revision) == (reference.clock_id, reference.clock_revision)
            && (a != &binding.anchor
                || other.origin != binding.origin
                || other.quality != binding.quality
                || other.boundary != binding.boundary)
        {
            return Err(Incompatible);
        }
        if !other.confirmed {
            continue;
        }
        let s = other.snapshot()?;
        let conflict = match s.jump_epoch.cmp(&segment.jump_epoch) {
            core::cmp::Ordering::Less => s.end_us > segment.start_us,
            core::cmp::Ordering::Greater => segment.end_us > s.start_us,
            core::cmp::Ordering::Equal => other.boundary != binding.boundary,
        };
        if conflict {
            return Err(Incompatible);
        }
    }
    Ok(Estimate {
        binding,
        time: offset_us_v1(mark, Some(&binding.anchor))?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use TimeError::{Incompatible, MissingEvidence};

    const BASE: i64 = 1_700_000_000_000_000;
    const REF: Reference = Reference {
        dictionary_revision: 2,
        clock_id: 9,
        clock_revision: 1,
    };

    fn raw() -> Binding {
        let boundary = Boundary::boot([1; 24], 7);
        Binding {
            dictionary_revision: 2,
            origin: Origin::Synthetic,
            quality: Quality::Ntp,
            boundary,
            confirmed: true,
            anchor: Anchor {
                id: 9,
                revision: 1,
                at: Mark {
                    mono_us: 2_000_000,
                    ..boundary.first
                },
                utc_us: BASE + 2_000_000,
                valid_from_us: 0,
                valid_to_us: 4_000_000,
                segment: Some(Segment {
                    start_us: 0,
                    end_us: 4_000_000,
                    jump_epoch: 0,
                }),
                anchor_error_us: Some(100),
                drift_ppm: Some(20),
            },
        }
    }

    #[test]
    fn source_loss_and_return() {
        for rtc in [Rtc::Missing, Rtc::Invalid, Rtc::Stopped] {
            let mut s = Sources {
                rtc,
                ntp_us: None,
                browser_us: None,
            };
            assert_eq!(s.select().quality(), Quality::Unknown);
            assert_eq!(s.select().sample(), None);
            s.browser_us = Some(0);
            assert_eq!(s.select().sample(), Some((Origin::Browser, 0)));
            s.ntp_us = Some(1);
            assert_eq!(s.select().quality(), Quality::Ntp);
            s.rtc = Rtc::Valid(2);
            assert_eq!(s.select().sample(), Some((Origin::Rtc, 2)));
            assert_eq!(s.setting(), Reading::Ntp(1));
        }
    }

    #[test]
    fn explicit_binding_in_both_orders() {
        let a = raw();
        let mut b = a;
        b.dictionary_revision = 3;
        b.anchor.id = 10;
        b.anchor.utc_us += 1;
        let proof = Some((a.boundary, 4_000_000));
        let m = a.anchor.at;
        let second = Reference {
            dictionary_revision: 3,
            clock_id: 10,
            ..REF
        };
        for rows in [[a, b], [b, a]] {
            let first = resolve(m, REF, proof, &rows).unwrap();
            assert_eq!(first.time.utc_us, BASE + 2_000_000);
            assert_eq!(first.binding, &a);
            assert_eq!(Estimate::QUALITY, Quality::Derived);
            assert_eq!(
                resolve(m, second, proof, &rows).unwrap().time.utc_us,
                BASE + 2_000_001
            );
            assert_eq!(
                resolve(
                    m,
                    Reference {
                        clock_id: 10,
                        ..REF
                    },
                    proof,
                    &rows
                ),
                Err(Incompatible)
            );
        }
        assert_eq!(resolve(m, second, proof, &[a]), Err(MissingEvidence));
        b.dictionary_revision = 2;
        assert_eq!(resolve(m, REF, proof, &[a, b]), Err(Incompatible));
        b = a;
        b.anchor.utc_us += 1;
        b.dictionary_revision = 3;
        assert_eq!(resolve(m, REF, proof, &[a, b]), Err(Incompatible));
    }

    #[test]
    fn backward_step_and_late_anchor() {
        let mut a = raw();
        let (closed, step) = a
            .boundary
            .advance(3_000_000, 3_000_000, Reason::Step)
            .unwrap();
        let old = Some((a.boundary, closed.end_us));
        let new = Some((step, 4_000_000));
        let before = Mark {
            mono_us: 2_999_999,
            ..a.anchor.at
        };
        let after = step.first;
        let mut b = a;
        b.boundary = step;
        b.dictionary_revision = 3;
        b.anchor.id = 11;
        b.anchor.at = after;
        b.anchor.utc_us = BASE + 1_000_000;
        b.anchor.valid_from_us = after.mono_us;
        b.anchor.segment = Some(Segment {
            start_us: after.mono_us,
            end_us: 4_000_000,
            jump_epoch: 1,
        });
        let r = Reference {
            dictionary_revision: 3,
            clock_id: 11,
            ..REF
        };
        assert_eq!(resolve(before, REF, old, &[a]), Err(Incompatible));
        assert_eq!(resolve(after, r, new, &[a, b]), Err(Incompatible));
        a.anchor.segment = Some(closed);
        assert_eq!(resolve(after, r, new, &[a]), Err(MissingEvidence));
        for rows in [[a, b], [b, a]] {
            let t = resolve(before, REF, old, &rows).unwrap().time;
            assert_eq!((t.utc_us, t.upper_us - t.utc_us), (BASE + 2_999_999, 120));
            assert_eq!(resolve(after, REF, old, &rows), Err(Incompatible));
            let t = resolve(after, r, new, &rows).unwrap().time;
            assert_eq!((t.utc_us, t.utc_us - t.lower_us), (BASE + 1_000_000, 100));
        }
    }

    #[test]
    fn evidence_and_epoch_guards() {
        let a = raw();
        let m = a.anchor.at;
        let proof = Some((a.boundary, 4_000_000));
        let mut pending = a;
        pending.confirmed = false;
        assert_eq!(resolve(m, REF, proof, &[pending]), Err(MissingEvidence));
        assert_eq!(resolve(m, REF, None, &[a]), Err(MissingEvidence));
        assert_eq!(
            resolve(Mark { boot: 8, ..m }, REF, proof, &[a]),
            Err(MissingEvidence)
        );
        let mut bad = a;
        bad.origin = Origin::Rtc;
        assert_eq!(resolve(m, REF, proof, &[bad]), Err(Incompatible));
        bad = a;
        bad.anchor.drift_ppm = None;
        assert_eq!(resolve(m, REF, proof, &[bad]), Err(MissingEvidence));
        let boot = a.boundary;
        assert_eq!(boot.advance(3, 4, Reason::Step), Err(Incompatible));
        assert_eq!(boot.advance(4, 3, Reason::Discontinuity), Err(Incompatible));
        let (closed, mut next) = boot.advance(3, 4, Reason::Discontinuity).unwrap();
        assert_eq!(
            (closed.end_us, next.first.mono_us, next.previous_epoch),
            (3, 4, Some(0))
        );
        next.first.jump_epoch = u32::MAX;
        next.previous_epoch = Some(u32::MAX - 1);
        assert_eq!(next.advance(5, 5, Reason::Step), Err(TimeError::OutOfRange));
    }
}
