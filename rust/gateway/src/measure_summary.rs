//! C2 af_meas_fmt_sum_json fields after live_s. The owner supplies the
//! last valid completed attempt per result, in series order. No row storage.
use atomfast_core::measurement::Counts;
use core::fmt::{self, Write};

#[derive(Debug, Default, Clone, Copy)]
struct Moments {
    weight: f64,
    mean: f64,
    scatter: f64,
}

impl Moments {
    fn push(&mut self, x: f64, w: f64) {
        let total = self.weight + w;
        let delta = x - self.mean;
        // Joining a singleton adds (x - mean)^2 * old_weight * w / total
        // to the sum of weighted squared deviations from the new mean.
        self.scatter += delta * delta * (self.weight / total) * w;
        self.mean += delta * (w / total);
        self.weight = total;
    }
}

// Same integer rounding as core/window.rs count_root, with the binary64
// exponent split off first. Input is finite and nonnegative.
fn root(value: f64) -> f64 {
    if value == 0.0 {
        return 0.0;
    }
    let (normalized, adjustment) = if value < f64::MIN_POSITIVE {
        (value * (1u64 << 54) as f64, 54)
    } else {
        (value, 0)
    };
    let bits = normalized.to_bits();
    let exponent = (bits >> 52) as i32 - 1023 - adjustment;
    let mantissa = (bits & ((1u64 << 52) - 1)) | (1u64 << 52);
    let scaled = u128::from(mantissa) << (52 + (exponent & 1));
    let floor = scaled.isqrt();
    let rounded = floor + u128::from(scaled - floor * floor > floor);
    let scale = f64::from_bits(((1023 + (exponent >> 1) - 52) as u64) << 52);
    rounded as f64 * scale
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Statistics {
    n: u64,
    total: Counts,
    plain: Moments,
    weighted: Moments,
    min: f64,
    max: f64,
    sum_rates: f64,
    dose: f64,
}

impl Statistics {
    pub(crate) fn total(&self) -> Counts {
        self.total
    }
    pub(crate) fn pooled_rate(&self) -> Option<f64> {
        self.total.stats().map(|s| s.rate_usvh)
    }
    /// Reject invalid counts or overflow without changing the previous summary.
    pub fn push(&mut self, counts: Counts) -> bool {
        if counts.packets.checked_mul(2_000_000) != Some(counts.live_us)
            || !counts.rate_sum.is_finite()
            || counts.rate_sum < 0.0
        {
            return false;
        }
        let Some(row) = counts.stats() else {
            return false;
        };
        let (Some(packets), Some(pulses), Some(live_us)) = (
            self.total.packets.checked_add(counts.packets),
            self.total.pulses.checked_add(counts.pulses),
            self.total.live_us.checked_add(counts.live_us),
        ) else {
            return false;
        };
        let rate_sum = self.total.rate_sum + counts.rate_sum;
        let sum_rates = self.sum_rates + row.rate_usvh;
        let dose = self.dose + row.rate_usvh * (counts.live_us as f64 / 1_000_000.0 / 3600.0);
        if !rate_sum.is_finite() || !sum_rates.is_finite() || !dose.is_finite() {
            return false;
        }
        // Positive two-second live intervals and checked u64 totals bound
        // the number of rows and keep both scattering sums finite.
        self.total = Counts {
            packets,
            pulses,
            live_us,
            rate_sum,
        };
        self.sum_rates = sum_rates;
        self.dose = dose;
        self.min = if self.n == 0 {
            row.cps
        } else {
            self.min.min(row.cps)
        };
        self.max = self.max.max(row.cps);
        self.n += 1;
        self.plain.push(row.cps, 1.0);
        self.weighted
            .push(row.cps, 1.0 / (row.sigma_cps * row.sigma_cps));
        true
    }

    /// A sink error invalidates the enclosing response.
    pub fn fields(&self, out: &mut impl Write) -> fmt::Result {
        let any = self.n != 0;
        let pooled = self.total.stats();
        let df = (self.n >= 2).then(|| (self.n - 1) as f64);
        let sd = df.map(|d| root(self.plain.scatter / d));
        for (name, value) in [
            ("mean_cps", any.then_some(self.plain.mean)),
            ("sd_cps", sd),
            ("sem_cps", sd.map(|s| s / root(self.n as f64))),
            ("min_cps", any.then_some(self.min)),
            ("max_cps", any.then_some(self.max)),
            ("pooled_cps", pooled.map(|s| s.cps)),
            ("pooled_sigma", pooled.map(|s| s.sigma_cps)),
            ("chi2_ndf", df.map(|d| self.weighted.scatter / d)),
            // C2 mean_usvh is an arithmetic mean of row rates, not S/K.
            ("mean_usvh", any.then(|| self.sum_rates / self.n as f64)),
            ("dose_usv", any.then_some(self.dose)),
        ] {
            write!(out, ",\"{name}\":")?;
            match value {
                Some(n) => write!(out, "{n}")?,
                None => out.write_str("null")?,
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::string::String;

    fn row(packets: u64, pulses: u64, rate_sum: f64) -> Counts {
        Counts {
            packets,
            pulses,
            rate_sum,
            live_us: packets * 2_000_000,
        }
    }

    fn fields(s: &Statistics) -> String {
        let mut out = String::new();
        s.fields(&mut out).unwrap();
        out
    }

    #[test]
    fn empty_and_zero_count_are_distinct() {
        let mut s = Statistics::default();
        assert_eq!(
            fields(&s),
            r#","mean_cps":null,"sd_cps":null,"sem_cps":null,"min_cps":null,"max_cps":null,"pooled_cps":null,"pooled_sigma":null,"chi2_ndf":null,"mean_usvh":null,"dose_usv":null"#
        );
        assert!(s.push(row(2, 0, 0.0)));
        assert_eq!(
            fields(&s),
            r#","mean_cps":0,"sd_cps":null,"sem_cps":null,"min_cps":0,"max_cps":0,"pooled_cps":0,"pooled_sigma":0.25,"chi2_ndf":null,"mean_usvh":0,"dose_usv":0"#
        );
    }

    #[test]
    fn unequal_live_times_and_zero_count_weight() {
        let mut s = Statistics::default();
        assert!(s.push(row(1, 0, 1.0)));
        assert!(s.push(row(2, 4, 4.0)));
        let text = fields(&s);
        // CPS 0 and 1, both with sigma 0.5. Live times 2 s and 4 s.
        let expected = [
            0.5,
            core::f64::consts::FRAC_1_SQRT_2,
            0.5,
            0.0,
            1.0,
            4.0 / 6.0,
            2.0 / 6.0,
            2.0,
            1.5,
            10.0 / 3600.0,
        ];
        let parts = text[1..].split(',');
        assert_eq!(parts.clone().count(), expected.len());
        for (part, want) in parts.zip(expected) {
            let actual = part.split_once(':').unwrap().1.parse::<f64>().unwrap();
            assert!((actual - want).abs() < 1e-14);
        }
    }

    #[test]
    fn unequal_weights_use_inverse_variance() {
        let mut s = Statistics::default();
        assert!(s.push(row(1, 1, 0.0)));
        assert!(s.push(row(1, 4, 0.0)));
        // Weights 4 and 1, weighted mean 0.8, scatter 1.8.
        assert!((s.weighted.mean - 0.8).abs() < 1e-14);
        assert!((s.weighted.scatter - 1.8).abs() < 1e-14);
    }

    #[test]
    fn rejects_bad_rows_without_partial_update() {
        let mut s = Statistics::default();
        assert!(s.push(row(1, u64::MAX, 0.0)));
        let before = fields(&s);
        for bad in [
            Counts::default(),
            row(1, 1, 0.0),
            row(1, 0, f64::NAN),
            row(1, 0, -1.0),
            Counts {
                live_us: 3,
                ..row(1, 0, 0.0)
            },
        ] {
            assert!(!s.push(bad));
            assert_eq!(fields(&s), before);
        }
    }

    #[test]
    fn different_duration_design_219() {
        let mut stats = Statistics::default();
        assert!(stats.push(row(1, 2, 0.125)));
        assert!(stats.push(row(2, 8, 0.75)));
        assert!(fields(&stats).contains(r#""mean_usvh":0.25,"#));
        assert_eq!(stats.pooled_rate(), Some(0.875 / 3.0));
        assert_eq!(stats.total(), row(3, 10, 0.875));
    }
    #[test]
    fn normalized_integer_root_matches_host_sqrt() {
        for x in [
            0.0,
            f64::from_bits(1),
            f64::MIN_POSITIVE,
            0.1,
            0.5,
            1.0,
            2.0,
            4.0,
            f64::MAX,
        ] {
            assert_eq!(root(x), x.sqrt());
        }
    }
}
