//! Value of ble_last_rec, without the enclosing key or freshness policy.
use atomfast_core::ledger::Reading;
use core::fmt::{self, Write};

/// Reject invalid readings before writing. The caller discards the enclosing
/// response on any sink error.
pub fn last(out: &mut impl Write, now_us: u64, reading: Option<Reading>) -> fmt::Result {
    let Some(r) = reading else {
        return out.write_str("null");
    };
    let age_ms = now_us.checked_sub(r.at_us).ok_or(fmt::Error)? / 1000;
    let v = r.value;
    if [v.dose_msv, v.rate_usvh, v.cps]
        .iter()
        .any(|n| !n.is_finite() || *n < 0.0)
    {
        return Err(fmt::Error);
    }
    // C2 promotes each decoded binary32 value to double for JSON numbers.
    write!(
        out,
        concat!(
            r#"{{"age_ms":{},"flags":{},"dose_msv":{},"doserate_usvh":{},"#,
            r#""pulses_2s":{},"cps":{},"battery":"#
        ),
        age_ms,
        v.flags,
        f64::from(v.dose_msv),
        f64::from(v.rate_usvh),
        v.pulses_2s,
        f64::from(v.cps)
    )?;
    match v.battery_pct {
        Some(percent) => write!(out, "{percent}")?,
        None => out.write_str("null")?,
    }
    write!(out, ",\"temp_c\":{}}}", v.temp_c)
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use atomfast_core::decoder::{Sample, Session};
    use std::string::String;

    const SAMPLE: Reading = Reading {
        session: Session {
            device: 1,
            selection: 2,
            connection: 3,
        },
        at_us: 1999,
        value: Sample {
            raw: [0; 13],
            flags: 129,
            dose_msv: 0.125,
            rate_usvh: 0.25,
            pulses_2s: 7,
            cps: 3.5,
            battery_pct: None,
            temp_c: -12,
        },
    };

    #[test]
    fn missing_reading_and_missing_charge_are_distinct() {
        let mut text = String::new();
        last(&mut text, 0, None).unwrap();
        assert_eq!(text, "null");
        text.clear();
        last(&mut text, 4998, Some(SAMPLE)).unwrap();
        assert_eq!(
            text,
            r#"{"age_ms":2,"flags":129,"dose_msv":0.125,"doserate_usvh":0.25,"pulses_2s":7,"cps":3.5,"battery":null,"temp_c":-12}"#
        );
        text.clear();
        let mut r = SAMPLE;
        r.value.battery_pct = Some(0);
        last(&mut text, r.at_us, Some(r)).unwrap();
        assert!(text.starts_with(r#"{"age_ms":0,"#));
        assert!(text.ends_with(r#""battery":0,"temp_c":-12}"#));
    }

    #[test]
    fn future_and_invalid_numbers_do_not_start_an_object() {
        let mut text = String::new();
        assert!(last(&mut text, SAMPLE.at_us - 1, Some(SAMPLE)).is_err());
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -1.0] {
            for field in 0..3 {
                let mut r = SAMPLE;
                match field {
                    0 => r.value.dose_msv = bad,
                    1 => r.value.rate_usvh = bad,
                    _ => r.value.cps = bad,
                }
                assert!(last(&mut text, r.at_us, Some(r)).is_err());
            }
        }
        assert!(text.is_empty());
    }

    #[test]
    fn propagate_sink_failure() {
        struct Full;
        impl Write for Full {
            fn write_str(&mut self, _: &str) -> fmt::Result {
                Err(fmt::Error)
            }
        }
        assert!(last(&mut Full, SAMPLE.at_us, Some(SAMPLE)).is_err());
        assert!(last(&mut Full, 0, None).is_err());
    }
}
