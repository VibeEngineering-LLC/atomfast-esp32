//! The res object of the history preview (operation 86). The owner resolves
//! the UTC interval and supplies the first and last included raw sequences.
use atomfast_core::measurement::Attempt;
use core::fmt::{self, Write};

pub(crate) fn result(
    w: &mut impl Write,
    a: &Attempt,
    from: i64,
    first: u64,
    last: u64,
) -> fmt::Result {
    let c = a.counts;
    if c.packets.checked_mul(2_000_000) != Some(c.live_us) {
        return Err(fmt::Error);
    }
    write!(
        w,
        concat!(
            r#"{{"i":{},"attempt":{},"valid":{},"t0_utc":{},"t0_mono_s":{},"#,
            r#""t_ms":{},"counts":{},"npk":{},"lost":"#
        ),
        a.result,
        a.attempt,
        a.valid,
        from,
        a.start_us / 1_000_000,
        c.live_us / 1000,
        c.pulses,
        c.packets
    )?;
    if a.unknown {
        w.write_str("null")?;
    } else {
        write!(w, "{}", a.missing)?;
    }
    write!(w, r#","known_missing":{}"#, a.missing)?;
    let stats = c.stats();
    for (key, number) in [
        ("cps", stats.map(|s| s.cps)),
        ("cps_sigma", stats.map(|s| s.sigma_cps)),
        ("usv_h", stats.map(|s| s.rate_usvh)),
        ("usv_h_sigma", stats.and_then(|s| s.sigma_usvh)),
        ("eps_pct", stats.and_then(|s| s.epsilon_pct)),
    ] {
        write!(w, r#","{key}":"#)?;
        match number.filter(|n| n.is_finite()) {
            Some(n) => write!(w, "{n:e}")?,
            None => w.write_str("null")?,
        }
    }
    write!(
        w,
        concat!(
            r#","stop_reason":"history_end","partial":{},"goal_missed":false,"#,
            r#""time_jump":false,"final":true,"raw_seq0":{},"raw_seq1":{}}}"#
        ),
        a.partial, first, last
    )
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use atomfast_core::measurement::{Counts, Reason};
    use std::string::String;

    fn attempt() -> Attempt {
        Attempt {
            result: 1,
            attempt: 1,
            start_us: 7_500_000,
            end_us: 19_500_000,
            active_us: 12_000_000,
            segments: 1,
            counts: Counts {
                packets: 2,
                live_us: 4_000_000,
                pulses: 0,
                rate_sum: 1.0,
            },
            missing: 1,
            unknown: true,
            valid: false,
            partial: true,
            paused: false,
            reason: Reason::HistoryEnd,
        }
    }

    #[test]
    fn unknown_loss_keeps_known_minimum_and_zero_pulses() {
        let mut text = String::new();
        result(&mut text, &attempt(), 100, 41, 43).unwrap();
        assert_eq!(
            text,
            concat!(
                r#"{"i":1,"attempt":1,"valid":false,"t0_utc":100,"t0_mono_s":7,"#,
                r#""t_ms":4000,"counts":0,"npk":2,"lost":null,"known_missing":1,"#,
                r#""cps":0e0,"cps_sigma":2.5e-1,"usv_h":5e-1,"usv_h_sigma":null,"eps_pct":null,"#,
                r#""stop_reason":"history_end","partial":true,"goal_missed":false,"#,
                r#""time_jump":false,"final":true,"raw_seq0":41,"raw_seq1":43}"#
            )
        );
    }

    #[test]
    fn absent_statistics_and_nonfinite_values_are_null() {
        let mut a = attempt();
        a.unknown = false;
        a.counts = Counts::default();
        let mut text = String::new();
        result(&mut text, &a, 100, 41, 43).unwrap();
        assert!(text.contains(r#""lost":1,"known_missing":1,"cps":null,"cps_sigma":null,"usv_h":null,"usv_h_sigma":null,"eps_pct":null"#));
        text.clear();
        a.counts = Counts {
            pulses: 4,
            rate_sum: f64::NAN,
            ..attempt().counts
        };
        result(&mut text, &a, 100, 41, 43).unwrap();
        assert!(text.contains(r#""usv_h":null,"usv_h_sigma":null,"eps_pct":5e1"#));
        assert!(!text.contains("NaN"));
    }
}
