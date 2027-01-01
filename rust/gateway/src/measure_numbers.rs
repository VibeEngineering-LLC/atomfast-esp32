//! C2 CSV numbers (af_meas.h am_numtxt, af_fmtval.h af_fmt_rate).
//! Use binary64 throughout. On error discard the entire CSV row.
use core::fmt::{self, Write};

#[derive(Default)]
struct Text {
    bytes: [u8; 32],
    len: usize,
}

impl Write for Text {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let end = self.len.checked_add(s.len()).ok_or(fmt::Error)?;
        self.bytes
            .get_mut(self.len..end)
            .ok_or(fmt::Error)?
            .copy_from_slice(s.as_bytes());
        self.len = end;
        Ok(())
    }
}

impl Text {
    fn text(&self) -> Result<&str, fmt::Error> {
        core::str::from_utf8(&self.bytes[..self.len]).map_err(|_| fmt::Error)
    }

    fn parts(&self) -> Result<(&str, i32), fmt::Error> {
        let (mantissa, exponent) = self.text()?.split_once('e').ok_or(fmt::Error)?;
        Ok((mantissa, exponent.parse().map_err(|_| fmt::Error)?))
    }
}

/// C %g switches notation using the exponent *after* rounding.
pub fn general(w: &mut impl Write, v: f64, digits: usize) -> fmt::Result {
    if !v.is_finite() {
        return Ok(());
    }
    if !(1..=17).contains(&digits) {
        return Err(fmt::Error);
    }
    let mut tmp = Text::default();
    write!(tmp, "{:.*e}", digits - 1, v)?;
    let (m, e) = tmp.parts()?;
    let trim = |s: &str| s.trim_end_matches('0').trim_end_matches('.').len();
    if e < -4 || e >= digits as i32 {
        let len = if m.contains('.') { trim(m) } else { m.len() };
        return write!(w, "{}e{:+03}", &m[..len], e);
    }
    let decimals = (digits as i32 - 1 - e) as usize;
    tmp.len = 0;
    write!(tmp, "{v:.decimals$}")?;
    let text = tmp.text()?;
    w.write_str(if decimals == 0 {
        text
    } else {
        &text[..trim(text)]
    })
}

// Rust core's decimal formatter/parser supply scale and power without libm.
fn exponent(x: f64) -> Result<i32, fmt::Error> {
    let mut tmp = Text::default();
    write!(tmp, "{x:e}")?;
    Ok(tmp.parts()?.1)
}

fn precision(x: f64) -> Result<i32, fmt::Error> {
    let e = exponent(x)?;
    let mut tmp = Text::default();
    write!(tmp, "1e{e}")?;
    let scale = tmp.text()?.parse::<f64>().map_err(|_| fmt::Error)?;
    if scale == 0.0 {
        return Err(fmt::Error);
    }
    let first = (x / scale + 1e-12) as u8;
    Ok(i32::from(matches!(first, 1 | 2)) - e)
}

fn round_to(x: f64, decimals: i32) -> f64 {
    let scale = 10u64.pow(decimals.unsigned_abs()) as f64;
    let scaled = if decimals >= 0 { x * scale } else { x / scale };
    // Above 2^52 the floating-point spacing is at least one.
    let y = scaled + 0.5;
    let floor = if y.abs() >= (1u64 << 52) as f64 {
        y
    } else {
        let trunc = (y as i64) as f64;
        if trunc > y {
            trunc - 1.0
        } else {
            trunc
        }
    };
    if decimals >= 0 {
        floor / scale
    } else {
        floor * scale
    }
}

fn scientific(w: &mut impl Write, x: f64, raw_precision: i32) -> fmt::Result {
    let digits = (exponent(x.abs())? + raw_precision).max(0) as usize;
    let mut tmp = Text::default();
    write!(tmp, "{x:.digits$e}")?;
    let (m, e) = tmp.parts()?;
    // In af_fmt_exp removing '+' skips the branch that removes leading zeros.
    if e >= 0 {
        write!(w, "{m}e{e:02}")
    } else {
        write!(w, "{m}e{e}")
    }
}

/// Emit value and absolute uncertainty only, with exactly one separator.
pub fn rate(w: &mut impl Write, value: Option<f64>, eps: Option<f64>) -> fmt::Result {
    let Some(v) = value.filter(|x| x.is_finite()) else {
        return w.write_char(',');
    };
    let Some(pct) = eps.filter(|x| x.is_finite() && *x >= 0.0) else {
        general(w, v, 3)?;
        return w.write_char(',');
    };
    if v == 0.0 {
        return w.write_str("0,0");
    }
    if pct == 0.0 {
        general(w, v, 3)?;
        return w.write_str(",0");
    }
    let abs = v.abs() * pct / 100.0;
    if !abs.is_finite() || abs == 0.0 {
        return Err(fmt::Error);
    }
    let raw = precision(abs)?;
    let rounded = round_to(abs, raw.clamp(-12, 12));
    if !(1e-4..1e9).contains(&v.abs()) {
        scientific(w, v, raw)?;
        w.write_char(',')?;
        return if rounded > 0.0 {
            scientific(w, rounded, raw)
        } else {
            w.write_char('0')
        };
    }
    let dec = if rounded > 0.0 {
        precision(rounded)?
    } else {
        raw
    }
    .clamp(-12, 12);
    let rv = round_to(v, dec);
    let digits = dec.max(0) as usize;
    write!(w, "{rv:.digits$},{rounded:.digits$}")
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::string::String;

    #[test]
    fn general_notation_after_rounding() {
        for (v, digits, expected) in [
            (0.0, 6, "0"),
            (-0.0, 3, "-0"),
            (120.0, 3, "120"),
            (0.0001, 3, "0.0001"),
            (0.00001, 6, "1e-05"),
            (999.9, 3, "1e+03"),
            (999999.9, 6, "1e+06"),
            (1.0 / 3.0, 6, "0.333333"),
            (f64::NAN, 6, ""),
        ] {
            let mut text = String::new();
            general(&mut text, v, digits).unwrap();
            assert_eq!(text, expected);
        }
    }

    #[test]
    fn absent_fields_zero_and_c2_sample() {
        for (v, eps, expected) in [
            (None, Some(2.0), ","),
            (Some(f64::INFINITY), Some(2.0), ","),
            (Some(1.234), None, "1.23,"),
            (Some(1.234), Some(-1.0), "1.23,"),
            (Some(0.0), Some(1.0), "0,0"),
            (Some(1.234), Some(0.0), "1.23,0"),
            (Some(0.5), Some(28.9), "0.50,0.14"),
            (Some(12.5), Some(40.0), "13,5"),
            (Some(125.0), Some(40.0), "130,50"),
            (Some(1.0), Some(9.9), "1.00,0.10"),
            (Some(1e-4), Some(10.0), "0.000100,0.000010"),
            (Some(1e-5), Some(10.0), "1.00e-5,1.0e-6"),
            (Some(1e9), Some(10.0), "1.00e09,1.0e08"),
        ] {
            let mut text = String::new();
            rate(&mut text, v, eps).unwrap();
            assert_eq!(text, expected);
        }
    }
}
