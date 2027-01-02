//! Single-writer F1H1 cut. Only the owner mutates these slices between HTTP turns.
// The HTTP transport is absent in host library builds; host tests compile the same route.
#![cfg_attr(not(any(test, target_os = "espidf")), allow(dead_code))]
#[cfg(test)]
mod tests {
    use super::*;
    use std::vec;
    #[test]
    fn one_copy_per_position_until_queue_exhaustion() {
        let mut pool = vec![0; POOL];
        let mut c = Cut::new(pool.as_mut_slice().try_into().unwrap(), [7; 6]);
        c.active = true;
        c.counts = LIMITS;
        c.cursor = 1;
        c.save(1, 0, |_| panic!("already read"));
        for i in 1..=240 {
            c.save(1, i, |b| {
                b[1] = 1;
                b[64] = i as u8;
                true
            });
            c.save(1, i, |_| panic!("saved twice"));
        }
        assert_eq!(c.queued, 240);
        assert!(c.active);
        c.save(1, 241, |_| true);
        assert!(!c.active);
    }
}
pub const POOL: usize = 393216;
const BLOCK: usize = 65536;
const CTX: usize = 15118;
const BASIS: usize = 16302;
const MARKS: usize = 16384;
const LIMITS: [usize; 4] = [97965, 2562, 16317, 4096];
const WIDTH: [usize; 4] = [224, 224, 96, 384];
const OFF: [usize; 4] = [0, 97965, 100527, 116844];
fn wide(b: &[u8], n: usize) -> u64 {
    u64::from_le_bytes(b[n..n + 8].try_into().unwrap())
}
fn put(b: &mut [u8], n: usize, v: u64) {
    b[n..n + 8].copy_from_slice(&v.to_le_bytes())
}
fn word(b: &mut [u8], n: usize, v: u32) {
    b[n..n + 4].copy_from_slice(&v.to_le_bytes())
}
fn entry(b: &mut [u8], class: usize, id: usize) {
    b.fill(0);
    b[0] = class as u8;
    word(b, 4, id as u32)
}
fn body(b: &mut [u8], n: u16, kind: u32, reference: u32, revision: u64) {
    b[1] = 1;
    b[2..4].copy_from_slice(&n.to_le_bytes());
    word(b, 12, reference);
    put(b, 16, revision);
    word(b, 24, kind);
}
pub(crate) struct Cut<'a> {
    pool: &'a mut [u8; POOL],
    board: [u8; 6],
    active: bool,
    last: bool,
    owner: [u8; 32],
    boot: u64,
    root: u64,
    seq: u64,
    part: u64,
    start: u64,
    len: usize,
    cursor: usize,
    head: usize,
    queued: usize,
    counts: [usize; 4],
    pages: usize,
    event_high: u64,
    loss_count: usize,
    account: [u8; 64],
}
impl<'a> Cut<'a> {
    fn new(pool: &'a mut [u8; POOL], board: [u8; 6]) -> Self {
        Self {
            pool,
            board,
            active: false,
            last: false,
            owner: [0; 32],
            boot: 0,
            root: 0,
            seq: 0,
            part: 0,
            start: 0,
            len: 0,
            cursor: 0,
            head: 0,
            queued: 0,
            counts: [0; 4],
            pages: 0,
            event_high: 0,
            loss_count: 0,
            account: [0; 64],
        }
    }
    fn marked(&self, i: usize) -> bool {
        self.pool[i / 8] & (1 << (i % 8)) != 0
    }
    fn needed(&self, class: usize, id: usize) -> bool {
        let i = OFF[class - 1] + id;
        self.active
            && !self.last
            && id < self.counts[class - 1]
            && i >= self.cursor
            && !self.marked(i)
    }
    // No failure here is allowed to delay or cancel a journal commit.
    fn save(&mut self, class: usize, id: usize, encode: impl FnOnce(&mut [u8]) -> bool) {
        if !self.needed(class, id) {
            return;
        }
        if self.queued == 240 {
            self.active = false;
            return;
        }
        let pos = MARKS + (self.head + self.queued) % 240 * 1024;
        let block = &mut self.pool[pos..pos + 1024];
        block.fill(0);
        block[0] = 1;
        let b = &mut block[2..2 + WIDTH[class - 1]];
        entry(b, class, id);
        if !encode(b) {
            self.active = false;
            return;
        }
        let i = OFF[class - 1] + id;
        self.pool[i / 8] |= 1 << (i % 8);
        self.queued += 1;
    }
}
use crate::{
    afm_store::{Descriptor, Store},
    media::Flash,
};
use atomfast_core::{
    afm::{Page, Slot},
    loss::Interval,
    raw,
};
fn raw_entry(b: &mut [u8], slot: &Slot, status: u32, revision: u64) -> bool {
    let Ok(r) = raw::decode(slot) else {
        return false;
    };
    if !matches!(status, 9 | 41)
        || r.sample().is_none()
        || revision == 0
        || r.meta.version != 1
        || !matches!(
            r.meta.timestamp,
            raw::Timestamp::Unknown | raw::Timestamp::Ntp(_) | raw::Timestamp::Browser(_)
        )
    {
        return false;
    }
    body(b, 192, 1, r.meta.dictionary_index, revision);
    word(b, 8, status);
    b[32..].copy_from_slice(slot);
    true
}
fn event_entry(b: &mut [u8], slot: &Slot, revision: u64) -> bool {
    if revision == 0 || slot[..4] != 8u32.to_le_bytes() || slot[4] != 1 {
        return false;
    }
    body(b, 192, 5, 0, revision);
    b[32..].copy_from_slice(slot);
    true
}
fn loss_entry(b: &mut [u8], v: &Interval) -> bool {
    let Some(bytes) = v.encode() else {
        return false;
    };
    body(b, 64, 0, 0, 0);
    word(b, 28, u32::from(v.context()));
    b[32..].copy_from_slice(&bytes);
    true
}
impl<F: Flash> Store<'_, F> {
    pub(crate) fn history_before_raw(
        &mut self,
        page: usize,
        index: usize,
        old: Option<&Slot>,
        status: u32,
        _d: &mut Descriptor,
        p: &mut Page,
    ) {
        let id = page * 21 + index;
        if !self.cut.as_ref().is_some_and(|c| c.needed(1, id)) {
            return;
        }
        let rev = old
            .and_then(|b| raw::decode(b).ok())
            .and_then(|r| self.source(r.meta.dictionary_index, p).ok())
            .map_or(0, |s| s.dictionary_revision);
        if let Some(c) = &mut self.cut {
            c.save(1, id, |b| {
                old.is_none_or(|slot| raw_entry(b, slot, status, rev))
            })
        }
    }
    pub(crate) fn history_before_loss(&mut self, index: usize, old: &Interval) {
        if let Some(c) = &mut self.cut {
            if index < c.loss_count {
                c.save(3, index, |b| loss_entry(b, old))
            }
        }
    }
    pub(crate) fn history_before_event(
        &mut self,
        index: usize,
        old: &Slot,
        dictionary_revision: u64,
    ) {
        if let Some(c) = &mut self.cut {
            if (index as u64) < c.event_high {
                c.save(2, index, |b| event_entry(b, old, dictionary_revision))
            }
        }
    }
}
use crate::afm_store::status;
use sha2::{Digest, Sha256};
const FIRST: usize = 262144;
const MAIN: usize = 32640;
fn request(path: &str) -> Result<(u64, u64), u16> {
    fn number(s: &str) -> Option<u64> {
        if s.len() > 20 || s.starts_with('0') && s != "0" || !s.bytes().all(|c| c.is_ascii_digit())
        {
            return None;
        }
        s.parse().ok()
    }
    let (c, p) = path
        .strip_prefix("/api/v1/history/full?cut=")
        .and_then(|v| v.split_once("&part="))
        .ok_or(400u16)?;
    Ok((number(c).ok_or(400u16)?, number(p).ok_or(400u16)?))
}
#[derive(Debug, PartialEq)]
enum Action {
    Open,
    Replay,
    Next,
}
impl Cut<'_> {
    fn action(
        &mut self,
        reader: [u8; 32],
        boot: u64,
        now: u64,
        cut: u64,
        part: u64,
    ) -> Result<Action, u16> {
        if boot != self.boot || now < self.start || now - self.start >= 180_000_000 {
            self.active = false
        }
        if !self.active {
            return if (cut, part) == (0, 0) {
                Ok(Action::Open)
            } else {
                Err(409)
            };
        }
        if reader != self.owner {
            return Err(503);
        }
        if cut == 0 && part == 0 {
            return if self.part == 0 {
                Ok(Action::Replay)
            } else {
                Err(409)
            };
        }
        if cut != self.seq {
            return Err(409);
        }
        if part == self.part {
            return Ok(Action::Replay);
        }
        if self.last || self.part.checked_add(1) != Some(part) {
            return Err(409);
        }
        if now - self.start > 170_000_000 {
            self.active = false;
            return Err(504);
        }
        Ok(Action::Next)
    }
    fn block_at(part: u64) -> usize {
        FIRST + (part as usize & 1) * BLOCK
    }
    fn seal(&mut self, instance: [u8; 24], part: u64, n: usize, blocks: usize) {
        let at = Self::block_at(part);
        let (pool, tail) = self.pool.split_at_mut(at);
        let len = 128 + n + 1024 * blocks;
        let dst = &mut tail[..len];
        for i in 0..blocks {
            let k = MARKS + (self.head + i) % 240 * 1024;
            let offset = 128 + n + i * 1024;
            dst[offset..offset + 1024].copy_from_slice(&pool[k..k + 1024]);
        }
        let last = self.cursor == OFF[3] + self.counts[3] && self.queued == blocks;
        dst[..128].fill(0);
        dst[..4].copy_from_slice(b"F1H1");
        word(dst, 4, last as u32);
        dst[8..32].copy_from_slice(&instance);
        put(dst, 32, self.boot);
        put(dst, 40, self.root);
        put(dst, 48, self.seq);
        put(dst, 56, part);
        word(dst, 64, n as u32);
        word(dst, 68, blocks as u32);
        dst[104..128].copy_from_slice(&pool[BASIS..BASIS + 24]);
        let hash = Sha256::digest(&*dst);
        dst[72..104].copy_from_slice(&hash);
        self.part = part;
        self.last = last;
        self.len = len;
        self.active = true;
        self.head = (self.head + blocks) % 240;
        self.queued -= blocks;
    }
}
#[test]
fn exact_retry_after_transport_loss_and_deadline() {
    use std::vec;
    let mut pool = vec![0; POOL];
    let mut c = Cut::new(pool.as_mut_slice().try_into().unwrap(), [7; 6]);
    let a = [1; 32];
    assert_eq!(request("/api/v1/history/full?cut=00&part=0"), Err(400));
    assert_eq!(c.action(a, 1, 0, 0, 0), Ok(Action::Open));
    c.boot = 1;
    c.root = 15;
    c.seq = 2;
    c.owner = a;
    c.counts = LIMITS;
    c.seal([9; 24], 0, 4144, 0);
    assert_eq!(c.action(a, 1, 10, 0, 0), Ok(Action::Replay));
    assert_eq!(c.action([2; 32], 1, 10, 0, 0), Err(503));
    assert_eq!(c.action(a, 1, 10, 2, 2), Err(409));
    c.cursor = 120940;
    c.seal([9; 24], 791, 384, 0);
    let bytes = &c.pool[Cut::block_at(791)..Cut::block_at(791) + c.len];
    let copy = bytes.to_vec();
    assert_eq!(copy[4], 1);
    c.save(1, 0, |_| panic!("last part already sealed"));
    assert_eq!(c.action(a, 1, 179_000_000, 2, 791), Ok(Action::Replay));
    assert_eq!(c.action(a, 1, 179_000_000, 2, 792), Err(409));
    assert_eq!(copy, c.pool[Cut::block_at(791)..Cut::block_at(791) + c.len]);
    assert_eq!(c.action(a, 1, 180_000_000, 2, 791), Err(409));
}
use super::Journal;
use crate::catalog;
impl<'a, D: crate::radio_task::Driver, S: crate::discovery::Scanner, F: Flash>
    crate::runtime::Running<'a, D, S, F>
{
    pub fn attach_history_pool(&mut self, pool: &'a mut [u8; POOL], board: [u8; 6]) -> bool {
        self.journal.attach_pool(pool, board)
    }
}
impl<'a, F: Flash> Journal<'a, F> {
    pub(crate) fn attach_pool(&mut self, pool: &'a mut [u8; POOL], board: [u8; 6]) -> bool {
        if self.store.cut.is_some() {
            return false;
        }
        self.store.cut = Some(Cut::new(pool, board));
        true
    }
}
fn descriptor_entry(b: &mut [u8], src: catalog::Source, ref_id: u32, account: u8, board: [u8; 6]) {
    body(b, 184, 1, ref_id, src.dictionary_revision);
    let p = &mut b[32..];
    put(p, 0, src.dictionary_revision);
    put(p, 8, src.config_revision);
    put(p, 40, src.source_id);
    put(p, 48, src.source_revision);
    word(p, 120, ref_id);
    word(p, 124, 1);
    for (i, v) in [
        src.device,
        src.source_id,
        src.config_revision,
        src.dictionary_revision,
        src.source_revision,
    ]
    .into_iter()
    .enumerate()
    {
        put(p, 128 + i * 8, v)
    }
    p[168] = 1;
    p[169..175].copy_from_slice(&board);
    p[175] = 1;
    p[176..182].copy_from_slice(&src.device.to_be_bytes()[2..]);
    p[182] = account;
    p[183] = u8::from(account != 0);
}
impl Cut<'_> {
    #[allow(clippy::too_many_arguments)]
    fn open<F: Flash>(
        &mut self,
        j: &mut Journal<'_, F>,
        owner: [u8; 32],
        now: u64,
        d: &mut Descriptor,
        map: &mut Page,
        p: &mut Page,
    ) -> Result<(), u16> {
        self.start = now;
        self.owner = owner;
        self.boot = j.boot();
        self.root = j.generation();
        self.seq = self.seq.checked_add(1).ok_or(503u16)?;
        self.cursor = 0;
        self.head = 0;
        self.queued = 0;
        self.pool[..MARKS].fill(0);
        self.pages = j.store.count() as usize;
        d.copy_from_slice(j.store.active_descriptor(p).map_err(|_| 409u16)?);
        self.counts = LIMITS;
        self.counts[3] = catalog::source_count(d) as usize;
        if self.counts[3] > self.account.len() {
            return Err(503);
        }
        self.event_high = j.store.event_map(d, map).map_err(|_| 409u16)?;
        for i in 0..self.counts[3] {
            let idx = i as u32 + 1;
            j.store.source(idx, p).map_err(|_| 409u16)?;
            let stream = catalog::stream_at(p, idx).ok_or(409u16)?;
            self.account[i] = j
                .store
                .f1_loss_index(stream, d, p)
                .map_err(|_| 409u16)?
                .unwrap_or(0) as u8;
        }
        let (meta, buf) = self.pool.split_at_mut(FIRST);
        let summary: &mut [u8; 2944] = (&mut buf[128..3072]).try_into().unwrap();
        j.store
            .f1_loss_projection(d, p, summary)
            .map_err(|_| 409u16)?;
        self.loss_count = usize::try_from(wide(summary, 192)).map_err(|_| 409u16)?;
        if self.loss_count > LIMITS[2] {
            return Err(409);
        }
        for (i, n) in self.counts.iter().enumerate() {
            word(buf, 3072 + i * 4, *n as u32)
        }
        let contexts: &mut [u8; 1184] = (&mut buf[3088..4272]).try_into().unwrap();
        let stamp = j
            .store
            .f1_loss_snapshot(d, p, contexts)
            .map_err(|_| 409u16)?;
        meta[CTX..BASIS].copy_from_slice(contexts);
        meta[BASIS..BASIS + 24].copy_from_slice(&stamp);
        if self.root != j.generation() {
            return Err(409);
        }
        self.seal(j.instance(), 0, 4144, 0);
        Ok(())
    }
    fn next<F: Flash>(
        &mut self,
        j: &mut Journal<'_, F>,
        part: u64,
        d: &mut Descriptor,
        map: &mut Page,
        p: &mut Page,
    ) -> Result<(), u16> {
        let mut at = 0;
        let mut page = None;
        let mut source = None;
        let mut status_group = None;
        while self.cursor < OFF[3] + self.counts[3] {
            let class = OFF.partition_point(|&x| x <= self.cursor);
            let id = self.cursor - OFF[class - 1];
            let width = WIDTH[class - 1];
            if at + width > MAIN || at != 0 && id == 0 && class > 2 {
                break;
            }
            let early = self.marked(self.cursor);
            let offset = Self::block_at(part) + 128 + at;
            let b = &mut self.pool[offset..offset + width];
            entry(b, class, id);
            if early {
                b[1] = 2
            } else {
                match class {
                    1 if id / 21 < self.pages => {
                        let pg = id / 21;
                        if page != Some(pg) {
                            j.store.read_page(pg as u16, map).map_err(|_| 409u16)?;
                            page = Some(pg);
                        }
                        let slot = &map[64..].as_chunks::<192>().0[id % 21];
                        if slot[24] != 0 {
                            let r = raw::decode(slot).map_err(|_| 409u16)?;
                            let index = r.meta.dictionary_index;
                            if index as usize > self.counts[3] || r.meta.instance != j.instance() {
                                return Err(409);
                            }
                            if source.as_ref().is_none_or(|(i, _)| *i != index) {
                                let src = j.store.source(index, p).map_err(|_| 409u16)?;
                                if catalog::stream_at(p, index) != Some(r.meta.stream) {
                                    return Err(409);
                                }
                                source = Some((index, src));
                                status_group = None;
                            }
                            let src = source.ok_or(409u16)?.1;
                            if src.source_id != r.meta.source_id
                                || src.config_revision != r.meta.config_revision
                            {
                                return Err(409);
                            }
                            if status_group != Some(pg / status::GROUP) {
                                j.store
                                    .placement_group(
                                        j.directory.local_binding(),
                                        pg / status::GROUP,
                                        d,
                                        p,
                                    )
                                    .map_err(|_| 409u16)?;
                                status_group = Some(pg / status::GROUP);
                            }
                            let s = status::placement_status(p, pg, id % 21).ok_or(409u16)?;
                            let code = s.state as u32
                                | (s.internal as u32) << 3
                                | (s.card as u32) << 4
                                | (s.correction as u32) << 5;
                            if !raw_entry(b, slot, code, src.dictionary_revision) {
                                return Err(409);
                            }
                        }
                    }
                    2 if (id as u64) < self.event_high => {
                        let seq =
                            self.event_high - (self.event_high - 1 - id as u64) % LIMITS[1] as u64;
                        let event = j.store.event(seq, d, map, p).map_err(|_| 409u16)?;
                        if !event_entry(b, &event, wide(map, 48)) {
                            return Err(409);
                        }
                    }
                    3 if id < self.loss_count => {
                        let v = j.store.loss(id, d, p).map_err(|_| 409u16)?;
                        if !loss_entry(b, &v) {
                            return Err(409);
                        }
                    }
                    4 => {
                        let idx = id as u32 + 1;
                        let src = j.store.source(idx, p).map_err(|_| 409u16)?;
                        descriptor_entry(b, src, idx, self.account[id], self.board);
                    }
                    _ => {}
                }
            }
            at += width;
            self.cursor += 1;
        }
        self.seal(j.instance(), part, at, self.queued.min(32));
        Ok(())
    }
}
impl<F: Flash> Journal<'_, F> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn history_full(
        &mut self,
        path: &str,
        owner: [u8; 32],
        now: u64,
        d: &mut Descriptor,
        map: &mut Page,
        p: &mut Page,
        out: &mut [u8],
    ) -> Result<usize, u16> {
        let (cut, part) = request(path)?;
        let mut c = self.store.cut.take().ok_or(503u16)?;
        let result = (|| {
            let action = c.action(owner, self.boot(), now, cut, part)?;
            if action != Action::Replay {
                if !self.settled() {
                    return Err(503);
                }
                c.active = false;
                if action == Action::Open {
                    c.open(self, owner, now, d, map, p)?
                } else {
                    c.next(self, part, d, map, p)?
                }
            }
            let at = Cut::block_at(c.part);
            out.get_mut(..c.len)
                .ok_or(503u16)?
                .copy_from_slice(&c.pool[at..at + c.len]);
            Ok(c.len)
        })();
        self.store.cut = Some(c);
        result
    }
}
