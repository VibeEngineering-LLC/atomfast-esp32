//! Local operation 86. Use the private response area for the snapshot;
//! the transport must retain exclusive ownership until completion.
#[path = "preview_fields.rs"]
mod fields;
use super::*;
use crate::wall_page::{dropped, rows};
use crate::{
    discovery::Scanner,
    http::{Access, Writer},
    radio_task::Driver,
    runtime::Running,
};
use atomfast_core::{
    raw,
    replay::{Error, Pass, Preview, Slice},
};
use core::fmt::Write;

/// Only the current boot is eligible for local replay. Retain the newest
/// eight rejected timestamps, conservatively taint the older prefix after
/// eviction, or up to a queue barrier whose first lost offset is unknown.
#[derive(Default)]
pub(super) struct Faults {
    times: [u64; 8],
    len: usize,
    uncertain_through: Option<u64>,
}
impl Faults {
    pub(super) fn mark(&mut self, at: u64, backlog: bool) {
        if backlog || self.len == self.times.len() {
            let old = if backlog { at } else { self.times[0] };
            self.uncertain_through = Some(self.uncertain_through.map_or(old, |x| x.max(old)));
            if backlog {
                return;
            }
            self.times.rotate_left(1);
            self.len -= 1;
        }
        self.times[self.len] = at;
        self.len += 1;
    }
    fn affects(&self, start: u64, end: u64) -> bool {
        self.uncertain_through.is_some_and(|t| start <= t)
            || self.times[..self.len]
                .iter()
                .any(|t| (start..end).contains(t))
    }
}
fn follow(
    seen: u64,
    end_us: u64,
    to: i64,
    last: Option<(u64, u64, raw::Timestamp)>,
) -> Result<u64, Error> {
    let Some((seq, mono, stamp)) = last else {
        return Ok(seen);
    };
    if seq == seen {
        return Ok(seen);
    }
    let utc = match stamp {
        raw::Timestamp::Browser(t) | raw::Timestamp::Ntp(t) => t,
        _ => return Err(Error::Changed),
    };
    if seen.checked_add(1) != Some(seq) || mono < end_us || utc < to {
        return Err(Error::Changed);
    }
    Ok(seq)
}
fn range(path: &str) -> Result<(i64, i64), Error> {
    let mut pair = [None; 2];
    for item in path
        .strip_prefix("/api/meas/journal?")
        .ok_or(Error::BadRange)?
        .split('&')
    {
        let (key, n) = item.split_once('=').ok_or(Error::BadRange)?;
        let k = match key {
            "from" => 0,
            "to" => 1,
            _ => return Err(Error::BadRange),
        };
        if pair[k].is_some() || !n.bytes().all(|b| b.is_ascii_digit()) {
            return Err(Error::BadRange);
        }
        pair[k] = Some(n.parse::<i64>().map_err(|_| Error::BadRange)?);
    }
    match pair {
        [Some(a), Some(b)] if a < b && b.checked_mul(1_000_000).is_some() => Ok((a, b)),
        _ => Err(Error::BadRange),
    }
}
fn resolve(log: &Page, boot: u64, now: u64, from: i64, to: i64) -> Result<(u64, u64, u64), Error> {
    let mut end = now;
    let mut found = None;
    if dropped(log) != 0 {
        return Err(Error::Ambiguous);
    }
    for c in rows(log).rev().take_while(|c| c.boot == boot) {
        let until = c
            .utc
            .checked_add(
                i64::try_from(end.checked_sub(c.mono).ok_or(Error::Ambiguous)?)
                    .map_err(|_| Error::Ambiguous)?,
            )
            .ok_or(Error::Ambiguous)?;
        if end > c.mono && from < until && to > c.utc {
            if found.is_some() || from < c.utc || to > until {
                return Err(Error::Ambiguous);
            }
            found = Some((
                c.mono + from.abs_diff(c.utc),
                c.mono + to.abs_diff(c.utc),
                c.revision,
            ));
        }
        end = c.mono;
    }
    found.ok_or(Error::NoData)
}

// Local raw sequence numbers are dense on append. Index by the remainder
// only while the whole selected span fits; collisions never replace a row.
// Zero denotes absence. Every nonzero address is checked on the second read.
#[derive(Default)]
pub(super) struct Positions {
    pub(super) first: u64,
    pub(super) last: u64,
    pub(super) count: u64,
}
impl Positions {
    pub(super) fn insert(
        &mut self,
        table: &mut [[u8; 3]],
        seq: u64,
        slot: usize,
    ) -> Result<(), Error> {
        if seq == 0 || slot >= crate::afm_store::status::SLOTS {
            return Err(Error::Corrupt);
        }
        let first = if self.count == 0 {
            seq
        } else {
            self.first.min(seq)
        };
        let last = self.last.max(seq);
        if last - first >= table.len() as u64 {
            return Err(Error::Capacity);
        }
        let key = (seq % table.len() as u64) as usize;
        if table[key] != [0; 3] {
            return Err(Error::Changed);
        }
        table[key].copy_from_slice(&((slot + 1) as u32).to_le_bytes()[..3]);
        self.first = first;
        self.last = last;
        self.count += 1;
        Ok(())
    }
    pub(super) fn at(&self, table: &[[u8; 3]], seq: u64) -> Option<usize> {
        let [a, b, c] = table[(seq % table.len() as u64) as usize];
        (u32::from_le_bytes([a, b, c, 0]) as usize).checked_sub(1)
    }
}
struct Name {
    bytes: [u8; 34],
    length: usize,
}
impl Name {
    fn text(&self) -> Result<&str, Error> {
        let data = self.bytes.get(..self.length).ok_or(Error::Capacity)?;
        core::str::from_utf8(data).map_err(|_| Error::BadRange)
    }
}
impl<'de> serde::Deserialize<'de> for Name {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct ReadName;
        impl<'de> serde::de::Visitor<'de> for ReadName {
            type Value = Name;
            fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str("a measurement name")
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Name, E> {
                if v.as_bytes().contains(&0) {
                    return Err(E::custom("invalid name"));
                }
                let mut bytes = [0; 34];
                if let Some(dst) = bytes.get_mut(..v.len()) {
                    dst.copy_from_slice(v.as_bytes())
                }
                Ok(Name {
                    bytes,
                    length: v.len(),
                })
            }
        }
        d.deserialize_str(ReadName)
    }
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Save<'a> {
    command_id: u64,
    from: i64,
    to: i64,
    name: Name,
    token: &'a str,
}
impl Save<'_> {
    fn token_bytes(&self) -> Result<[u8; 32], Error> {
        if self.command_id == 0
            || self.from < 0
            || self.to <= self.from
            || self.to.checked_mul(1_000_000).is_none()
            || self.token.len() != 64
            || !self
                .token
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err(Error::BadRange);
        }
        if self.name.length > 34 {
            return Err(Error::Capacity);
        }
        Ok(core::array::from_fn(|i| {
            u8::from_str_radix(&self.token[i * 2..i * 2 + 2], 16).unwrap()
        }))
    }
}
pub struct Job {
    request: Option<[u8; 32]>,
    ntp: bool,
    origin: Option<crate::catalog::Source>,
    slice: Slice,
    through: u64,
    seen: u64,
    ingress_uncertain: bool,
    pages: u16,
    next: u16,
    positions: Positions,
    cursor: u64,
    size: usize,
    pass: Option<Pass>,
    source: Option<(u32, crate::catalog::Source)>,
}
impl<F: Flash> Journal<'_, F> {
    fn scan(
        &mut self,
        j: &mut Job,
        p: &mut Page,
        buf: &mut [u8],
    ) -> Result<Option<Preview>, Error> {
        if !self.settled()
            || self.prefix_generation != j.slice.generation
            || self.instance() != j.slice.instance
            || self.boot() != j.slice.boot
            || self.store.count() < j.pages
            || self.faults.affects(j.slice.start_us, j.slice.end_us) != j.ingress_uncertain
        {
            return Err(Error::Changed);
        }
        // Only append-only progress beyond both right edges is harmless.
        // The frozen page/sequence bounds never move with the writer.
        j.seen = follow(
            j.seen,
            j.slice.end_us,
            j.slice.to * 1_000_000,
            self.last_append,
        )?;
        if buf.len() != j.size {
            return Err(Error::Capacity);
        }
        let table = buf.as_chunks_mut::<3>().0;
        const S: usize = atomfast_core::afm::SLOTS;
        if j.pass.is_none() {
            for _ in 0..8 {
                if j.next == j.pages {
                    break;
                }
                let page = j.next;
                self.store.read_page(page, p).map_err(|_| Error::Corrupt)?;
                j.next += 1;
                for (i, b) in p[64..].as_chunks::<192>().0.iter().enumerate() {
                    if b[24] != 1 || b[..24] != j.slice.instance {
                        continue;
                    }
                    let r = raw::decode(b).map_err(|_| Error::Corrupt)?;
                    if r.meta.seq > j.through || !j.slice.includes(&r)? {
                        continue;
                    }
                    if r.meta.version != 1 || matches!(r.meta.timestamp, raw::Timestamp::Derived(_))
                    {
                        return Err(Error::Ambiguous);
                    }
                    j.positions
                        .insert(table, r.meta.seq, page as usize * S + i)?;
                }
            }
            if j.next < j.pages {
                return Ok(None);
            }
            j.pass = Some(Pass::new(j.slice, j.positions.count)?);
            j.cursor = j.positions.first;
            return Ok(None);
        }
        let mut cached = None;
        let mut left = 16;
        for _ in 0..512 {
            let seq = j.cursor;
            if let Some(slot) = j.positions.at(table, seq) {
                let page = slot / S;
                if page >= j.pages as usize {
                    return Err(Error::Changed);
                }
                if cached != Some(page) {
                    self.store
                        .read_page(page as u16, p)
                        .map_err(|_| Error::Corrupt)?;
                    cached = Some(page);
                }
                let b = p[64..].as_chunks::<192>().0[slot % S];
                let r = raw::decode(&b).map_err(|_| Error::Corrupt)?;
                let idx = r.meta.dictionary_index;
                if j.source.map(|v| v.0) != Some(idx) {
                    j.source = Some((idx, self.store.source(idx, p).map_err(|_| Error::Corrupt)?));
                    cached = None;
                }
                let src = j.source.unwrap().1;
                if src.device != j.slice.device
                    || src.config_revision != r.meta.config_revision
                    || src.source_id != j.slice.source
                    || r.meta.seq != seq
                    || r.meta.version != 1
                    || matches!(r.meta.timestamp, raw::Timestamp::Derived(_))
                    || !j.pass.as_mut().unwrap().push(&b)?
                {
                    return Err(Error::Changed);
                }
                if j.origin.is_some_and(|prev| prev != src) {
                    return Err(Error::Ambiguous);
                }
                j.origin = Some(src);
                left -= 1;
            }
            if seq == j.positions.last {
                return j
                    .pass
                    .take()
                    .unwrap()
                    .finish_with_ingress(j.ingress_uncertain)
                    .map(Some);
            }
            j.cursor += 1;
            if left == 0 {
                break;
            }
        }
        Ok(None)
    }
}
impl<D: Driver, S: Scanner, F: Flash> Running<'_, D, S, F> {
    pub fn journal_step(
        &mut self,
        now: u64,
        job: &mut Option<Job>,
        path: &str,
        body: &[u8],
        access: Access,
        d: &mut Descriptor,
        p: &mut Page,
        buf: &mut [u8],
    ) -> Option<(u16, usize)> {
        self.journal_operation(now, job, path, body, access, d, None, p, buf)
    }
    pub fn journal_save_step(
        &mut self,
        now: u64,
        job: &mut Option<Job>,
        body: &[u8],
        access: Access,
        d: &mut Descriptor,
        m: &mut Page,
        p: &mut Page,
        buf: &mut [u8],
    ) -> Option<(u16, usize)> {
        self.journal_operation(
            now,
            job,
            "/api/meas/journal-save",
            body,
            access,
            d,
            Some(m),
            p,
            buf,
        )
    }
    fn journal_operation(
        &mut self,
        now: u64,
        job: &mut Option<Job>,
        path: &str,
        body: &[u8],
        access: Access,
        d: &mut Descriptor,
        mut map: Option<&mut Page>,
        p: &mut Page,
        buf: &mut [u8],
    ) -> Option<(u16, usize)> {
        let saving = map.is_some();
        let mut busy = false;
        let mut result = || {
            let save = if let Some(m) = map.as_deref_mut() {
                if body.len() > 512 || body.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{')
                {
                    return Err(Error::BadRange);
                }
                let c: Save<'_> = serde_json::from_slice(body).map_err(|_| Error::BadRange)?;
                let token = c.token_bytes()?;
                let request = atomfast_core::replay::command_digest(
                    c.command_id,
                    c.from,
                    c.to,
                    c.name.text()?,
                    &token,
                );
                if buf.len() < 64 {
                    return Err(Error::Capacity);
                }
                if !self.journal.settled() {
                    return Err(Error::Corrupt);
                }
                if job.is_none() {
                    if let Some(saved) = self
                        .journal
                        .store
                        .history_receipt(c.command_id, d, m, p)
                        .map_err(|_| Error::Corrupt)?
                    {
                        if saved.request != request
                            || saved.plan.from != c.from
                            || saved.plan.to != c.to
                            || saved.plan.name() != Some(c.name.text()?)
                        {
                            return Err(Error::Changed);
                        }
                        return saved_reply(saved.plan.series, buf).map(Some);
                    }
                }
                if self.measuring() {
                    busy = true;
                    return Err(Error::Changed);
                }
                Some((c, token, request))
            } else {
                if !body.is_empty() {
                    return Err(Error::BadRange);
                }
                None
            };
            let (from, to) = if let Some((c, _, _)) = &save {
                (c.from, c.to)
            } else {
                range(path)?
            };
            let request = save.as_ref().map(|v| v.2);
            let active = self.active().ok_or(Error::NoData)?;
            let device = active.selection.device.ok_or(Error::NoData)?;
            if active.peer.map(crate::gatt::Peer::device) != Some(device) {
                return Err(Error::Ambiguous);
            }
            if job.is_none() {
                self.wall_log(d, p).map_err(|_| Error::Corrupt)?;
                let through =
                    registration::last(d, self.journal.instance(), 1).ok_or(Error::Corrupt)?;
                let (start_us, end_us, clock_revision) =
                    resolve(p, self.boot(), now, from * 1_000_000, to * 1_000_000)?;
                let ntp = rows(p)
                    .find(|c| c.boot == self.boot() && c.revision == clock_revision)
                    .ok_or(Error::Ambiguous)?
                    .source
                    == 3;
                let source = self
                    .journal
                    .instrument(device, active.generation, p)
                    .map_err(|_| Error::Corrupt)?
                    .0;
                let slice = Slice {
                    instance: self.journal.instance(),
                    stream: 1,
                    device,
                    source,
                    boot: self.boot(),
                    generation: self.journal.prefix_generation,
                    clock_revision,
                    from,
                    to,
                    start_us,
                    end_us,
                };
                buf.fill(0);
                *job = Some(Job {
                    request,
                    ntp,
                    origin: None,
                    through,
                    seen: through,
                    ingress_uncertain: self.journal.faults.affects(start_us, end_us),
                    pages: self.journal.store.count(),
                    source: None,
                    slice,
                    next: 0,
                    positions: Positions::default(),
                    cursor: 0,
                    size: buf.len(),
                    pass: None,
                });
            }
            let j = job.as_mut().unwrap();
            if j.request != request
                || (from, to, device) != (j.slice.from, j.slice.to, j.slice.device)
            {
                return Err(Error::Changed);
            }
            let Some(v) = self.journal.scan(j, p, buf)? else {
                return Ok(None);
            };
            if let Some((cmd, token, request)) = save {
                let m = map.as_deref_mut().ok_or(Error::Corrupt)?;
                v.verify(&token)?;
                let src = j.origin.ok_or(Error::Corrupt)?;
                let dict = src.dictionary_revision;
                let (id, plan, _, _) = self
                    .journal
                    .new_series(dict, j.slice.schedule()?, d, m, p)
                    .map_err(storage_error)?;
                if registration::last(d, j.slice.instance, 1) != Some(j.seen) {
                    return Err(Error::Changed);
                }
                let history = v.plan(&token, plan.id, plan.revision, id, cmd.name.text()?)?;
                let receipt = crate::afm_store::measure_store::HistoryReceipt {
                    plan: history,
                    command: cmd.command_id,
                    request,
                };
                let input = crate::afm_store::measure_store::Measurement {
                    series: id,
                    config: src.config_revision,
                    dictionary: dict,
                    plan,
                    attempt: v.attempt(),
                    segments: core::slice::from_ref(v.segment()),
                };
                let time = if j.ntp {
                    raw::Timestamp::Ntp(to * 1_000_000)
                } else {
                    raw::Timestamp::Browser(to * 1_000_000)
                };
                self.journal
                    .directory
                    .append_history(&mut self.journal.store, input, receipt, time, d, m, p)
                    .map_err(storage_error)?;
                saved_reply(id, buf).map(Some)
            } else {
                render(&v, j, buf).map(Some).map_err(|_| Error::Capacity)
            }
        };
        let (status, msg) = if !access.authorized {
            (401, "unauthorized")
        } else if saving && !access.command.csrf_verified {
            (403, "csrf")
        } else {
            match result() {
                Ok(None) => return None,
                Ok(Some(n)) => {
                    *job = None;
                    return Some((200, n));
                }
                Err(_) if busy => (409, "busy"),
                Err(Error::BadRange) => (400, "bad_range"),
                Err(Error::NoData) => (409, "no_data"),
                Err(Error::Ambiguous) => (409, "ambiguous"),
                Err(Error::Changed) => (409, "changed"),
                Err(Error::Capacity) => (503, "capacity"),
                Err(Error::Corrupt) => (503, "journal"),
            }
        };
        *job = None;
        let mut w = Writer { dst: buf, used: 0 };
        if write!(w, r#"{{"ok":false,"err":"{}"}}"#, msg).is_err() {
            return Some((503, 0));
        }
        Some((status, w.used))
    }
}
fn storage_error<E>(e: crate::afm_store::Error<E>) -> Error {
    match e {
        crate::afm_store::Error::Exhausted => Error::Capacity,
        crate::afm_store::Error::Conflict => Error::Changed,
        _ => Error::Corrupt,
    }
}
fn saved_reply(id: u64, buf: &mut [u8]) -> Result<usize, Error> {
    let mut w = Writer { dst: buf, used: 0 };
    write!(w, r#"{{"ok":true,"id":{}}}"#, id).map_err(|_| Error::Capacity)?;
    Ok(w.used)
}
fn render(v: &Preview, j: &Job, buf: &mut [u8]) -> Result<usize, core::fmt::Error> {
    let mut w = Writer { dst: buf, used: 0 };
    let s = j.slice;
    write!(
        w,
        r#"{{"ok":true,"from":{},"to":{},"gaps":{},"unknown":{},"ingress_uncertain":{},"res":"#,
        s.from,
        s.to,
        v.gaps(),
        v.attempt().unknown,
        j.ingress_uncertain
    )?;
    fields::result(
        &mut w,
        v.attempt(),
        s.from,
        j.positions.first,
        j.positions.last,
    )?;
    w.write_str(r#","input_versions_sha256":""#)?;
    for b in v.versions() {
        write!(w, "{b:02x}")?
    }
    w.write_str(r#"","token":""#)?;
    for b in v.token() {
        write!(w, "{b:02x}")?
    }
    w.write_str("\"}")?;
    Ok(w.used)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn address_table_full_local_capacity_and_sparse_spans() {
        let mut raw = std::vec![0u8;640*1024];
        let table = raw.as_chunks_mut::<3>().0;
        let mut index = Positions::default();
        let n = crate::afm_store::status::SLOTS;
        for i in (0..n).rev() {
            index.insert(table, u64::MAX - i as u64, i).unwrap();
        }
        for i in 0..n {
            assert_eq!(index.at(table, u64::MAX - i as u64), Some(i));
        }
        let limit = u64::MAX - table.len() as u64;
        assert_eq!(index.insert(table, limit, 0), Err(Error::Capacity));
        assert_eq!(index.insert(table, u64::MAX, 1), Err(Error::Changed));
        assert_eq!(index.at(table, u64::MAX), Some(0));
        assert_eq!(index.at(table, limit + 1), None);
        assert_eq!(index.count, n as u64);
    }

    #[test]
    fn only_a_contiguous_append_after_both_boundaries_is_safe() {
        let after = raw::Timestamp::Browser(104_000_000);
        assert_eq!(follow(7, 4, 104_000_000, Some((8, 4, after))), Ok(8));
        for last in [
            (9, 5, after),
            (8, 3, after),
            (8, 4, raw::Timestamp::Browser(103_999_999)),
            (8, 4, raw::Timestamp::Unknown),
        ] {
            assert_eq!(follow(7, 4, 104_000_000, Some(last)), Err(Error::Changed))
        }
    }
    #[test]
    fn faults_cannot_be_silently_evicted_or_moved_past_end() {
        let mut faults = Faults::default();
        faults.mark(10, false);
        assert!(!faults.affects(1, 10));
        assert!(faults.affects(10, 11));
        for t in 21..=28 {
            faults.mark(t, false)
        }
        assert!(faults.affects(10, 11));
        assert!(!faults.affects(11, 21));
        faults.mark(30, true);
        assert!(faults.affects(11, 21));
        assert!(!faults.affects(31, 33));
    }
}
