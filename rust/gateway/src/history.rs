//! Interactive F1 raw history. Scratch belongs to the HTTP owner, never to the writer.
#[cfg(test)]
mod tests {
    use super::*;
    use std::format;
    const I: [u8; 24] = [0xab; 24];
    #[test]
    fn sixty_five_keys_append_repeat_and_revision() {
        let mut h = History::default();
        let mut page = [[0; SIZE]; N];
        let cursor = format!("1.2.{}", "ab".repeat(24));
        let follow = format!("/api/v1/history?kind=1&root=42&before={cursor}");
        let start = "/api/v1/history?kind=1&root=0&before=0";
        for (path, root, expected) in [
            (start, 42, 64),
            (&follow, 43, 1),
            (&follow, 43, 1),
            (start, 43, 64),
        ] {
            h.begin(path, 7, root, 40, root + 23, 1, 100).unwrap();
            page.fill([0; SIZE]);
            let mut order = rank_order();
            for n in 1..=root + 23 {
                let key = Key {
                    seq: (n - 1).max(1),
                    stream: if n == 1 { 1 } else { 2 },
                    instance: I,
                };
                if n <= h.high {
                    h.group(&mut page, &mut order, key);
                }
            }
            materialize(&mut page, &mut order, h.len);
            assert_eq!(h.len, expected);
            if expected == 64 {
                assert!(h.more);
                assert_eq!(key(&page[0]).seq, root + 22);
                if root == 42 {
                    assert_eq!(key(&page[63]), parse_key(&cursor).unwrap());
                }
            } else {
                assert!(!h.more);
                assert_eq!(
                    key(&page[0]),
                    Key {
                        seq: 1,
                        stream: 1,
                        instance: I
                    }
                );
            }
            h.abandon();
        }
        let changed = follow.replace("root=42", "root=43");
        assert_eq!(h.begin(&changed, 7, 44, 44, 66, 1, 200), Err(409));
        assert_eq!(h.begin(&changed, 8, 43, 40, 66, 1, 101), Err(409));
        assert_eq!(h.begin(&changed, 7, 43, 40, 66, 1, 180_000_100), Err(409));
        assert_eq!(
            h.begin(&follow[..follow.len() - 1], 7, 44, 44, 66, 1, 200),
            Err(400)
        );
    }
}
// Five pages per turn did not improve elapsed time on the W30 bench.
const SCAN_PAGES: usize = 8;
#[path = "history_start.rs"]
mod history_start;
#[path = "history_cursor.rs"]
mod history_cursor;

#[path = "history_extend.rs"]
mod history_extend;

// Created only by the mandatory boot scan. A checked full adjacent page
// may extend the prefix on commit, without advancing an active HTTP cursor.
#[derive(Clone, Copy)]
pub(crate) struct VerifiedHead {
    pub(crate) sealed: u16,
    page: u16,
    marker_page: u16,
    first: u64,
    last: u64,
    max_order: u64,
}
const _: () = assert!(core::mem::size_of::<VerifiedHead>() <= 32);
impl VerifiedHead {
    pub(super) fn empty(sealed: u16) -> Self {
        Self { sealed, page: 0, marker_page: 0, first: 0, last: 0, max_order: 0 }
    }
    // The caller has already checked stream 1, local instance and seq=1..n.
    // At the first key of each group of 128, keep the previous group's
    // start page. Its 128 keys plus this one are all inside the sealed area.
    pub(super) fn observe(&mut self, id: u16, seq: u64, version: u32, order: u64) {
        if id >= self.sealed { return; }
        if version != 1 || order == 0 {
            self.sealed = 0;
            return;
        }
        if seq % 128 == 1 {
            self.page = self.marker_page;
            self.first = history_extend::previous(seq);
            self.marker_page = id;
        }
        self.last = seq;
        self.max_order = self.max_order.max(order);
    }
    // Input is the very page already validated by Store::read_page.
    // Publish only after checking every slot. Other AFM kinds contribute
    // neither history keys nor sequence numbers. A hole keeps the page open.
    pub(super) fn completed(&mut self, id: u16, count: u16, page: &Page, instance: [u8;24], boot: u64) {
        let Some(limit) = history_extend::extend(self.sealed,id,count) else { return };
        let rows = page[64..].as_chunks::<192>().0;
        if rows.iter().any(|slot| slot[24] == 0) { return; }
        let mut next = *self;
        next.sealed = limit;
        for slot in rows {
            match slot[24] {
                2 | 3 => continue,
                1 => (),
                _ => return,
            }
            let Ok(row) = raw::decode(slot) else { return };
            let m = row.meta;
            if m.instance != instance || m.stream != 1 || m.boot > boot || row.sample().is_none()
                || !history_extend::follows(next.last, m.seq, m.version, m.registration_order)
            {
                return;
            }
            next.observe(id,m.seq,m.version,m.registration_order);
        }
        *self = next;
    }
    fn start(&self, h: &History) -> u16 {
        let before = h.before.map_or(0, |k| k.seq);
        // Preserve the measured page boundary for recent requests. For
        // older cursors use only the lower bound implied by slot capacity.
        let (page, first) = if before != 0 && before.saturating_sub(self.first) <= 64 {
            history_cursor::candidate(before, self.last)
        } else {
            (self.page, self.first)
        };
        history_start::start(page, self.sealed, h.pages, first, self.last,
            before, self.max_order, h.high, h.after.is_some())
    }
}
const N: usize = 64;
const SIZE: usize = 196;
type Group = [u8; SIZE];
type Order = [u8; N];

#[path = "history_order.rs"]
mod history_order;

fn rank_order() -> Order {
    core::array::from_fn(|rank| rank as u8)
}

// Each cycle maps destination rank to physical slot. Each swap places one
// group; the last is already in place. Leave the restored order as identity.
fn materialize(groups: &mut [Group], order: &mut Order, len: usize) {
    for start in 0..len {
        let mut dst = start;
        while usize::from(order[dst]) != start {
            let src = usize::from(order[dst]);
            groups.swap(dst, src);
            order[dst] = dst as u8;
            dst = src;
        }
        order[dst] = dst as u8;
    }
}

// Check a resumed permutation before indexing the physical group array.
fn active_order(order: &Order, len: usize) -> bool {
    let mut seen = 0u64;
    for &slot in &order[..len] {
        if usize::from(slot) >= len || seen & (1u64 << slot) != 0 {
            return false;
        }
        seen |= 1u64 << slot;
    }
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    seq: u64,
    stream: u32,
    instance: [u8; 24],
}
fn key(g: &Group) -> Key {
    Key {
        seq: u64::from_le_bytes(g[40..48].try_into().unwrap()),
        stream: u32::from_le_bytes(g[32..36].try_into().unwrap()),
        instance: g[..24].try_into().unwrap(),
    }
}
fn decimal(s: &str) -> Option<u64> {
    if s.len() > 20 || s.starts_with('0') && s != "0" || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}
fn parse_key(s: &str) -> Option<Key> {
    let (seq, rest) = s.split_once('.')?;
    let (stream, id) = rest.split_once('.')?;
    let seq = decimal(seq)?;
    let stream = u32::try_from(decimal(stream)?).ok()?;
    if seq == 0
        || stream == 0
        || id.len() != 48
        || !id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return None;
    }
    let mut instance = [0; 24];
    for (i, b) in instance.iter_mut().enumerate() {
        *b = u8::from_str_radix(&id[i * 2..i * 2 + 2], 16).ok()?
    }
    Some(Key {
        seq,
        stream,
        instance,
    })
}
#[derive(Default)]
pub struct History {
    root: u64,
    boot: u64,
    prefix: u64,
    high: u64,
    last: u64,
    before: Option<Key>,
    pages: u16,
    next: u16,
    skipped: u16,
    ring_reads: u8,
    after: Option<u32>,
    block: usize,
    len: usize,
    more: bool,
    reading: bool,
    incomplete: bool,
}
const _: () = assert!(core::mem::size_of::<History>() <= 128);
impl History {
    #[cfg(any(test, target_os = "espidf"))]
    pub(crate) fn pages_read(&self) -> u16 {
        if self.ring_reads!=0 { u16::from(self.ring_reads) } else { self.next.saturating_sub(self.skipped) }
    }
    pub(crate) fn pending(&self) -> bool {
        self.reading
    }
    pub fn abandon(&mut self) {
        self.reading = false;
    }
    #[allow(clippy::too_many_arguments)]
    fn begin(
        &mut self,
        path: &str,
        boot: u64,
        generation: u64,
        prefix: u64,
        high: u64,
        pages: u16,
        now: u64,
    ) -> Result<(), u16> {
        let path = path.strip_prefix("/api/v1/history").ok_or(400u16)?;
        let (path, versions) = path
            .strip_prefix("/versions")
            .map_or((path, false), |p| (p, true));
        let (kind, query) = path
            .strip_prefix("?kind=")
            .and_then(|v| v.split_once("&root="))
            .ok_or(400u16)?;
        let (root, before, after) = if versions {
            let (r, rest) = query.split_once("&key=").ok_or(400u16)?;
            let (k, a) = rest.split_once("&after=").ok_or(400u16)?;
            let a = decimal(a)
                .and_then(|v| u32::try_from(v).ok())
                .ok_or(400u16)?;
            if r == "0" {
                return Err(400);
            }
            (r, k, Some(a))
        } else {
            let (r, b) = query.split_once("&before=").ok_or(400u16)?;
            (r, b, None)
        };
        let root = decimal(root).ok_or(400u16)?;
        let before = if root == 0 && before == "0" {
            None
        } else if root != 0 {
            Some(parse_key(before).ok_or(400u16)?)
        } else {
            return Err(400);
        };
        if kind != "1" {
            return Err(if kind == "2" { 503 } else { 400 });
        }
        if root == 0 {
            self.root = generation;
            self.boot = boot;
            self.high = high;
            self.prefix = prefix;
            self.pages = pages;
        } else if root != self.root
            || boot != self.boot
            || prefix != self.prefix
            || now.saturating_sub(self.last) >= 180_000_000
        {
            return Err(409);
        }
        self.after = after;
        self.before = before;
        self.next = 0;
        self.skipped = 0;
        self.ring_reads = 0;
        self.len = 0;
        self.more = false;
        self.incomplete = false;
        self.block = 0;
        self.last = now;
        self.reading = true;
        Ok(())
    }
    fn claim<'a>(&mut self, groups: &'a mut [Group], order: &mut Order, k: Key) -> Option<(&'a mut Group, bool)> {
        if self
            .before
            .is_some_and(|v| if self.after.is_some() { k != v } else { k >= v })
        {
            return None;
        }
        let active = &order[..self.len];
        let i = if active.first().is_some_and(|&slot| k > key(&groups[usize::from(slot)])) {
            0
        } else if self.len == N && k < key(&groups[usize::from(active[N - 1])]) {
            // Strict inequality: equal keys still need revision and loss checks.
            self.more = true;
            return None;
        } else {
            match active.binary_search_by(|&slot| k.cmp(&key(&groups[usize::from(slot)]))) {
                Ok(i) => return Some((&mut groups[usize::from(active[i])], false)),
                Err(i) => i,
            }
        };
        if self.len == N {
            self.more = true;
            if i == N {
                return None;
            }
        } else {
            order[self.len] = self.len as u8;
            self.len += 1;
        }
        let slot = history_order::promote(order, i, self.len - 1);
        Some((&mut groups[usize::from(slot)], true))
    }
    fn group<'a>(&mut self, groups: &'a mut [Group], order: &mut Order, k: Key) -> Option<&'a mut Group> {
        let (g, fresh) = self.claim(groups, order, k)?;
        if !fresh { return Some(g); }
        g.fill(0);
        g[..24].copy_from_slice(&k.instance);
        g[32..36].copy_from_slice(&k.stream.to_le_bytes());
        g[40..48].copy_from_slice(&k.seq.to_le_bytes());
        Some(g)
    }
}
#[cfg(test)]
#[test]
fn raw_pages_roundtrip() {
    use std::{borrow::ToOwned, format, string::ToString, vec};
    let mut h = History::default();
    let mut page = [[0; SIZE]; N];
    let mut out = vec![0; 80 * 1024 - N * SIZE - DESCRIPTOR];
    let start = "/api/v1/history?kind=1&root=0&before=0";
    let mut path = start.to_owned();
    for (idx, (root, expected)) in [(42, 64), (43, 1), (43, 1), (43, 64)]
        .into_iter()
        .enumerate()
    {
        let first = path == start;
        h.begin(&path, 7, root, 40, root + 23, 1, 100).unwrap();
        page.fill([0; SIZE]);
        let mut order = rank_order();
        for n in 1..=root + 23 {
            let mut b = [0; 192];
            b[..24].fill(0xab);
            b[24] = 1;
            b[28] = 1;
            b[32] = if n == 1 { 1 } else { 2 };
            b[36] = 1;
            b[40] = (n - 1).max(1) as u8;
            b[48] = n as u8;
            b[56] = 1;
            b[93] = 1;
            b[94] = 64;
            b[120] = b[32];
            h.insert(&mut page, &mut order, &b).unwrap();
        }
        materialize(&mut page, &mut order, h.len);
        let n = h.json(&page, &mut out).unwrap();
        let data: serde_json::Value = serde_json::from_slice(&out[..n]).unwrap();
        let rows = data["rows"].as_array().unwrap();
        assert_eq!(rows.len(), expected);
        assert_eq!(rows[0]["stream"], if first { "2" } else { "1" });
        if first {
            assert_eq!(rows[0]["seq"], (root + 22).to_string());
            if root == 42 {
                assert_eq!(data["next"], format!("1.2.{}", "ab".repeat(24)));
                path = format!(
                    "/api/v1/history?kind=1&root=42&before={}",
                    data["next"].as_str().unwrap()
                );
            }
        } else {
            assert!(data["next"].is_null());
            if idx == 2 {
                path = start.to_owned();
            }
        }
        h.abandon();
    }
}
use crate::http::Writer;
use atomfast_core::raw::{self, Timestamp};
use core::fmt::{self, Write};
fn hex(w: &mut Writer<'_>, bytes: &[u8]) -> fmt::Result {
    const DIGITS: &[u8] = b"0123456789abcdef";
    for &b in bytes {
        w.write_char(DIGITS[(b >> 4) as usize] as char)?;
        w.write_char(DIGITS[(b & 15) as usize] as char)?;
    }
    Ok(())
}
fn identity(w: &mut Writer<'_>, k: Key) -> fmt::Result {
    w.write_str(r#"{"instance":""#)?;
    hex(w, &k.instance)?;
    write!(w, r#"","stream":"{}""#, k.stream)
}
fn row(w: &mut Writer<'_>, g: &Group) -> fmt::Result {
    let r = raw::decode(&g[..192]).map_err(|_| fmt::Error)?;
    let m = r.meta;
    let sample = r.sample().ok_or(fmt::Error)?;
    let (quality, utc) = match m.timestamp {
        Timestamp::Unknown => ("unknown", None),
        Timestamp::Derived(t) => ("derived", Some(t)),
        Timestamp::Ntp(t) => ("ntp", Some(t)),
        Timestamp::Rtc(t) => ("rtc", Some(t)),
        Timestamp::Browser(t) => ("browser", Some(t)),
    };
    identity(w, key(g))?;
    write!(
        w,
        r#","kind":1,"seq":"{}","revision":{},"source":"{}","boot":"{}","session":"{}","order":"{}","mono_us":"{}","time_quality":"{}","utc_us":"#,
        m.seq, m.version, m.source_id, m.boot, m.session, m.registration_order, r.mono_us, quality
    )?;
    if let Some(t) = utc {
        write!(w, r#""{t}""#)?
    } else {
        w.write_str("null")?
    }
    write!(
        w,
        r#","dose_msv":{},"rate_usvh":{},"pulses_2s":{},"cps":{},"temp_c":{},"flags":{},"battery_pct":"#,
        sample.dose_msv,
        sample.rate_usvh,
        sample.pulses_2s,
        sample.cps,
        sample.temp_c,
        sample.flags
    )?;
    if let Some(b) = sample.battery_pct {
        write!(w, "{b}")?
    } else {
        w.write_str("null")?
    }
    w.write_str(r#","slot":""#)?;
    hex(w, &g[..192])?;
    w.write_str(r#""}"#)
}
impl History {
    // AFM raw stores the original (1) and at most one clock refinement (2).
    // Scratch bytes 192/193 are present/evicted revision masks, 194/195 hold F1ER reasons.
    fn insert(&mut self, groups: &mut [Group], order: &mut Order, slot: &[u8; 192]) -> Result<(), u16> {
        let m = raw::decode(slot).map_err(|_| 503u16)?.meta;
        if m.registration_order > self.high {
            return Ok(());
        }
        if !(1..=2).contains(&m.version) || m.stream == 0 || m.seq == 0 || m.registration_order == 0
        {
            return Err(503);
        }
        let k = Key {
            seq: m.seq,
            stream: m.stream,
            instance: m.instance,
        };
        if self.after.is_some() && self.before == Some(k) && m.version == 1 {
            groups[1][..192].copy_from_slice(slot)
        }
        let Some((g, fresh)) = self.claim(groups, order, k) else {
            return Ok(());
        };
        let bit = 1u8 << (m.version - 1);
        // A new or evicted group has no surviving versions or losses.
        // Initialize all 196 bytes exactly once from the validated slot.
        if fresh {
            g[..192].copy_from_slice(slot);
            g[192..].copy_from_slice(&[bit, 0, 0, 0]);
            return Ok(());
        }
        if g[192] & bit != 0
            || g[192] != 0 && (g[48..72] != slot[48..72] || g[93..192] != slot[93..])
        {
            return Err(503);
        }
        if g[192] < bit {
            g[..192].copy_from_slice(slot)
        }
        g[192] |= bit;
        Ok(())
    }
    fn json(&self, groups: &[Group], out: &mut [u8]) -> Result<usize, fmt::Error> {
        let mut w = Writer { dst: out, used: 0 };
        if let Some(after) = self.after {
            write!(
                w,
                r#"{{"incomplete":{},"next":null,"items":["#,
                self.incomplete
            )?;
            if self.len != 0 {
                let g = &groups[0];
                let mut comma = false;
                for revision in 1..=2u32 {
                    if revision <= after {
                        continue;
                    }
                    let bit = 1 << (revision - 1);
                    if (g[192] | g[193] | ((g[192] | g[193]) >> 1)) & bit == 0 {
                        continue;
                    }
                    if comma {
                        w.write_char(',')?
                    }
                    if g[192] & bit != 0 {
                        row(&mut w, if revision == 1 { &groups[1] } else { g })?;
                    } else {
                        version_gap(&mut w, g, revision, revision)?;
                    }
                    comma = true;
                }
            }
            w.write_str("]}")?;
            return Ok(w.used);
        }
        let groups = &groups[..self.len];
        write!(
            w,
            r#"{{"root":"{}","incomplete":{},"next":"#,
            self.root, self.incomplete
        )?;
        if self.more {
            let k = key(&groups[N - 1]);
            write!(w, r#""{}.{}."#, k.seq, k.stream)?;
            hex(&mut w, &k.instance)?;
            w.write_char('"')?;
        } else {
            w.write_str("null")?
        }
        for (name, detached) in [("rows", false), ("detached", true)] {
            write!(w, r#","{name}":["#)?;
            for (i, g) in groups
                .iter()
                .filter(|g| g[192] != 0 && (g[192] == 2) == detached)
                .enumerate()
            {
                if i > 0 {
                    w.write_char(',')?
                }
                row(&mut w, g)?;
            }
            w.write_char(']')?;
        }
        w.write_str(r#","details":["#)?;
        for (i, g) in groups.iter().enumerate() {
            if i > 0 {
                w.write_char(',')?
            }
            identity(&mut w, key(g))?;
            write!(
                w,
                r#","seq":"{}","more":{}}}"#,
                key(g).seq,
                g[192] == 3 || (g[193] == 3 && g[194] != g[195])
            )?;
        }
        w.write_str(r#"],"gaps":["#)?;
        let mut first = true;
        for g in groups {
            let missing = (g[193] | ((g[192] | g[193]) >> 1)) & !g[192];
            if missing == 0 {
                continue;
            }
            if !first {
                w.write_char(',')?
            }
            first = false;
            let k = key(g);
            version_gap(
                &mut w,
                g,
                if missing == 2 { 2 } else { 1 },
                if missing == 1 { 1 } else { 2 },
            )?;
            if g[192] == 0 && !self.incomplete {
                w.write_char(',')?;
                identity(&mut w, k)?;
                write!(
                    w,
                    r#","first":"{0}","last":"{0}","scope":"registration","revision_first":null,"revision_last":null,"reason":null}}"#,
                    k.seq
                )?;
            }
        }
        w.write_str("]}")?;
        Ok(w.used)
    }
}
use super::{registration, Flash, Journal, Page};
use crate::afm_store::{loss_store, Descriptor, DESCRIPTOR};
impl History {
    #[allow(clippy::too_many_arguments)]
    fn loss(
        &mut self,
        groups: &mut [Group],
        order: &mut Order,
        instance: [u8; 24],
        stream: u32,
        first: u64,
        last: u64,
        revision: u32,
        reason: u8,
    ) {
        if !(1..=2).contains(&revision) {
            self.incomplete = true;
            return;
        }
        let mut top = Key {
            seq: last,
            stream,
            instance,
        };
        if let Some(bound) = self.before {
            top.seq = last.min(bound.seq);
            if self.after.is_some() {
                if top != bound {
                    return;
                }
            } else if top >= bound {
                top.seq -= 1
            }
        }
        // At most 64 positions can survive. A 65th distinct key proves continuation.
        for seq in (first..=top.seq).rev().take(N + 1) {
            let Some(g) = self.group(groups, order, Key { seq, ..top }) else {
                break;
            };
            g[193] |= 1 << (revision - 1);
            g[193 + revision as usize] = reason;
        }
    }
}
impl<F: Flash> Journal<'_, F> {
    // A validated single-stream ring contains one raw revision per sequence.
    // N+1 consecutive rows prove continuation. Keep the normal loss pass,
    // prefix checks and fallback for version queries and eviction boundaries.
    fn ring_window(&mut self, h:&mut History, groups:&mut [Group], order:&mut Order, p:&mut Page)
        -> Result<bool,u16>
    {
        let last=self.ring_high;
        if last<Self::CAP-1 || h.after.is_some() || usize::from(h.pages)!=crate::placement::PAGES {
            return Ok(false);
        }
        let instance=self.instance();
        let top=match h.before {
            None=>last,
            Some(k) if k.instance==instance && k.stream==1 && k.seq<=last=>k.seq.saturating_sub(1),
            _=>return Ok(false),
        };
        if top.saturating_sub(last.saturating_sub(Self::CAP)) <= N as u64 {return Ok(false);}
        let slots=atomfast_core::afm::SLOTS as u64;
        let mut loaded=None;
        let mut previous=None;
        for delta in 0..=N as u64 {
            let seq=top-delta;
            let pos=(seq-1)%Self::CAP;
            let id=(pos/slots) as u16;
            if loaded!=Some(id) {
                self.store.read_page(id,p).map_err(|_|503u16)?;
                loaded=Some(id);
                h.ring_reads+=1;
            }
            let slot=&p[64..].as_chunks::<192>().0[(pos%slots) as usize];
            let row=raw::decode(slot).map_err(|_|503u16)?;
            let m=row.meta;
            if m.instance!=instance || m.stream!=1 || m.seq!=seq || m.version!=1
               || m.boot>self.boot() || row.sample().is_none() || m.registration_order>h.high
               || previous.is_some_and(|next|m.registration_order>=next) {
                return Err(503);
            }
            previous=Some(m.registration_order);
            h.insert(groups, order, slot)?;
        }
        h.next=h.pages;
        Ok(true)
    }
    fn history_page(
        &mut self,
        h: &mut History,
        path: &str,
        p: &mut Page,
        dst: &mut [u8],
        now: u64,
    ) -> Result<Option<usize>, u16> {
        if !self.settled() {
            return Err(503);
        }
        let instance = self.instance();
        let (out, scratch) = dst
            .split_at_mut_checked(dst.len().checked_sub(N * SIZE + DESCRIPTOR).ok_or(503u16)?)
            .ok_or(503u16)?;
        let (d, tail) = scratch.split_at_mut(DESCRIPTOR);
        let d: &mut Descriptor = d.try_into().map_err(|_| 503u16)?;
        let groups = tail.as_chunks_mut::<SIZE>().0;
        // The HTTP owner retains the exclusive response buffer through DEFER.
        // JSON overwrites these ranks only after materialization. For a tiny
        // /versions response the only possible active slot is always zero.
        let mut tiny = [0u8; N];
        let order = out.first_chunk_mut::<N>().unwrap_or(&mut tiny);
        if !h.reading {
            let descriptor=self.store.active_descriptor(p).map_err(|_|503u16)?;
            let high=registration::read(descriptor,instance).ok_or(503u16)?;
            if self.ring_high>=Self::CAP-1 && registration::last(descriptor,instance,1)!=Some(self.ring_high) {
                return Err(409);
            }
            h.begin(
                path,
                self.boot(),
                self.generation(),
                self.prefix_generation,
                high.order,
                self.store.count(),
                now,
            )?;
            h.skipped = self.store.history_head.as_ref().map_or(0, |head| head.start(h));
            h.next = h.skipped;
            groups.fill([0; SIZE]);
            *order = rank_order();
            if self.ring_window(h,groups,order,p)? {return Ok(None);}
        } else if h.skipped != 0 && self.store.history_head.is_none() {
            return Err(409);
        } else if !active_order(order, h.len) {
            return Err(503);
        }
        if h.prefix != self.prefix_generation || h.boot != self.boot() {
            return Err(409);
        }
        if h.next < h.pages {
            for _ in 0..SCAN_PAGES {
                if h.next == h.pages {
                    break;
                }
                self.store.read_page(h.next, p).map_err(|_| 503u16)?;
                h.next += 1;
                for b in p[64..].as_chunks::<192>().0 {
                    if b[24] == 1 {
                        h.insert(groups, order, b)?;
                    }
                }
            }
            return Ok(None);
        }
        let (totals, losses) = self
            .store
            .loss_block(h.block, d, p)
            .map_err(|_| 503u16)?
            .ok_or(409u16)?;
        h.incomplete |= totals.without_detail != 0;
        for v in losses {
            if !v.event() && registration::is_raw_stream(v.stream) {
                h.loss(
                    groups,
                    order,
                    instance,
                    v.stream,
                    v.first,
                    v.last().ok_or(503u16)?,
                    v.version,
                    (v.id() % 8) as u8,
                );
            }
        }
        h.block += 1;
        if h.block * loss_store::ROWS < totals.count() {
            return Ok(None);
        }
        if h.prefix != self.prefix_generation || h.boot != self.boot() {
            return Err(409);
        }
        h.last = now;
        materialize(groups, order, h.len);
        Ok(Some(h.json(groups, out).map_err(|_| 503u16)?))
    }
}
impl<D: crate::radio_task::Driver, S: crate::discovery::Scanner, F: Flash>
    crate::runtime::Running<'_, D, S, F>
{
    pub fn history_step(
        &mut self,
        h: &mut History,
        path: &str,
        access: crate::http::Access,
        p: &mut Page,
        dst: &mut [u8],
        now: u64,
    ) -> Result<Option<usize>, u16> {
        if !access.authorized {
            return Err(401);
        }
        let response = self.journal.history_page(h, path, p, dst, now);
        if response != Ok(None) {
            h.abandon()
        }
        response
    }
}
#[test]
fn revision_and_long_loss_boundaries() {
    use std::{format, vec};
    let mut h = History::default();
    let mut groups = [[0; SIZE]; N];
    let mut order = rank_order();
    let mut out = vec![0; 112 * 1024 - N * SIZE - DESCRIPTOR];
    let instance = [0xab; 24];
    h.begin(
        "/api/v1/history?kind=1&root=0&before=0",
        7,
        42,
        40,
        99,
        1,
        10,
    )
    .unwrap();
    h.loss(&mut groups, &mut order, instance, 2, 1, 9999, 1, 4);
    assert!(h.more);
    materialize(&mut groups, &mut order, h.len);
    assert_eq!(key(&groups[63]).seq, 9936);
    let n = h.json(&groups, &mut out).unwrap();
    let data: serde_json::Value = serde_json::from_slice(&out[..n]).unwrap();
    assert_eq!(data["gaps"].as_array().unwrap().len(), 128);
    assert_eq!(data["gaps"][0]["reason"], 4);
    h.abandon();
    let path = format!(
        "/api/v1/history/versions?kind=1&root=42&key=1.2.{}&after=0",
        "ab".repeat(24)
    );
    h.begin(&path, 7, 42, 40, 99, 1, 11).unwrap();
    groups.fill([0; SIZE]);
    let mut slot = [0; 192];
    slot[..24].fill(0xab);
    slot[24] = 1;
    slot[28] = 1;
    slot[32] = 2;
    slot[40] = 1;
    slot[48] = 1;
    slot[56] = 1;
    slot[93] = 1;
    slot[94] = 64;
    slot[120] = 2;
    for version in [2, 1] {
        slot[36] = version;
        slot[88] = u8::from(version == 2);
        slot[92] = slot[88] * 4;
        h.insert(&mut groups, &mut order, &slot).unwrap();
    }
    let n = h.json(&groups, &mut out).unwrap();
    let data: serde_json::Value = serde_json::from_slice(&out[..n]).unwrap();
    assert_eq!(data["items"][0]["revision"], 1);
    assert_eq!(data["items"][1]["revision"], 2);
    assert!(data["next"].is_null());
}

fn version_gap(w: &mut Writer<'_>, g: &Group, first: u32, last: u32) -> fmt::Result {
    let k = key(g);
    identity(w, k)?;
    write!(
        w,
        r#","first":"{0}","last":"{0}","scope":"version","revision_first":{1},"revision_last":{2},"reason":"#,
        k.seq, first, last
    )?;
    let reason = g[193 + first as usize];
    if reason != 0 && reason == g[193 + last as usize] {
        write!(w, "{reason}")?
    } else {
        w.write_str("null")?
    }
    w.write_char('}')
}

#[test]
fn detached_is_one_group_and_other_stream_is_intact() {
    let mut h = History {
        high: 65,
        ..Default::default()
    };
    let mut groups = [[0; SIZE]; N];
    let mut order = rank_order();
    let mut slot = [0; 192];
    slot[..24].fill(0xab);
    for i in [24, 28, 36, 40, 48, 56, 93, 120] {
        slot[i] = 1
    }
    slot[94] = 64;
    for stream in [1, 2] {
        slot[32] = stream;
        slot[36] = stream;
        slot[88] = stream - 1;
        slot[92] = (stream - 1) * 4;
        h.insert(&mut groups, &mut order, &slot).unwrap();
    }
    h.loss(&mut groups, &mut order, [0xab; 24], 2, 1, 1, 1, 4);
    h.loss(&mut groups, &mut order, [0xac; 24], 2, 1, 1, 1, 3);
    assert_eq!(h.len, 3);
    materialize(&mut groups, &mut order, h.len);
    assert_eq!(key(&groups[0]).instance, [0xac; 24]);
    let mut out = [0; 4096];
    let n = h.json(&groups, &mut out).unwrap();
    let data: serde_json::Value = serde_json::from_slice(&out[..n]).unwrap();
    assert_eq!(data["rows"][0]["stream"], "1");
    assert_eq!(data["detached"][0]["stream"], "2");
    assert_eq!(data["gaps"].as_array().unwrap().len(), 3);
}

#[cfg(test)]
pub(crate) fn check_ring_pages<F:Flash>(j:&mut Journal<'_,F>,p:&mut Page,last:u64)->(History,std::vec::Vec<u8>){
    use std::{vec,format};
    let mut h=History::default();
    let mut reference=History::default();
    let mut path=std::string::String::from("/api/v1/history?kind=1&root=0&before=0");
    for offset in [0,64] {
        let mut run=|history:&mut History|{
            let mut dst=vec![0;112*1024];
            for time in 0..1000 {
                if let Some(n)=j.history_page(history,&path,p,&mut dst,time).unwrap() {
                    history.abandon();
                    dst.truncate(n);
                    return dst;
                }
            }
            panic!("history timeout")
        };
        let actual=run(&mut h);
        assert!((4..=5).contains(&h.pages_read()));
        let high=core::mem::take(&mut j.ring_high);
        let mut expected=vec![0;112*1024];
        for time in 0..1000 {
            if let Some(n)=j.history_page(&mut reference,&path,p,&mut expected,time).unwrap() {
                reference.abandon();
                expected.truncate(n);
                break;
            }
        }
        j.ring_high=high;
        assert_eq!(usize::from(reference.pages_read()),crate::placement::PAGES);
        assert!(actual==expected);
        let data:serde_json::Value=serde_json::from_slice(&actual).unwrap();
        let rows=data["rows"].as_array().unwrap();
        assert_eq!(rows.len(),64);
        for (i,r) in rows.iter().enumerate() {
            assert_eq!(r["seq"].as_str().unwrap().parse::<u64>().unwrap(),last-offset-i as u64);
        }
        path=format!("/api/v1/history?kind=1&root={}&before={}",data["root"].as_str().unwrap(),data["next"].as_str().unwrap());
    }
    let mut dst=vec![0;112*1024];
    assert_eq!(j.history_page(&mut h,&path,p,&mut dst,1200),Ok(None));
    (h,dst)
}

#[cfg(test)]
pub(crate) fn check_ring_stale<F:Flash>(j:&mut Journal<'_,F>, state:&mut (History,std::vec::Vec<u8>),p:&mut Page) {
    let (h,dst)=state;
    assert!(h.prefix!=j.prefix_generation);
    assert_eq!(j.history_page(h,"/api/v1/history?kind=1&root=0&before=0",p,dst,1300),Err(409));
}
