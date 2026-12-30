//! M1 offset_us_v1 (docs/08.md §§17, 19). G/clock verifies the source and
//! segment history. The caller resolves the explicit, immutable clocks revision.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mark {
    pub instance: [u8; 24],
    pub boot: u64,
    pub jump_epoch: u32,
    pub mono_us: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment {
    pub start_us: u64,
    pub end_us: u64,
    pub jump_epoch: u32,
}

/// Arithmetic inputs from one clocks revision. Missing bounds are unknown,
/// whereas a measured bound of zero is an explicit value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Anchor {
    pub id: u64,
    pub revision: u64,
    pub at: Mark,
    pub utc_us: i64,
    pub valid_from_us: u64,
    pub valid_to_us: u64,
    pub segment: Option<Segment>,
    pub anchor_error_us: Option<u64>,
    pub drift_ppm: Option<u32>,
}

/// Always time_quality = derived. Preserve the original registration separately.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Derived<'a> {
    pub mark: Mark,
    pub basis: &'a Anchor,
    pub utc_us: i64,
    pub lower_us: i64,
    pub upper_us: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimeError {
    MissingEvidence,
    Incompatible,
    OutOfRange,
}

/// Any error leaves UTC unknown. Never fall back to a neighbouring anchor.
pub fn offset_us_v1(mark: Mark, anchor: Option<&Anchor>) -> Result<Derived<'_>, TimeError> {
    use TimeError::*;

    let basis = anchor.ok_or(MissingEvidence)?;
    let at = basis.at;
    if mark.instance != at.instance || mark.boot != at.boot || mark.jump_epoch != at.jump_epoch {
        return Err(Incompatible);
    }
    let segment = basis.segment.ok_or(MissingEvidence)?;
    let valid = basis.valid_from_us..basis.valid_to_us;
    let continuous = segment.start_us..segment.end_us;
    if segment.jump_epoch != at.jump_epoch
        || !valid.contains(&mark.mono_us)
        || !valid.contains(&at.mono_us)
        || !continuous.contains(&mark.mono_us)
        || !continuous.contains(&at.mono_us)
    {
        return Err(Incompatible);
    }

    let error = i128::from(basis.anchor_error_us.ok_or(MissingEvidence)?);
    let ppm = i128::from(basis.drift_ppm.ok_or(MissingEvidence)?);
    // Two u64 coordinates differ by at most u64::MAX. Even before division
    // their absolute difference times a u32 is strictly below 2^96.
    let delta = i128::from(mark.mono_us) - i128::from(at.mono_us);
    let product = delta.abs() * ppm;
    let radius = error + product / 1_000_000 + i128::from(product % 1_000_000 != 0);
    let center = i128::from(basis.utc_us) + delta;
    Ok(Derived {
        mark,
        basis,
        utc_us: i64::try_from(center).map_err(|_| OutOfRange)?,
        lower_us: i64::try_from(center - radius).map_err(|_| OutOfRange)?,
        upper_us: i64::try_from(center + radius).map_err(|_| OutOfRange)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use TimeError::*;

    const START: i64 = 1_700_000_000_000_000;
    const SEGMENT: Segment = Segment {
        start_us: 0,
        end_us: 4_000_000,
        jump_epoch: 0,
    };
    const CLOCK: Anchor = Anchor {
        id: 9,
        revision: 1,
        at: Mark {
            instance: [1; 24],
            boot: 7,
            jump_epoch: 0,
            mono_us: 2_000_000,
        },
        utc_us: START + 2_000_000,
        valid_from_us: 0,
        valid_to_us: 4_000_000,
        segment: Some(SEGMENT),
        anchor_error_us: Some(100),
        drift_ppm: Some(20),
    };

    fn apply(anchor: &Anchor, mono_us: u64) -> Result<Derived<'_>, TimeError> {
        let mark = Mark {
            mono_us,
            ..anchor.at
        };
        offset_us_v1(mark, Some(anchor))
    }

    #[test]
    fn clock_nine_rounds_only_uncertainty_outwards() {
        for (m, radius) in [
            (0, 140),
            (1_000_000, 120),
            (1_999_999, 101),
            (2_000_000, 100),
            (3_000_001, 121),
            (3_999_999, 140),
        ] {
            let result = apply(&CLOCK, m).unwrap();
            let center = START + m as i64;
            assert_eq!(result.utc_us, center);
            assert_eq!(result.lower_us, center - radius);
            assert_eq!(result.upper_us, center + radius);
            assert_eq!(result.mark.mono_us, m);
            assert_eq!(result.basis, &CLOCK);
        }
        assert_eq!(apply(&CLOCK, 4_000_000), Err(Incompatible));
    }

    #[test]
    fn calendar_step_preserves_the_previous_revision() {
        let boundary = 3_000_000;
        let old = Anchor {
            segment: Some(Segment {
                end_us: boundary,
                ..SEGMENT
            }),
            ..CLOCK
        };
        let new = Anchor {
            id: 11,
            at: Mark {
                mono_us: boundary,
                jump_epoch: 1,
                ..CLOCK.at
            },
            utc_us: START + 1_000_000,
            valid_from_us: boundary,
            segment: Some(Segment {
                start_us: boundary,
                jump_epoch: 1,
                ..SEGMENT
            }),
            ..CLOCK
        };
        let after = apply(&new, boundary).unwrap();
        assert_eq!(after.utc_us, START + 1_000_000);
        assert_eq!(after.upper_us - after.utc_us, 100);
        assert_eq!(apply(&old, boundary), Err(Incompatible));
        assert_eq!(apply(&new, boundary - 1), Err(Incompatible));
        let before = apply(&old, boundary - 1).unwrap();
        assert_eq!(before.utc_us, START + 2_999_999);
        assert_eq!(before.utc_us - before.lower_us, 120);
        assert_eq!(apply(&new, boundary), Ok(after));
    }

    #[test]
    fn reject_crossing_instance_boot_or_epoch_at_equal_ticks() {
        for mark in [
            Mark {
                instance: [2; 24],
                ..CLOCK.at
            },
            Mark {
                boot: 8,
                ..CLOCK.at
            },
            Mark {
                jump_epoch: 1,
                ..CLOCK.at
            },
        ] {
            assert_eq!(offset_us_v1(mark, Some(&CLOCK)), Err(Incompatible));
        }
    }

    #[test]
    fn both_coordinates_must_pass_both_ranges() {
        let mut clock = CLOCK;
        clock.valid_from_us = 1;
        assert_eq!(apply(&clock, 0), Err(Incompatible));
        clock.valid_to_us = CLOCK.at.mono_us;
        assert_eq!(apply(&clock, 1), Err(Incompatible));
        clock = CLOCK;
        clock.segment = Some(Segment {
            end_us: CLOCK.at.mono_us,
            ..SEGMENT
        });
        assert_eq!(apply(&clock, 1), Err(Incompatible));
        clock.segment = Some(Segment {
            jump_epoch: 1,
            ..SEGMENT
        });
        assert_eq!(apply(&clock, 1), Err(Incompatible));
    }

    #[test]
    fn missing_evidence_never_means_zero() {
        assert_eq!(offset_us_v1(CLOCK.at, None), Err(MissingEvidence));
        for clock in [
            Anchor {
                segment: None,
                ..CLOCK
            },
            Anchor {
                drift_ppm: None,
                ..CLOCK
            },
            Anchor {
                anchor_error_us: None,
                ..CLOCK
            },
        ] {
            assert_eq!(apply(&clock, 0), Err(MissingEvidence));
        }
        let clock = Anchor { utc_us: 0, ..CLOCK };
        assert_eq!(apply(&clock, clock.at.mono_us).unwrap().utc_us, 0);
    }

    #[test]
    fn never_truncate_center_or_bounds() {
        for utc_us in [i64::MIN, i64::MAX] {
            let mut clock = Anchor { utc_us, ..CLOCK };
            assert_eq!(apply(&clock, clock.at.mono_us), Err(OutOfRange));
            clock.anchor_error_us = Some(0);
            assert_eq!(apply(&clock, clock.at.mono_us).unwrap().utc_us, utc_us);
            let m = if utc_us < 0 { 1_999_999 } else { 2_000_001 };
            assert_eq!(apply(&clock, m), Err(OutOfRange));
        }
        let wide = Anchor {
            utc_us: i64::MIN,
            at: Mark {
                mono_us: 0,
                ..CLOCK.at
            },
            segment: Some(Segment {
                end_us: u64::MAX,
                ..SEGMENT
            }),
            valid_to_us: u64::MAX,
            anchor_error_us: Some(0),
            drift_ppm: Some(0),
            ..CLOCK
        };
        let last = u64::MAX - 1;
        assert_eq!(apply(&wide, last).unwrap().utc_us, i64::MAX - 1);
        let extreme = Anchor {
            anchor_error_us: Some(u64::MAX),
            drift_ppm: Some(u32::MAX),
            ..wide
        };
        assert_eq!(apply(&extreme, last), Err(OutOfRange));
    }
}
