//! Rust CSV 1, design.md lines 117, 127–139. One kind per file.
//! Source is scoped to the instance, immutable dictionary revision.
//! The file alone cannot replace the source catalog.
use super::{wide, word, Record};
use core::fmt::{self, Write};
pub(super) const HEADER:&str=concat!(
"version,instance,stream,seq,revision,boot,mono_us,utc_us,time_quality,source,kind,",
"series,result,attempt,live_us,total_pulses,packets,missing,cps,sigma_cps,rate_usvh,sigma_usvh,epsilon_pct,valid,reason\r\n");
pub(super) fn row(
    w: &mut impl Write,
    instance: &[u8; 24],
    dict: u64,
    r: &Record,
    unknown: bool,
) -> fmt::Result {
    if dict == 0 || *instance == [0; 24] {
        return Err(fmt::Error);
    }
    let stop = match word(r, 80) {
        1 => "target_limit",
        2 => "target",
        3 => "limit",
        4 => "duration",
        5 => "manual",
        6 => "interrupted",
        7 => "lost",
        8 => "cancelled",
        9 => "storage_error",
        10 => "history_end",
        _ => return Err(fmt::Error),
    };
    let quality = match r[60] {
        0 => "unknown",
        1 => "rtc",
        2 => "ntp",
        3 => "browser",
        4 => "derived",
        _ => return Err(fmt::Error),
    };
    w.write_str("1,")?;
    for b in instance {
        write!(w, "{b:02x}")?;
    }
    write!(
        w,
        ",{},{},{},{},{},",
        word(r, 0),
        wide(r, 8),
        word(r, 4),
        wide(r, 24),
        wide(r, 32)
    )?;
    if r[60] != 0 {
        write!(w, "{}", wide(r, 40) as i64)?;
    }
    write!(
        w,
        ",{quality},d{dict},measurement,{},{},{},{},{},{},",
        wide(r, 64),
        word(r, 72),
        word(r, 76),
        wide(r, 104),
        wide(r, 112),
        wide(r, 120)
    )?;
    if !unknown {
        write!(w, "{}", wide(r, 128))?;
    }
    for k in 0..5 {
        w.write_char(',')?;
        if r[56] & (2 << k) != 0 {
            let v = f64::from_bits(wide(r, 136 + 8 * k));
            if !v.is_finite() {
                return Err(fmt::Error);
            }
            write!(w, "{v:e}")?;
        }
    }
    write!(w, ",{},{}\r\n", r[61], stop)
}

// Keep small exports in one buffer. Beyond capacity continue checking
// every field and counting bytes without exposing the partial response.
pub(super) struct SizedOutput<'a, 'b>(pub &'a mut crate::http::Writer<'b>);
impl Write for SizedOutput<'_, '_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let w = &mut self.0;
        let end = w.used.checked_add(s.len()).ok_or(fmt::Error)?;
        if let Some(out) = w.dst.get_mut(w.used..end) {
            out.copy_from_slice(s.as_bytes())
        }
        w.used = end;
        Ok(())
    }
}
