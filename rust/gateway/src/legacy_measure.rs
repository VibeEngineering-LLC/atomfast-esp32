//! Projection of a verified M1 attempt onto the C1/C2 CSV (08 §§28, 30–32).
use super::{iso, wide, word};
use crate::measure_numbers::{general, rate};
use atomfast_core::measure_record::Record;
use core::fmt::{self, Write};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Failure {
    Unrepresentable,
    Output,
}

impl From<fmt::Error> for Failure {
    fn from(_: fmt::Error) -> Self {
        Self::Output
    }
}

/// The caller proves packet membership and clock provenance for the snapshot
/// and checks the full selection before publishing the CSV header.
pub(crate) fn csv_row(
    w: &mut impl Write,
    r: &Record,
    unknown: bool,
    utc: Option<i64>,
    bounds: Option<(u64, u64)>,
) -> Result<(), Failure> {
    use Failure::Unrepresentable;
    let utc = utc.ok_or(Unrepresentable)?;
    let (first, last) = bounds.ok_or(Unrepresentable)?;
    let (start, end) = (wide(r, 88), wide(r, 96));
    let (counts, packets, lost) = (wide(r, 112), wide(r, 120), wide(r, 128));
    let (i, attempt, reason) = (word(r, 72), word(r, 76), word(r, 80));
    let valid = r[61];
    // af_meas_res_t uses zero for unknown UTC and 16-bit packet totals.
    if unknown
        || !(1..=i64::from(u32::MAX)).contains(&(utc / 1_000_000))
        || end < start
        || i == 0
        || !(1..=u32::from(u8::MAX)).contains(&attempt)
        || valid > 1
        || counts > u64::from(u32::MAX)
        || !(1..=u64::from(u16::MAX)).contains(&packets)
        || lost > u64::from(u16::MAX)
        || first == 0
        || last > u64::from(u32::MAX)
        || last < first
        || last - first < packets - 1
        || (packets == 1 && first != last)
    {
        return Err(Unrepresentable);
    }
    let ms = u32::try_from(end / 1000 - start / 1000).map_err(|_| Unrepresentable)?;
    let code = match reason {
        1 | 2 => "sigma",
        3 => "limit",
        4 => "time",
        5 => "manual",
        6..=9 => "error",
        10 if valid == 1 => "time",
        10 => "error",
        _ => return Err(Unrepresentable),
    };
    let partial = u8::from(reason == 5 || r[84] & 4 != 0);
    let field = |k: usize| (r[56] & (2 << k) != 0).then(|| f64::from_bits(wide(r, 136 + 8 * k)));
    let stats = [field(0), field(1), field(2), field(4)];
    if stats.iter().flatten().any(|x| !x.is_finite() || *x < 0.0) {
        return Err(Unrepresentable);
    }
    let [cps, sigma, power, eps] = stats;
    write!(w, "{i},")?;
    iso(w, utc)?;
    write!(w, ",{}.{:03},{counts},", ms / 1000, ms % 1000)?;
    for v in [cps, sigma] {
        if let Some(x) = v {
            general(w, x, 6)?;
        }
        w.write_char(',')?;
    }
    rate(w, power, eps)?;
    write!(w, ",{valid},{code},")?;
    if let (Some(_), Some(e)) = (power, eps) {
        write!(w, "{e:.1}")?;
    }
    writeln!(w, ",{attempt},{packets},{lost},{partial},{first},{last}")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::string::String;

    const UTC: Option<i64> = Some(1_700_000_000_999_999);
    const BOUNDS: Option<(u64, u64)> = Some((41, 43));

    fn put(r: &mut Record, offset: usize, v: u64) {
        r[offset..offset + 8].copy_from_slice(&v.to_le_bytes());
    }

    fn sample() -> Record {
        let mut r = [0; 256];
        r[56] = 62;
        r[61] = 1;
        r[72] = 1;
        r[76] = 1;
        r[80] = 1;
        r[84] = 1;
        put(&mut r, 96, 8_000_000);
        put(&mut r, 104, 6_000_000);
        put(&mut r, 112, 12);
        put(&mut r, 120, 3);
        for (k, v) in [2.0_f64, 0.577350269, 0.5, 0.144337567, 28.86751346]
            .into_iter()
            .enumerate()
        {
            put(&mut r, 136 + k * 8, v.to_bits());
        }
        r
    }

    fn rendered(r: &Record) -> String {
        let mut text = String::new();
        csv_row(&mut text, r, false, UTC, BOUNDS).unwrap();
        text
    }

    #[test]
    fn exact_rows_follow_evidence_not_statistics() {
        let mut r = sample();
        assert_eq!(
            rendered(&r),
            "1,2023-11-14T22:13:20Z,8.000,12,2,0.57735,0.50,0.14,1,sigma,28.9,1,3,0,0,41,43\n"
        );
        let mut text = String::new();
        csv_row(&mut text, &r, false, UTC, Some((141, 143))).unwrap();
        assert_eq!(
            text,
            "1,2023-11-14T22:13:20Z,8.000,12,2,0.57735,0.50,0.14,1,sigma,28.9,1,3,0,0,141,143\n"
        );
        r[80] = 3;
        assert!(rendered(&r).contains(",1,limit,"));
        r[80] = 5;
        assert!(rendered(&r).ends_with(",manual,28.9,1,3,0,1,41,43\n"));
    }

    #[test]
    fn floor_each_boundary_before_subtraction() {
        let mut r = sample();
        put(&mut r, 88, 999);
        for end in [2_500_999, 2_500_000] {
            put(&mut r, 96, end);
            assert!(rendered(&r).contains(",2.500,"));
        }
    }

    #[test]
    fn history_uses_saved_validity() {
        let mut r = sample();
        r[80] = 10;
        r[84] = 0;
        put(&mut r, 96, 4_000_000);
        put(&mut r, 104, 4_000_000);
        put(&mut r, 112, 5);
        put(&mut r, 120, 2);
        for (k, v) in [1.25_f64, 0.559016994, 0.0, 0.0, 44.72135955]
            .into_iter()
            .enumerate()
        {
            put(&mut r, 136 + k * 8, v.to_bits());
        }
        let mut text = String::new();
        csv_row(&mut text, &r, false, Some(100_000_000), Some((1, 2))).unwrap();
        assert_eq!(
            text,
            "1,1970-01-01T00:01:40Z,4.000,5,1.25,0.559017,0,0,1,time,44.7,1,2,0,0,1,2\n"
        );
        r[61] = 0;
        assert!(rendered(&r).contains(",0,error,"));
    }

    #[test]
    fn unrepresentable_rows_emit_nothing() {
        let mut text = String::new();
        let mut reject = |r: &Record, unknown, utc, bounds| {
            assert_eq!(
                csv_row(&mut text, r, unknown, utc, bounds),
                Err(Failure::Unrepresentable)
            );
            assert!(text.is_empty());
        };
        let r = sample();
        reject(&r, true, UTC, BOUNDS);
        reject(&r, false, None, BOUNDS);
        reject(&r, false, Some(999_999), BOUNDS);
        reject(&r, false, UTC, None);
        reject(&r, false, UTC, Some((41, 42)));
        reject(&r, false, UTC, Some((41, 1 << 32)));
        for (offset, value) in [
            (88, 8_000_001),
            (96, 1000 << 32),
            (112, 1 << 32),
            (120, 0),
            (120, 65536),
            (128, 65536),
            (80, 11),
        ] {
            let mut bad = r;
            put(&mut bad, offset, value);
            reject(&bad, false, UTC, BOUNDS);
        }
    }

    #[test]
    fn output_failure_is_distinct() {
        struct Closed;
        impl Write for Closed {
            fn write_str(&mut self, _: &str) -> fmt::Result {
                Err(fmt::Error)
            }
        }
        assert_eq!(
            csv_row(&mut Closed, &sample(), false, UTC, BOUNDS),
            Err(Failure::Output)
        );
    }
}
