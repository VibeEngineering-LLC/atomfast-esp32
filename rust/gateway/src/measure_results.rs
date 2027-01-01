//! Authenticated results for an unassigned local AFM1 volume.
#[path = "full_measure.rs"]
mod full;
use super::{Driver, Flash, Running, Scanner};
use crate::afm_store::measure_store::history::Item;
use crate::measure_query::Selection;
fn selected(filter: Selection, r: &Record) -> bool {
    match filter {
        Selection::All => true,
        Selection::Unknown => r[60] == 0,
        Selection::Seq { first, last, boot } => {
            (first..=last).contains(&wide(r, 8)) && boot.is_none_or(|v| v == wide(r, 24))
        }
        Selection::Utc { from, to } => r[60] != 0 && (from..to).contains(&(wide(r, 40) as i64)),
    }
}
use crate::{
    afm_store::Descriptor,
    http::{Access, Response, Writer},
    measure_query,
};
use atomfast_core::history_plan::HistoryPlan;
use atomfast_core::{afm::Page, measure_record::Record};
use core::fmt::{self, Write};
fn wide(r: &Record, k: usize) -> u64 {
    u64::from_le_bytes(r[k..k + 8].try_into().unwrap())
}
fn word(r: &Record, k: usize) -> u32 {
    u32::from_le_bytes(r[k..k + 4].try_into().unwrap())
}
fn reason(r: &Record) -> Result<&'static str, fmt::Error> {
    Ok(match word(r, 80) {
        1 => "target_limit",
        2 => "sigma",
        3 => "limit",
        4 => "time",
        5 => "manual",
        6 => "interrupted",
        7 => "error",
        10 => "history_end",
        _ => return Err(fmt::Error),
    })
}
const CSV_HEADER:&str="i,t0_utc,t_s,counts,cps,cps_sigma,usv_h,usv_h_sigma,valid,stop_reason,eps_achieved_pct,attempt,npk,lost_packets,partial,raw_seq0,raw_seq1\n";
// Reproduce the clock that was already running at the start. Never use
// a later synchronization to backfill an unknown time. A same-tick change
// is ambiguous because the ring has no inter-stream tie breaker.
#[derive(Default, Clone, Copy)]
struct Timing {
    start: Option<(i64, Option<u64>)>,
    jump: Option<bool>,
}
fn timing(log: &Page, r: &Record) -> Timing {
    let boot = wide(r, 24);
    let start = wide(r, 88);
    let end = wide(r, 96);
    let Some(c) = crate::wall_page::rows(log)
        .rev()
        .find(|c| c.boot == boot && c.mono <= start)
    else {
        return Timing {
            start: None,
            jump: (crate::wall_page::dropped(log) == 0).then_some(false),
        };
    };
    if c.mono == start {
        return Timing::default();
    }
    let Some(utc) = i64::try_from(start - c.mono)
        .ok()
        .and_then(|delta| c.utc.checked_add(delta))
    else {
        return Timing::default();
    };
    // C2 compares the offsets of integer seconds, strictly above 5 s.
    // Remember intermediate steps even when a later step cancels one.
    let offset = |u: i64, m: u64| u / 1_000_000 - (m / 1_000_000) as i64;
    let initial = offset(utc, start);
    let mut jump = Some(false);
    for step in crate::wall_page::rows(log).rev() {
        if step.boot > boot || step.mono > end {
            continue;
        }
        if step.boot < boot || step.mono <= start {
            break;
        }
        if step.mono == end {
            jump = None;
            continue;
        }
        if initial.abs_diff(offset(step.utc, step.mono)) > 5 {
            jump = Some(true);
            break;
        }
    }
    Timing {
        start: Some((utc, Some(c.revision))),
        jump,
    }
}
// A history result has immutable UTC bounds, even when the clock ring
// has wrapped. Never claim a clock revision absent from the retained log.
fn reviewed_time(
    log: &Page,
    anchors: &Page,
    r: &Record,
    plan: Option<&HistoryPlan>,
) -> Option<Timing> {
    let Some(plan) = plan else {
        if word(r, 80) == 10 {
            return None;
        }
        let mut t = timing(log, r);
        if let Some(utc) = crate::afm_store::measure_store::anchor::start(anchors, r) {
            if t.start.is_some_and(|(known, _)| known != utc) {
                return None;
            }
            if t.start.is_none() {
                t.start = Some((utc, None));
                if r[60] != 0 {
                    let delta = (wide(r, 40) as i64 / 1_000_000) - (wide(r, 96) / 1_000_000) as i64;
                    let origin = utc / 1_000_000 - (wide(r, 88) / 1_000_000) as i64;
                    if delta.abs_diff(origin) > 5 {
                        t.jump = Some(true)
                    }
                }
            }
        }
        return Some(t);
    };
    if !plan.matches_result(r) {
        return None;
    }
    let from = plan.from.checked_mul(1_000_000)?;
    let revision = timing(log, r)
        .start
        .filter(|(utc, _)| *utc == from)
        .and_then(|(_, rev)| rev);
    Some(Timing {
        start: Some((from, revision)),
        jump: Some(false),
    })
}
fn origin(w: &mut impl Write, h: &HistoryPlan) -> fmt::Result {
    write!(
        w,
        r#","mode":"history","plan_id":{},"plan_revision":{},"from":{},"to":{},"history_stream":{},"name":""#,
        h.id, h.revision, h.from, h.to, h.stream
    )?;
    for c in h.name().ok_or(fmt::Error)?.chars() {
        match c {
            '"' | '\\' => {
                w.write_char('\\')?;
                w.write_char(c)?
            }
            '\0'..='\x1f' => write!(w, "\\u{:04x}", c as u32)?,
            _ => w.write_char(c)?,
        }
    }
    w.write_str(r#"","input_versions_sha256":""#)?;
    for b in h.digest {
        write!(w, "{b:02x}")?
    }
    w.write_str(r#"","input_reverified":false"#)
}
fn iso(w: &mut impl Write, us: i64) -> fmt::Result {
    let seconds = u32::try_from(us / 1_000_000).map_err(|_| fmt::Error)?;
    let mut days = seconds / 86400;
    let mut year = 1970;
    let leap = |y: u32| y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    loop {
        let n = 365 + u32::from(leap(year));
        if days < n {
            break;
        }
        days -= n;
        year += 1;
    }
    for (i, n) in [
        31,
        28 + u32::from(leap(year)),
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ]
    .into_iter()
    .enumerate()
    {
        if days < n {
            return write!(
                w,
                "{year:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
                i + 1,
                days + 1,
                seconds / 3600 % 24,
                seconds / 60 % 60,
                seconds % 60
            );
        }
        days -= n;
    }
    Err(fmt::Error)
}
#[path = "legacy_measure.rs"]
mod legacy;
fn row(w: &mut Writer<'_>, r: &Record, unknown: bool, time: Timing) -> fmt::Result {
    let reason = reason(r)?;
    write!(
        w,
        r#"{{"i":{},"attempt":{},"valid":{},"t0_mono_s":{},"t_ms":{},"counts":{},"npk":{},"lost":"#,
        word(r, 72),
        word(r, 76),
        r[61] == 1,
        wide(r, 88) / 1_000_000,
        wide(r, 104) / 1000,
        wide(r, 112),
        wide(r, 120)
    )?;
    if unknown {
        w.write_str("null")?
    } else {
        write!(w, "{}", wide(r, 128))?
    }
    if let Some((us, rev)) = time.start {
        write!(
            w,
            r#","t0_utc":{},"t0_utc_us":{},"t0_clock_revision":"#,
            us / 1_000_000,
            us
        )?;
        if let Some(rev) = rev {
            write!(w, "{rev}")?
        } else {
            w.write_str("null")?
        }
    } else {
        w.write_str(r#","t0_utc":null"#)?;
    }
    w.write_str(r#","time_jump":"#)?;
    w.write_str(match time.jump {
        None => "null",
        Some(true) => "true",
        Some(false) => "false",
    })?;
    w.write_str(r#","end_utc_us":"#)?;
    let quality = match r[60] {
        0 => "unknown",
        1 => "rtc",
        2 => "ntp",
        3 => "browser",
        _ => return Err(fmt::Error),
    };
    if r[60] == 0 {
        w.write_str("null")?;
    } else {
        write!(w, "{}", wide(r, 40) as i64)?;
    }
    write!(w, r#","time_quality":"{}""#, quality)?;
    for (i, key) in ["cps", "cps_sigma", "usv_h", "usv_h_sigma", "eps_pct"]
        .iter()
        .enumerate()
    {
        write!(w, r#","{}":"#, key)?;
        if r[56] & (2 << i) == 0 {
            w.write_str("null")?
        } else {
            write!(w, "{:e}", f64::from_bits(wide(r, 136 + 8 * i)))?
        }
    }
    write!(
        w,
        r#","seq":{},"stop_reason":"{}","partial":{},"goal_missed":{},"segments":{},"boot":{},"known_missing":{}}}"#,
        wide(r, 8),
        reason,
        r[84] & 4 != 0,
        word(r, 80) == 3,
        wide(r, 248),
        wide(r, 24),
        wide(r, 128)
    )
}
use super::MeasureState;
use crate::afm_store::measure_store::history::Walk;
use crate::measure_query::Kind;
#[derive(Default)]
struct Run {
    id: u64,
    rows: u32,
    valid: u32,
    pulses: u64,
    packets: u64,
}
impl Run {
    fn push(
        &mut self,
        w: &mut Writer<'_>,
        r: &Record,
        current: Option<MeasureState>,
    ) -> fmt::Result {
        let id = wide(r, 64);
        if self.id != id {
            if self.id != 0 {
                self.emit(w, current)?;
                w.write_str(",")?;
            }
            *self = Self {
                id,
                ..Self::default()
            };
        }
        self.rows += 1;
        if r[61] == 1 {
            self.valid += 1;
            self.pulses = self.pulses.checked_add(wide(r, 112)).ok_or(fmt::Error)?;
            self.packets = self.packets.checked_add(wide(r, 120)).ok_or(fmt::Error)?;
        }
        Ok(())
    }
    fn emit(&self, w: &mut Writer<'_>, current: Option<MeasureState>) -> fmt::Result {
        use atomfast_core::measurement::Phase;
        write!(
            w,
            r#"{{"id":{},"res_n":{},"n_valid":{},"valid_pulses":{},"valid_packets":{}"#,
            self.id, self.rows, self.valid, self.pulses, self.packets
        )?;
        if let Some(s) = current.filter(|s| s.id == self.id) {
            let phase = match s.phase {
                Phase::Calendar | Phase::Waiting(_) => "WAIT",
                Phase::Active => "RUN",
                Phase::Paused => "PAUSED",
                Phase::Absent(_) => "ABSENT",
                Phase::Stopped => "STOPPED",
                Phase::Complete => "COMPLETE",
                Phase::Interrupted => "INTERRUPTED",
                Phase::JournalFull => "FULL",
            };

            let c = s.progress.unwrap_or_default();
            write!(
                w,
                r#","state":"{}","result":{},"attempt":{},"packets":{},"pulses":{},"live_us":{}"#,
                phase, s.result, s.attempt, c.packets, c.pulses, c.live_us
            )?;
            let stats = c.stats();
            for (key, value) in [
                ("cps", stats.map(|v| v.cps)),
                ("usv_h", stats.map(|v| v.rate_usvh)),
                ("eps_pct", stats.and_then(|v| v.epsilon_pct)),
            ] {
                write!(w, r#","{key}":"#)?;
                if let Some(v) = value {
                    write!(w, "{v:e}")?
                } else {
                    w.write_str("null")?
                }
            }
        } else {
            // Final attempt alone cannot establish how the series ended.
            w.write_str(r#","state":null"#)?;
        }
        w.write_str("}")
    }
    fn finish(&self, w: &mut Writer<'_>, current: Option<MeasureState>) -> fmt::Result {
        if self.id != 0 {
            self.emit(w, current)?;
        }
        if let Some(s) = current.filter(|s| s.id != self.id) {
            if s.id < self.id {
                return Err(fmt::Error);
            }
            if self.id != 0 {
                w.write_str(",")?;
            }
            Self {
                id: s.id,
                ..Self::default()
            }
            .emit(w, current)?;
        }
        w.write_str("]}")
    }
}
pub struct Results {
    run: Run,
    proof: Option<crate::cold::csv_proof::Proof>,
    total_bytes: usize,
    produced: usize,
    omitted: usize,
    key: u64,
    refusal: Option<&'static str>,
    origin: Option<HistoryPlan>,
    walk: Walk,
    query: measure_query::Query,
    id: u64,
    known: bool,
    current: Option<super::MeasureState>,
    used: usize,
}
impl Results {
    pub fn refused(&self, dst: &mut [u8]) -> Option<usize> {
        let why = self.refusal?;
        let mut w = Writer { dst, used: 0 };
        write!(w,r#"{{"error":"{}","series":{},"stream":4,"seq":{},"alternative":"full Rust CSV","url":"/api/meas/results.v1.csv?id={}"#,why,self.id,self.key,self.id).ok()?;
        match self.query.selection {
            Selection::Seq { first, last, boot } => {
                write!(w, "&first={first}&last={last}").ok()?;
                if let Some(b) = boot {
                    write!(w, "&boot={b}").ok()?
                }
            }
            Selection::Utc { from, to } => write!(w, "&from_us={from}&to_us={to}").ok()?,
            _ => {}
        }
        w.write_str("\"}").ok()?;
        Some(w.used)
    }
    pub fn file_info(&self, len: usize) -> Option<(u64, usize, usize)> {
        Some((self.attachment()?, self.total_bytes.max(len), self.omitted))
    }
    pub fn attachment(&self) -> Option<u64> {
        matches!(self.query.kind, Kind::Csv | Kind::Full).then_some(self.id)
    }
}
impl<D: Driver, S: Scanner, F: Flash> Running<'_, D, S, F> {
    pub fn measurement_results<'o>(
        &mut self,
        now: u64,
        path: &str,
        body: &[u8],
        access: Access,
        d: &mut Descriptor,
        m: &mut Page,
        p: &mut Page,
        index: &mut [u8],
        dst: &'o mut [u8],
    ) -> Response<'o> {
        let mut job = None;
        loop {
            match self.results_step(now, &mut job, path, body, access, d, m, p, index, dst) {
                Ok(Some(n)) => {
                    return Response {
                        status: 200,
                        json: &dst[..n],
                    }
                }
                Ok(None) => continue,
                Err(response) => {
                    if response.status == 422 {
                        if let Some(n) = job.as_ref().and_then(|j| j.refused(dst)) {
                            return Response {
                                status: 422,
                                json: &dst[..n],
                            };
                        }
                    }
                    return response;
                }
            }
        }
    }
    /// One authenticated request. Keep the buffers private and unchanged
    /// between turns. Discard them on disconnect, failure or timeout.
    pub fn results_step(
        &mut self,
        now: u64,
        slot: &mut Option<Results>,
        path: &str,
        body: &[u8],
        access: Access,
        d: &mut Descriptor,
        m: &mut Page,
        p: &mut Page,
        index: &mut [u8],
        dst: &mut [u8],
    ) -> Result<Option<usize>, Response<'static>> {
        self.results_part(now, slot, path, body, access, d, m, p, index, dst, false)
    }
    /// With streaming enabled Some(n) is a body fragment. The caller
    /// must keep the job until the complete advertised length is sent.
    pub fn results_part(
        &mut self,
        now: u64,
        slot: &mut Option<Results>,
        path: &str,
        body: &[u8],
        access: Access,
        d: &mut Descriptor,
        m: &mut Page,
        p: &mut Page,
        index: &mut [u8],
        dst: &mut [u8],
        stream: bool,
    ) -> Result<Option<usize>, Response<'static>> {
        let fail = |status, json: &'static [u8]| Response { status, json };
        if !access.authorized {
            return Err(fail(401, br#"{"error":"unauthorized"}"#));
        }
        let Some(q) = measure_query::parse(path).filter(|_| body.is_empty()) else {
            return Err(fail(400, br#"{"error":"bad_value"}"#));
        };
        let missing = || fail(404, br#"{"error":"not_found"}"#);
        if slot.is_none() {
            let live = self.measure_state().filter(|_| self.measuring());

            let list = q.kind == Kind::Runs;
            let id = if list {
                live.map_or(0, |s| s.id)
            } else if q.id == 0 {
                let Some(s) = live else { return Err(missing()) };
                s.id
            } else {
                q.id
            };
            let current = if list {
                self.measure_state()
            } else {
                live.filter(|s| s.id == id)
            };

            *slot = Some(Results {
                run: Run::default(),
                proof: None,
                total_bytes: 0,
                produced: 0,
                omitted: 0,
                key: 0,
                refusal: None,
                origin: if list {
                    None
                } else {
                    self.journal
                        .history_for_series(id, d, m, p)
                        .map_err(|_| fail(503, br#"{"error":"results_unavailable"}"#))?
                },
                walk: if list {
                    Walk::catalog()
                } else if q.kind == Kind::Csv {
                    Walk::csv(id)
                } else {
                    Walk::new(id)
                },
                query: q,
                id,
                known: self.measure_state().is_some_and(|s| s.id == id),
                current,
                used: 0,
            });
        } else if slot.as_ref().is_some_and(|job| job.query != q) {
            return Err(fail(400, br#"{"error":"bad_value"}"#));
        }
        let job = slot.as_mut().ok_or_else(missing)?;
        let q = &job.query;
        let id = job.id;
        let current = job.current;
        let mut w = Writer {
            dst,
            used: job.used,
        };
        let unavailable = || fail(503, br#"{"error":"results_unavailable"}"#);
        let rejected = || {
            fail(
                422,
                br#"{"error":"unrepresentable","alternative":"full Rust CSV"}"#,
            )
        };
        if let Some(proof) = &mut job.proof {
            let tail = w.dst.get_mut(w.used..).ok_or_else(unavailable)?;
            let bounds = match self.journal.csv_proof(
                proof,
                job.origin.as_ref(),
                job.walk.dictionary,
                tail,
                p,
            ) {
                Ok(None) => return Ok(None),
                Err(()) => {
                    job.refusal = Some("packet_membership_unproven");
                    return Err(rejected());
                }
                Ok(Some(v)) => v,
            };
            let parent: Record = tail[..256].try_into().unwrap();
            match legacy::csv_row(&mut w, &parent, false, Some(proof.utc), Some(bounds)) {
                Ok(()) => {
                    job.proof = None;
                    job.used = w.used;
                    return Ok(None);
                }
                Err(legacy::Failure::Unrepresentable) => {
                    job.refusal = Some("legacy_range");
                    return Err(rejected());
                }
                Err(legacy::Failure::Output) => return Err(unavailable()),
            }
        }
        let instance = self.journal.instance();
        let mut pending = None;
        let (log, index) = index
            .split_at_mut_checked(core::mem::size_of::<Page>())
            .ok_or_else(unavailable)?;
        let log: &mut Page = log.try_into().map_err(|_| unavailable())?;
        let (anchors, index) = index.split_at_mut_checked(4096).ok_or_else(unavailable)?;
        let anchors: &mut Page = anchors.try_into().map_err(|_| unavailable())?;
        if job.total_bytes != 0 {
            if !stream || q.kind != Kind::Full || job.produced >= job.total_bytes {
                return Err(unavailable());
            }

            let done = self
                .journal
                .history(&mut job.walk, index, d, m, p, |item| {
                    let Item::Parent(_, _, dict, r, u) = item else {
                        return false;
                    };
                    !selected(q.selection, r) || full::row(&mut w, &instance, dict, r, u).is_ok()
                })
                .map_err(|_| unavailable())?
                .is_some();
            let end = job.produced.checked_add(w.used).ok_or_else(unavailable)?;
            if end > job.total_bytes || (done && end != job.total_bytes) {
                return Err(unavailable());
            }
            job.produced = end;
            return Ok((w.used != 0).then_some(w.used));
        }
        if w.used == 0 && q.kind != Kind::Full {
            self.wall_log(d, p).map_err(|_| unavailable())?;
            log.copy_from_slice(p);
            self.journal.anchors(d, m, p).map_err(|_| unavailable())?;
            anchors.copy_from_slice(p);
        }
        let mut render = || -> Result<Option<bool>, fmt::Error> {
            if w.used == 0 && q.kind == Kind::Runs {
                w.write_str(r#"{"ok":true,"#)?;
                self.wall().fields(now, &mut w)?;
                write!(
                    w,
                    r#","active_id":{},"limits":{{"n_max":1000,"t_min_s":10,"t_max_s":3600000,"pause_max_s":3600000,"delay_max_s":604800}},"runs":["#,
                    id
                )?;
            } else if w.used == 0 {
                w.write_str(if q.kind == Kind::Csv {
                    CSV_HEADER
                } else if q.kind == Kind::Full {
                    full::HEADER
                } else {
                    r#"{"ok":true,"rows":["#
                })?;
            }
            let Some(sum) = self
                .journal
                .history(&mut job.walk, index, d, m, p, |item| {
                    let (i, n, r, unknown) = match item {
                        Item::Parent(i, n, dict, r, u) => {
                            if matches!(q.selection, Selection::Utc { .. }) && r[60] == 0 {
                                job.omitted += 1
                            }
                            if !selected(q.selection, r) {
                                return true;
                            }
                            if q.kind == Kind::Full {
                                return full::row(
                                    &mut full::SizedOutput(&mut w),
                                    &instance,
                                    dict,
                                    r,
                                    u,
                                )
                                .is_ok();
                            }
                            (i, n, r, u)
                        }
                        Item::Part(r) => {
                            // Review::part already validated the index and length.
                            let at = 256 + 48 * (wide(r, 100) as usize - 1);
                            let len = 48 * word(r, 108) as usize;
                            let Some(tail) = w
                                .dst
                                .get_mut(w.used..)
                                .and_then(|v| v.get_mut(at..at + len))
                            else {
                                return false;
                            };
                            tail.copy_from_slice(&r[112..112 + len]);
                            return true;
                        }
                    };
                    if q.kind == Kind::Runs {
                        return job.run.push(&mut w, r, current).is_ok();
                    }
                    let Some(time) = reviewed_time(log, anchors, r, job.origin.as_ref()) else {
                        return false;
                    };
                    if q.kind == Kind::Csv {
                        job.key = wide(r, 8);
                        job.refusal = if time.start.is_none() {
                            Some("start_utc_unproven")
                        } else if unknown {
                            Some("loss_unknown")
                        } else if wide(r, 120) == 0 {
                            Some("no_packet_bounds")
                        } else {
                            None
                        };
                        if job.refusal.is_some() {
                            return false;
                        }
                        let Some(out) = w.dst.get_mut(w.used..).and_then(|v| v.get_mut(..304))
                        else {
                            return false;
                        };
                        out[..256].copy_from_slice(r);
                        out[256..304].copy_from_slice(&r[200..248]);
                        pending = time.start.map(|v| v.0);
                        return true;
                    }
                    let range = q.range(n);
                    if !range.contains(&i) {
                        return true;
                    }
                    (i == range.start || w.write_str(",").is_ok())
                        && row(&mut w, r, unknown, time).is_ok()
                })
                .map_err(|_| fmt::Error)?
            else {
                return Ok(None);
            };
            if q.kind == Kind::Runs {
                job.run.finish(&mut w, current)?;
                return Ok(Some(true));
            }
            if job.origin.is_some() && sum.rows != 1 {
                return Err(fmt::Error);
            }
            if sum.rows == 0 && !job.known {
                return Ok(Some(false));
            }
            if q.kind == Kind::Full
                && (w.used > w.dst.len()
                    || (stream && w.used > full::HEADER.len() && w.dst.len() - w.used < 512))
            {
                // A line has at most 25 fields, 48 hex digits, bounded
                // integer widths and five finite round-trip f64 values.
                let budget = w.dst.len() / 512;
                if !stream || budget == 0 {
                    return Err(fmt::Error);
                }
                job.walk.rewind(sum.rows, budget);
                job.used = 0;
                job.total_bytes = w.used;
                job.produced = full::HEADER.len();
                w.used = job.produced;
                return Ok(Some(true));
            }
            if matches!(q.kind, Kind::Csv | Kind::Full) {
                return Ok(Some(true));
            }
            write!(
                w,
                r#"],"from_idx":{},"run":{{"id":{},"res_n":{}"#,
                q.range(sum.rows).start,
                id,
                sum.rows
            )?;
            if let Some(h) = &job.origin {
                origin(&mut w, h)?
            }
            write!(
                w,
                r#"}},"sum":{{"rows":{},"n_valid":{},"n_invalid":{},"counts":{},"live_s":{}"#,
                sum.rows,
                sum.valid,
                sum.rows - sum.valid,
                sum.total.pulses,
                sum.total.live_us / 1_000_000
            )?;
            sum.statistics.fields(&mut w)?;
            write!(
                w,
                r#","packets":{},"rate_sum":{:e},"pooled_usvh":"#,
                sum.total.packets, sum.total.rate_sum
            )?;
            if let Some(rate) = sum.statistics.pooled_rate() {
                write!(w, "{rate:e}")?
            } else {
                w.write_str("null")?
            }
            w.write_str(r#"},"live":"#)?;
            if let Some(c) = current.and_then(|s| s.progress) {
                write!(
                    w,
                    r#"{{"npk":{},"counts":{},"t_ms":{}}}"#,
                    c.packets,
                    c.pulses,
                    c.live_us / 1000
                )?;
            } else {
                w.write_str("null")?
            }
            w.write_str("}")?;
            Ok(Some(true))
        };

        match render() {
            Ok(None) => {
                if let Some(utc) = pending {
                    job.proof = Some(
                        self.journal
                            .begin_csv(utc, &mut w.dst[w.used..])
                            .ok_or_else(unavailable)?,
                    )
                }
                job.used = w.used;
                Ok(None)
            }
            Ok(Some(true)) => Ok(Some(w.used)),
            Ok(Some(false)) => Err(missing()),
            Err(_) if job.refusal.is_some() => Err(rejected()),
            Err(_) => Err(fail(503, br#"{"error":"results_unavailable"}"#)),
        }
    }
}

#[cfg(test)]
#[test]
fn format_utc_calendar_edges() {
    for (t, expected) in [
        (951782400, "2000-02-29T00:00:00Z"),
        (1700000005, "2023-11-14T22:13:25Z"),
        (4107542400i64, "2100-03-01T00:00:00Z"),
    ] {
        let mut s = std::string::String::new();
        iso(&mut s, t * 1_000_000 + 999999).unwrap();
        assert_eq!(s, expected);
    }
}

#[test]
fn clock_step_threshold_and_epoch_scope() {
    use crate::wall_page::{append, Change};
    let mut r = [0; 256];
    for (k, v) in [(24, 2u64), (88, 1_000_000), (96, 20_000_000)] {
        r[k..k + 8].copy_from_slice(&v.to_le_bytes());
    }
    let mut p = [0; 4096];
    let mut link = [0; 10];
    let c = Change {
        boot: 1,
        mono: 0,
        utc: 1_700_000_000_000_000,
        revision: 1,
        source: 3,
    };
    assert!(append(&mut p, &mut link, [1; 24], 1, c));
    assert!(timing(&p, &r).start.is_none());
    let c = Change { boot: 2, ..c };
    assert!(append(&mut p, &mut link, [1; 24], 2, c));
    for (n, shift, jump) in [(2, 5, false), (3, 6, true), (4, 0, true)] {
        let mono = n * 1_000_000;
        assert!(append(
            &mut p,
            &mut link,
            [1; 24],
            n + 1,
            Change {
                mono,
                utc: c.utc + mono as i64 + shift * 1_000_000,
                revision: n,
                ..c
            }
        ));
        assert_eq!(timing(&p, &r).jump, Some(jump));
    }
}
