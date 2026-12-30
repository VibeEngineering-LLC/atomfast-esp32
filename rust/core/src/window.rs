//! One half-open interval. The caller partitions decoded registrations by
//! device, input stream, boot and configuration before feeding a window.

use crate::decoder::Sample;

const SECOND: u64 = 1_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowError {
    Outside,
    RegistrationOrder,
    Full,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stats {
    pub start_us: u64,
    pub duration_us: u64,
    pub first_seq: u64,
    pub last_seq: u64,
    pub packets: u16,
    pub total_pulses: u64,
    pub live_us: u64,
    pub incomplete: bool,
    pub unknown_coverage: bool,
    pub flags: u8,
    pub modes: u8,
    pub dose_msv: f64,
    pub rate_usvh: f64,
    pub pulses_2s: f64,
    pub battery_pct: Option<f64>,
    pub temp_c: f64,
    pub rate_range_usvh: (f32, f32),
    pub pulse_range_2s: (u16, u16),
    // Counting statistics always use the whole sample set, regardless of modes.
    pub mean_rate_usvh: f64,
    pub last_rate_usvh: f64,
    pub cps: f64,
    pub sigma_cps: f64,
    pub sigma_usvh: Option<f64>,
    pub epsilon_pct: Option<f64>,
}

impl Stats {
    pub fn zero_count(&self) -> bool {
        self.total_pulses == 0
    }

    pub fn display_cps(&self) -> f64 {
        self.pulses_2s / 2.0
    }
}

#[derive(Clone, Debug)]
pub struct Window {
    start_us: u64,
    end_us: u64,
    modes: u8,
    first_seq: u64,
    last_seq: u64,
    last_us: u64,
    last: Option<Sample>,
    unknown_coverage: bool,
    packets: u16,
    total_pulses: u64,
    flags: u8,
    dose_sum: f64,
    rate_sum: f64,
    temp_sum: f64,
    battery_sum: f64,
    battery_n: u16,
    rate_range: (f32, f32),
    pulse_range: (u16, u16),
}

impl Window {
    /// Caller checks the configured period. Reject unrepresentable M1 durations.
    pub fn new(start_us: u64, end_us: u64, modes: u8) -> Option<Self> {
        let duration = end_us.checked_sub(start_us)?;
        let encoded = if duration % 1000 == 0 {
            duration / 1000
        } else {
            duration
        };
        if duration == 0 || encoded > u64::from(u32::MAX) || modes > 31 {
            return None;
        }
        Some(Self {
            start_us,
            end_us,
            modes,
            first_seq: 0,
            last_seq: 0,
            last_us: start_us,
            last: None,
            unknown_coverage: false,
            packets: 0,
            total_pulses: 0,
            flags: 0,
            dose_sum: 0.0,
            rate_sum: 0.0,
            temp_sum: 0.0,
            battery_sum: 0.0,
            battery_n: 0,
            rate_range: (f32::MAX, 0.0),
            pulse_range: (u16::MAX, 0),
        })
    }

    /// Input must be a successful decoder result in registration order.
    /// Errors leave the accumulator unchanged, including at the right edge.
    pub fn push(&mut self, seq: u64, at_us: u64, sample: Sample) -> Result<(), WindowError> {
        if !(self.start_us..self.end_us).contains(&at_us) {
            return Err(WindowError::Outside);
        }
        if self.last.is_some() && (seq <= self.last_seq || at_us < self.last_us) {
            return Err(WindowError::RegistrationOrder);
        }
        let packets = self.packets.checked_add(1).ok_or(WindowError::Full)?;
        let delta = at_us - self.last_us;
        if self.last.is_none() {
            self.first_seq = seq;
        } else if delta < SECOND || seq - self.last_seq != 1 {
            self.unknown_coverage = true;
        }
        self.unknown_coverage |= delta >= 3 * SECOND;
        self.last_us = at_us;
        self.last_seq = seq;
        self.last = Some(sample);
        self.packets = packets;
        self.flags |= sample.flags;
        // At most 65535 u16 counts. The integer sum is exact even in binary64.
        self.total_pulses += u64::from(sample.pulses_2s);
        self.dose_sum += f64::from(sample.dose_msv);
        self.rate_sum += f64::from(sample.rate_usvh);
        self.temp_sum += f64::from(sample.temp_c);
        if let Some(pct) = sample.battery_pct {
            self.battery_sum += f64::from(pct);
            self.battery_n += 1;
        }
        self.rate_range.0 = self.rate_range.0.min(sample.rate_usvh);
        self.rate_range.1 = self.rate_range.1.max(sample.rate_usvh);
        self.pulse_range.0 = self.pulse_range.0.min(sample.pulses_2s);
        self.pulse_range.1 = self.pulse_range.1.max(sample.pulses_2s);
        Ok(())
    }

    /// Evaluate the entire planned interval without advancing any ledger cursor.
    /// Observed gaps do not establish a count of lost packets.
    pub fn stats(&self) -> Option<Stats> {
        let last = self.last?;
        let unknown_coverage = self.unknown_coverage || self.end_us - self.last_us >= 3 * SECOND;
        let count = f64::from(self.packets);
        let live = 2.0 * count;
        let mean_rate_usvh = self.rate_sum / count;
        let last_rate_usvh = f64::from(last.rate_usvh);
        let choose = |bit: u8, mean, recent| if self.modes & bit == 0 { mean } else { recent };
        let battery_pct = if self.modes & 8 != 0 {
            last.battery_pct.map(f64::from)
        } else if self.battery_n > 0 {
            Some(self.battery_sum / f64::from(self.battery_n))
        } else {
            None
        };
        let root = (self.total_pulses != 0).then(|| count_root(self.total_pulses));
        Some(Stats {
            start_us: self.start_us,
            duration_us: self.end_us - self.start_us,
            first_seq: self.first_seq,
            last_seq: self.last_seq,
            packets: self.packets,
            total_pulses: self.total_pulses,
            live_us: 2 * SECOND * u64::from(self.packets),
            incomplete: unknown_coverage || (self.modes & 8 == 0 && self.battery_n != self.packets),
            unknown_coverage,
            flags: self.flags,
            modes: self.modes,
            dose_msv: choose(1, self.dose_sum / count, f64::from(last.dose_msv)),
            rate_usvh: choose(2, mean_rate_usvh, last_rate_usvh),
            pulses_2s: choose(
                4,
                self.total_pulses as f64 / count,
                f64::from(last.pulses_2s),
            ),
            battery_pct,
            temp_c: choose(16, self.temp_sum / count, f64::from(last.temp_c)),
            rate_range_usvh: self.rate_range,
            pulse_range_2s: self.pulse_range,
            mean_rate_usvh,
            last_rate_usvh,
            cps: self.total_pulses as f64 / live,
            sigma_cps: root.unwrap_or(1.0) / live,
            sigma_usvh: root.map(|r| mean_rate_usvh / r),
            epsilon_pct: root.map(|r| 100.0 / r),
        })
    }
}

// For 1 <= n <= 65535², normalize the root to a 53-bit significand.
// Round sqrt(x) up iff x > (floor(sqrt(x)) + 1/2)². An integer x cannot tie.
fn count_root(n: u64) -> f64 {
    let shift = 52 - n.ilog2() / 2;
    let x = u128::from(n) << (2 * shift);
    let floor = x.isqrt();
    let rounded = floor + u128::from(x - floor * floor > floor);
    rounded as f64 / (1_u64 << shift) as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(pulses_2s: u16, rate_usvh: f32) -> Sample {
        Sample {
            raw: [0; 13],
            flags: 1,
            dose_msv: 1.0,
            rate_usvh,
            pulses_2s,
            cps: f32::from(pulses_2s) / 2.0,
            battery_pct: Some(80),
            temp_c: -1,
        }
    }

    #[test]
    fn partial_minute() {
        let mut w = Window::new(0, 60 * SECOND, 0).unwrap();
        for (i, pulses) in [2, 4, 6, 8, 16].into_iter().enumerate() {
            let seq = i as u64 + 1;
            w.push(
                seq,
                (seq - 1) * 2 * SECOND,
                sample(pulses, seq as f32 / 10.0),
            )
            .unwrap();
        }
        let s = w.stats().unwrap();
        assert_eq!((s.total_pulses, s.live_us), (36, 10 * SECOND));
        assert_eq!((s.cps, s.sigma_cps), (3.6, 0.6));
        assert_eq!(s.epsilon_pct, Some(100.0 / 6.0));
        assert_eq!(s.mean_rate_usvh, 0.30000000447034836);
        assert_eq!(s.last_rate_usvh, 0.5);
        assert!(s.incomplete && s.unknown_coverage);
        assert_eq!(
            w.push(6, 60 * SECOND, sample(1, 0.0)),
            Err(WindowError::Outside)
        );
        assert_eq!(w.stats(), Some(s));
    }

    #[test]
    fn empty_and_zero_are_distinct() {
        let mut w = Window::new(0, 4 * SECOND, 0).unwrap();
        assert_eq!(w.stats(), None);
        w.push(1, 0, sample(0, 0.0)).unwrap();
        w.push(2, 2 * SECOND, sample(0, 0.0)).unwrap();
        let s = w.stats().unwrap();
        assert!(s.zero_count() && !s.incomplete);
        assert_eq!((s.cps, s.sigma_cps), (0.0, 0.25));
        assert_eq!((s.sigma_usvh, s.epsilon_pct), (None, None));
    }

    #[test]
    fn exact_edges_and_no_duplicate_registration() {
        let edge = 2_000_500;
        assert!(Window::new(edge, edge, 0).is_none());
        assert!(Window::new(edge, 0, 0).is_none());
        assert!(Window::new(0, 1, 32).is_none());
        assert!(Window::new(0, u64::from(u32::MAX) + 1, 0).is_none());
        let mut left = Window::new(SECOND, edge, 0).unwrap();
        let mut right = Window::new(edge, 4 * SECOND, 0).unwrap();
        let p = sample(4, 1.0);
        for (seq, t) in [(1, 2_000_250), (2, edge - 1), (3, edge), (4, edge + 1)] {
            assert_eq!(left.push(seq, t, p).is_ok(), t < edge);
            assert_eq!(right.push(seq, t, p).is_ok(), t >= edge);
        }
        let a = left.stats().unwrap();
        assert_eq!((a.first_seq, a.last_seq, a.duration_us), (1, 2, 1_000_500));
        assert_eq!(
            right.push(4, edge + 2, p),
            Err(WindowError::RegistrationOrder)
        );
        assert_eq!(right.push(5, edge, p), Err(WindowError::RegistrationOrder));
        let b = right.stats().unwrap();
        assert_eq!((b.first_seq, b.last_seq, b.total_pulses), (3, 4, 8));
    }

    #[test]
    fn observed_coverage() {
        for (start, gap, tail, unknown) in [
            (0, SECOND, 2_999_999, false),
            (0, SECOND - 1, SECOND, true),
            (0, 2_999_999, SECOND, false),
            (0, 3 * SECOND, SECOND, true),
            (0, 6 * SECOND, SECOND, true),
            (3 * SECOND, 2 * SECOND, SECOND, true),
            (0, 2 * SECOND, 3 * SECOND, true),
        ] {
            let mut w = Window::new(0, start + gap + tail, 0).unwrap();
            w.push(1, start, sample(4, 0.1)).unwrap();
            w.push(2, start + gap, sample(4, 0.9)).unwrap();
            let s = w.stats().unwrap();
            assert_eq!(s.unknown_coverage, unknown);
            assert_eq!(s.live_us, 4 * SECOND);
            assert_eq!(s.mean_rate_usvh, 0.4999999888241291);
            assert_eq!(
                s.sigma_usvh,
                Some(s.mean_rate_usvh / (2.0 * core::f64::consts::SQRT_2))
            );
        }
        assert_eq!(count_root(65535 * 65535), 65535.0);
    }

    #[test]
    fn ordered_binary64_mean() {
        let tiny = f32::from_bits((127 - 53) << 23);
        for (rates, bits) in [
            ([1.0, tiny, tiny], 0x3fd5_5555_5555_5555),
            ([tiny, tiny, 1.0], 0x3fd5_5555_5555_5557),
        ] {
            let mut w = Window::new(0, 6 * SECOND, 0).unwrap();
            for (i, rate) in rates.into_iter().enumerate() {
                w.push(i as u64 + 1, i as u64 * 2 * SECOND, sample(1, rate))
                    .unwrap();
            }
            assert_eq!(w.stats().unwrap().rate_usvh.to_bits(), bits);
        }
    }

    #[test]
    fn independent_modes_and_missing_battery() {
        for m in 0..32 {
            for battery_pct in [Some(81), None] {
                let mut w = Window::new(0, 4 * SECOND, m).unwrap();
                w.push(1, 0, sample(4, 2.0)).unwrap();
                let last = Sample {
                    flags: 4,
                    dose_msv: 3.0,
                    temp_c: -2,
                    battery_pct,
                    ..sample(12, 6.0)
                };
                w.push(2, 2 * SECOND, last).unwrap();
                let s = w.stats().unwrap();
                assert_eq!((s.flags, s.total_pulses, s.cps), (5, 16, 4.0));
                assert_eq!(s.rate_range_usvh, (2.0, 6.0));
                assert_eq!(s.pulse_range_2s, (4, 12));
                assert_eq!(s.dose_msv, if m & 1 == 0 { 2.0 } else { 3.0 });
                assert_eq!(s.rate_usvh, if m & 2 == 0 { 4.0 } else { 6.0 });
                assert_eq!(s.display_cps(), if m & 4 == 0 { 4.0 } else { 6.0 });
                assert_eq!(s.temp_c, if m & 16 == 0 { -1.5 } else { -2.0 });
                let mean = if battery_pct.is_some() { 80.5 } else { 80.0 };
                assert_eq!(
                    s.battery_pct,
                    if m & 8 == 0 {
                        Some(mean)
                    } else {
                        battery_pct.map(f64::from)
                    }
                );
                assert_eq!(s.incomplete, m & 8 == 0 && battery_pct.is_none());
            }
        }
    }
}
