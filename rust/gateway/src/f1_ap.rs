//! F1AP v1. A single, non-wrapping O-4 capture in lieu of AFO1.
use crate::f1_observer::{Error, RING_BYTES};
use atomfast_core::{
    batch::crc32c,
    decoder::{Session, CHARACTERISTIC, SERVICE},
    raw::Metadata,
};
use sha2::{Digest, Sha256};
const RAW: usize = 8192;
const WINDOW: usize = 794624;
const BACK: usize = 811008;
const TIMES: usize = 1486848;
const BLOCK: usize = 1832448;
const EXTRA: usize = 2016768;
const FINAL: usize = 2082304;
const GAP: u32 = 1;
const FULL: u32 = 2;
const MISMATCH: u32 = 4;
const OPEN: u32 = 8;
const UNKNOWN: u32 = 16;
const LATE: u32 = 32;
fn get(b: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(b[i..i + 8].try_into().unwrap())
}
fn put(b: &mut [u8], i: usize, v: u64) {
    b[i..i + 8].copy_from_slice(&v.to_le_bytes())
}
fn get32(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(b[i..i + 4].try_into().unwrap())
}
fn put32(b: &mut [u8], i: usize, v: u32) {
    b[i..i + 4].copy_from_slice(&v.to_le_bytes())
}
fn seal(row: &mut [u8]) {
    let i = row.len() - 196;
    put32(row, i, 0);
    let c = crc32c(row);
    put32(row, i, c)
}
/// Evidence is supplied by the wired startup owner only, never by HTTP.
#[derive(Clone, Copy)]
pub struct Base {
    pub boot: u64,
    pub prefix_us: u64,
    pub generation: u64,
    pub order: u64,
    pub event_seq: u64,
    pub dictionary: u64,
    pub config: u64,
    pub instance: [u8; 24],
    pub board: [u8; 6],
    pub approved: bool,
    pub empty: bool,
    pub bound: bool,
    pub verified: bool,
}
pub struct Ap<'a> {
    buf: &'a mut [u8],
    base: Base,
    route: (u64, u64, u64),
    location: Option<u32>,
    order: u64,
    last_raw: u64,
    pending: Option<usize>,
    unclosed: usize,
    hashes: [Sha256; 3],
    hash: Sha256,
    hashed: usize,
    digest: Option<[u8; 32]>,
}
impl<'a> Ap<'a> {
    pub fn new(buf: &'a mut [u8], base: Base) -> Option<Self> {
        if buf.len() != RING_BYTES
            || !(base.approved && base.empty && base.bound && base.verified)
            || [base.boot, base.generation, base.dictionary, base.config].contains(&0)
            || base.generation > u64::MAX - 100000
            || base.prefix_us > u64::MAX - 3800000000
            || base.order != 0
            || base.event_seq != 0
            || [[0; 24], [255; 24]].contains(&base.instance)
            || [[0; 6], [255; 6]].contains(&base.board)
        {
            return None;
        }
        buf.fill(0);
        buf[..4].copy_from_slice(b"F1AP");
        put32(buf, 4, 1);
        for (i, v) in [
            (8, base.boot),
            (16, base.prefix_us),
            (48, base.generation),
            (56, base.generation),
            (96, base.order),
            (104, base.event_seq),
            (112, base.dictionary),
            (120, base.config),
        ] {
            put(buf, i, v)
        }
        buf[128..152].copy_from_slice(&base.instance);
        Some(Self {
            buf,
            base,
            route: (0, 0, 0),
            location: None,
            order: base.order,
            last_raw: 0,
            pending: None,
            unclosed: 0,
            hashes: Default::default(),
            hash: Sha256::new(),
            hashed: 0,
            digest: None,
        })
    }
    fn errors(&self) -> u32 {
        get32(self.buf, 152)
    }
    fn frozen(&self) -> bool {
        get(self.buf, 40) != 0
    }
    fn fail(&mut self, mask: u32) {
        if !self.frozen() {
            let e = self.errors();
            put32(self.buf, 152, e | mask)
        }
    }
    pub fn trigger(&mut self, t: u64) -> bool {
        if get(self.buf, 24) != 0 || self.frozen() {
            return false;
        }
        if t == 0 || t < self.base.prefix_us || t > self.base.prefix_us + 120000000 {
            self.fail(LATE);
            return false;
        }
        put(self.buf, 24, t);
        put(self.buf, 32, t + 3640000000);
        true
    }
    fn take(&mut self, at: usize, limit: usize) -> Option<usize> {
        let n = get(self.buf, at) as usize;
        if n >= limit {
            self.fail(FULL);
            return None;
        }
        put(self.buf, at, (n + 1) as u64);
        Some(n)
    }
    pub fn input(&mut self, t: u64, s: Session, h: u16, addr: u8, data: &[u8]) -> u64 {
        let end = get(self.buf, 32);
        if self.frozen() || end != 0 && t > end {
            return 0;
        }
        if data.len() > 40 {
            self.fail(FULL | GAP);
            return 0;
        }
        let Some(i) = self.take(64, 2048) else {
            return 0;
        };
        let id = i as u64 + 1;
        let (device, sel, source) = self.route;
        if (device, sel) != (s.device, s.selection) || source == 0 || h == 0 {
            self.fail(UNKNOWN)
        }
        if t < self.base.prefix_us || i > 0 && t < get(self.buf, RAW + 384 * (i - 1) + 8) {
            self.fail(MISMATCH)
        }
        self.unclosed += 1;
        let r = &mut self.buf[RAW + 384 * i..][..384];
        for (j, v) in [id, t, s.device, s.selection, s.connection, source]
            .into_iter()
            .enumerate()
        {
            put(r, j * 8, v)
        }
        r[80..96].copy_from_slice(&SERVICE.to_be_bytes());
        r[96..112].copy_from_slice(&CHARACTERISTIC.to_be_bytes());
        r[112..114].copy_from_slice(&h.to_le_bytes());
        r[114..116].copy_from_slice(&(data.len() as u16).to_le_bytes());
        r[116] = 1;
        r[117] = addr;
        r[120..120 + data.len()].copy_from_slice(data);
        id
    }
    pub fn finish(&mut self, n: u64, t: u64, _generation: u64, code: u8, key: Option<Metadata>) {
        if self.frozen() || n == 0 {
            return;
        }
        if n > get(self.buf, 64) || code > 14 || (code == 0) != key.is_some() {
            self.fail(MISMATCH);
            return;
        }
        let r = &mut self.buf[RAW + (n as usize - 1) * 384..][..384];
        if r[119] & 4 != 0 || get(r, 8) > t || t - get(r, 8) > 1210000 {
            self.fail(OPEN | LATE);
            return;
        }
        if let Some(k) = key {
            if !k.valid
                || k.instance != self.base.instance
                || k.boot != self.base.boot
                || k.source_id != get(r, 40)
                || r[119] & 2 != 0
                    && (k.seq != get(r, 48)
                        || k.registration_order != get(r, 56)
                        || k.stream != get32(r, 72)
                        || k.version != get32(r, 76))
            {
                self.fail(MISMATCH);
                return;
            }
            put(r, 48, k.seq);
            put(r, 56, k.registration_order);
            put32(r, 72, k.stream);
            put32(r, 76, k.version);
            r[119] |= 1;
        } else if r[119] != 0 {
            self.fail(MISMATCH);
            return;
        }
        r[118] = code;
        r[119] |= 4;
        put(r, 160, t);
        seal(r);
        self.unclosed -= 1;
    }
    fn dependency(&self, index: u32, dict: u64) -> Option<usize> {
        (0..get32(self.buf, 156) as usize).find(|&i| {
            let d = &self.buf[160 + 512 * i..];
            get(d, 128) == dict && get32(d, 248) == index
        })
    }
    fn generation(&mut self, g: u64) -> bool {
        if g != get(self.buf, 56) + 1 {
            self.fail(GAP);
            return false;
        }
        put(self.buf, 56, g);
        true
    }
    fn extra(&mut self, e: &[u8; 512]) {
        if let Some(i) = self.take(88, 128) {
            let d = &mut self.buf[EXTRA + 512 * i..][..512];
            d.copy_from_slice(e);
            put(d, 0, i as u64 + 1);
            put(d, 8, i as u64 + 1)
        }
    }
    pub fn location(&mut self, page: u16, index: usize) {
        if self.frozen() {
            return;
        }
        if self.location.is_some() || index >= atomfast_core::afm::SLOTS {
            self.fail(MISMATCH);
            return;
        }
        self.location = Some((page as usize * atomfast_core::afm::SLOTS + index) as u32);
    }
    pub fn publish(&mut self, e: &[u8; 512]) {
        if self.frozen() {
            return;
        }
        let g = get(e, 16);
        let when = get(e, 32);
        if when < self.base.prefix_us
            || get(self.buf, 32) != 0 && when > get(self.buf, 32) + 2000000
        {
            self.fail(LATE);
            return;
        }
        match e[114] {
            6 => {
                if get(e, 128) != self.base.dictionary
                    || get(e, 136) != self.base.config
                    || get32(e, 248) == 0
                    || g != get(self.buf, 56) + 1
                {
                    self.fail(UNKNOWN);
                    return;
                }
                let i = get32(self.buf, 156) as usize;
                if i >= 15 {
                    self.fail(FULL);
                    return;
                }
                if self.dependency(get32(e, 248), get(e, 128)).is_some() {
                    self.fail(MISMATCH);
                    return;
                }
                let d = &mut self.buf[160 + 512 * i..][..512];
                d.copy_from_slice(e);
                put(d, 0, i as u64 + 1);
                put(d, 8, i as u64 + 1);
                put32(self.buf, 156, i as u32 + 1);
            }
            3 => {
                let Some(pos) = self.location.take() else {
                    self.fail(UNKNOWN);
                    return;
                };
                let Some(dep) = self.dependency(get32(e, 248), get(e, 128)) else {
                    self.fail(UNKNOWN);
                    return;
                };
                let body = &e[256..448];
                let seq = get(e, 72);
                let order = get(e, 80);
                let n = get(e, 24);
                if self.pending.is_some()
                    || get(e, 136) != self.base.config
                    || order != self.order + 1
                    || get(e, 88) != self.base.boot
                    || body[..24] != self.base.instance
                    || body[24] != e[115]
                    || get32(body, 28) != get32(e, 248)
                    || get32(e, 104) != 320
                {
                    self.fail(MISMATCH);
                    return;
                }
                let (idx, start, size) = match e[115] {
                    1 => {
                        if n == 0 || n > get(self.buf, 64) || seq != self.last_raw + 1 {
                            self.fail(GAP);
                            return;
                        }
                        let i = n as usize - 1;
                        let start = RAW + i * 384;
                        let r = &self.buf[start..][..384];
                        if r[119] & 2 != 0
                            || r[119] & 4 != 0
                                && (r[118] != 0 || get(r, 48) != seq || get(r, 56) != order)
                            || get(r, 8) > when
                            || when - get(r, 8) > 1210000
                            || r[114..116] != [13, 0]
                            || r[120..133] != body[96..109]
                            || get(body, 40) != seq
                            || get(body, 48) != order
                            || get(body, 56) != self.base.boot
                            || get(body, 64) != get(r, 8)
                            || get(body, 80) != self.base.config
                            || get(body, 120) != get(r, 40)
                            || get32(body, 32) != get32(e, 96)
                            || get32(body, 36) != get32(e, 100)
                        {
                            self.fail(MISMATCH);
                            return;
                        }
                        self.last_raw = seq;
                        let r = &mut self.buf[start..];
                        put(r, 48, seq);
                        put(r, 56, order);
                        put(r, 64, g);
                        r[72..80].copy_from_slice(&e[96..104]);
                        r[119] |= 3;
                        (i, start, 384)
                    }
                    2 => {
                        let Some(i) = self.take(72, 64) else { return };
                        if seq != i as u64 + 1 {
                            self.fail(GAP);
                            return;
                        }
                        let start = WINDOW + i * 256;
                        let r = &mut self.buf[start..];
                        put(r, 0, seq);
                        put(r, 8, order);
                        put(r, 16, g);
                        put(r, 24, get(body, 64));
                        put(r, 32, when);
                        (2048 + i, start, 256)
                    }
                    _ => {
                        self.fail(UNKNOWN);
                        return;
                    }
                };
                if !self.generation(g) {
                    return;
                }
                self.pending = Some(idx);
                self.order = order;
                let r = &mut self.buf[start..start + size];
                let ctrl = size - 224;
                put(r, ctrl + 8, when);
                put32(r, ctrl + 16, get32(e, 120));
                put32(r, ctrl + 20, pos);
                put32(r, ctrl + 24, dep as u32 + 1);
                r[ctrl + 32..].copy_from_slice(body);
                seal(r)
            }
            9 => {
                let b = &e[128..448];
                let code = get32(e, 116);
                if !(1..=5).contains(&code)
                    || get32(e, 104) != 320
                    || &b[..4] != b"M1RT"
                    || &b[64..68] != b"M1RT"
                    || b[8..32] != self.base.instance
                    || b[72..96] != self.base.instance
                    || get(b, 32) != get(self.buf, 56)
                    || get(b, 96) != g
                    || !self.generation(g)
                {
                    self.fail(MISMATCH);
                    return;
                }
                if code == 1 {
                    let Some(i) = self.pending.take() else {
                        self.fail(GAP);
                        return;
                    };
                    if b[5] != 1
                        || b[69] != 0
                        || b[40..60] != b[104..124]
                        || b[128..160] != b[160..192]
                        || b[192..224] != b[224..256]
                        || b[256..288] != b[288..320]
                        || b[192..224] == [0; 32]
                    {
                        self.fail(MISMATCH);
                        return;
                    }
                    self.buf[BACK + i * 320..][..320].copy_from_slice(b);
                } else {
                    if self.pending.is_some() || code == 5 {
                        self.fail(UNKNOWN)
                    }
                    self.extra(e)
                }
            }
            _ => self.fail(UNKNOWN),
        }
    }
    /// Process one event only after the owner verifies the extended loss ledger.
    /// A real event substitutes the planned event at this exact sequence.
    pub fn event(
        &mut self,
        slot: &[u8; 192],
        expected: &[u8; 192],
        generation: u64,
        status: u32,
        loss: &[u8; 88],
        summary: &[u8; 2944],
        real: Option<&[u8; 512]>,
    ) {
        if self.frozen() {
            return;
        }
        let Some(i) = self.take(80, 86400) else {
            return;
        };
        let seq = i as u64 + 1;
        let t = get(slot, 32);
        let order = get(slot, 16);
        if self.pending.is_some()
            || slot != expected
            || get32(slot, 0) != 8
            || get32(slot, 4) != 1
            || get(slot, 8) != seq
            || order != self.order + 1
            || get(slot, 24) != self.base.boot
            || get(slot, 48) != self.base.config
            || t < self.base.prefix_us
            || t - self.base.prefix_us > 3760000000
            || i < 2562 && summary.iter().any(|&b| b != 0)
            || i >= 2562 && &summary[..4] != b"F1L1"
            || i < 2562 && *loss != [0; 88]
            || i >= 2562 && (get(loss, 0) != seq - 2562 || get32(loss, 16) != 5)
            || !self.generation(generation)
        {
            self.fail(MISMATCH);
            return;
        }
        if let Some(e) = real {
            if e[114] != 3 || get(e, 16) != generation || e[256..448] != slot[..] {
                self.fail(MISMATCH);
                return;
            }
            self.extra(e)
        }
        self.order = order;
        let delta = (t - self.base.prefix_us) as u32;
        if i > 0 && delta < get32(self.buf, TIMES + 4 * (i - 1))
            || i >= 60 && delta.saturating_sub(get32(self.buf, TIMES + 4 * (i - 60))) < 1000000
        {
            self.fail(LATE)
        }
        put32(self.buf, TIMES + i * 4, delta);
        let mut result = [0; 32];
        put(&mut result, 0, seq);
        put(&mut result, 8, order);
        put(&mut result, 16, generation);
        put32(&mut result, 24, status);
        self.hashes[0].update(slot);
        self.hashes[1].update(result);
        self.hashes[2].update(loss);
        let b = &mut self.buf[BLOCK + (i / 60) * 128..];
        if i % 60 == 0 {
            put(b, 0, order);
            put(b, 16, generation)
        }
        if i % 60 == 59 {
            put(b, 8, order);
            put(b, 24, generation);
            for (j, h) in self.hashes.iter_mut().enumerate() {
                b[32 + j * 32..][..32].copy_from_slice(&h.finalize_reset());
            }
        }
        self.buf[FINAL..FINAL + 2944].copy_from_slice(summary);
        self.buf[FINAL + 2944..FINAL + 3008].copy_from_slice(&loss[24..]);
    }
    pub fn tick(&mut self, now: u64) {
        if self.digest.is_some() {
            return;
        }
        let end = get(self.buf, 32);
        if end == 0 {
            if now > self.base.prefix_us + 120000000 {
                self.fail(LATE)
            }
            return;
        }
        if now < end + 2000000 {
            return;
        }
        if !self.frozen() {
            if self.pending.is_some() || self.unclosed != 0 || self.location.is_some() {
                self.fail(OPEN)
            }
            if self.last_raw != get(self.buf, 64)
                || !(1871..=1881).contains(&self.last_raw)
                || get(self.buf, 72) != 62
                || get(self.buf, 80) != 86400
            {
                self.fail(GAP)
            }
            put(self.buf, 40, end + 2000000);
        }
        if now > end + 4000000 && self.errors() & LATE == 0 {
            // No page has been served. Restart the digest over the final error mask.
            let e = self.errors();
            put32(self.buf, 152, e | LATE);
            self.hash = Sha256::new();
            self.hashed = 0;
        }
        let next = self.hashed + 16384;
        self.hash.update(&self.buf[self.hashed..next]);
        self.hashed = next;
        if next == RING_BYTES {
            self.digest = Some(self.hash.finalize_reset().into())
        }
    }
    pub fn page(&self, boot: u64, after: u64, tx: &mut [u8]) -> Result<usize, Error> {
        let hash = self.digest.ok_or(Error::Conflict)?;
        if boot != self.base.boot && (boot != 0 || after != 0) || after > 4096 {
            return Err(Error::Conflict);
        }
        let n = (4096 - after).min(63);
        let len = 128 + n as usize * 512;
        let b = tx.get_mut(..len).ok_or(Error::Busy)?;
        b[..128].fill(0);
        b[..8].copy_from_slice(&self.buf[..8]);
        for (i, v) in [self.base.boot, after, n, 4096, u64::from(self.errors())]
            .into_iter()
            .enumerate()
        {
            put(b, 8 + 8 * i, v)
        }
        b[48..80].copy_from_slice(&hash);
        b[128..].copy_from_slice(&self.buf[after as usize * 512..][..len - 128]);
        let sum = crc32c(b);
        put32(b, 80, sum);
        Ok(len)
    }
}
#[cfg(feature = "f1")]
pub mod live {
    use super::*;
    use core::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;
    static ACTIVE: AtomicBool = AtomicBool::new(false);
    static LOST: AtomicBool = AtomicBool::new(false);
    static OWNER: Mutex<Option<Ap<'static>>> = Mutex::new(None);
    pub fn active() -> bool {
        ACTIVE.load(Ordering::Acquire)
    }
    pub fn install(ap: Ap<'static>) -> bool {
        let Ok(mut o) = OWNER.try_lock() else {
            return false;
        };
        if o.is_some() {
            return false;
        }
        *o = Some(ap);
        ACTIVE.store(true, Ordering::Release);
        true
    }
    fn with<T>(f: impl FnOnce(&mut Ap<'static>) -> T) -> Option<T> {
        let Ok(mut guard) = OWNER.try_lock() else {
            LOST.store(true, Ordering::Release);
            return None;
        };
        let a = guard.as_mut()?;
        if LOST.swap(false, Ordering::AcqRel) {
            a.fail(GAP)
        }
        Some(f(a))
    }
    pub fn board() -> [u8; 6] {
        with(|a| a.base.board).unwrap_or([0; 6])
    }
    pub fn needs_source(i: u32, d: u64) -> bool {
        with(|a| a.dependency(i, d).is_none()).unwrap_or(false)
    }
    pub fn location(p: u16, i: usize) {
        with(|a| a.location(p, i));
    }
    pub fn publish(e: &[u8; 512]) {
        with(|a| a.publish(e));
    }
    pub fn event(
        slot: &[u8; 192],
        expected: &[u8; 192],
        generation: u64,
        status: u32,
        loss: &[u8; 88],
        summary: &[u8; 2944],
        real: Option<&[u8; 512]>,
    ) {
        with(|a| a.event(slot, expected, generation, status, loss, summary, real));
    }
    pub fn route(_: u64, d: u64, s: u64, source: u64, _g: u64) {
        with(|a| a.route = (d, s, source));
    }
    pub fn lost(_: u64) {
        with(|a| a.fail(GAP));
    }
    pub fn trigger(now: u64) -> bool {
        with(|a| a.trigger(now)).unwrap_or(false)
    }
    pub fn tick(now: u64) {
        with(|a| a.tick(now));
    }
    pub fn input(t: u64, s: Session, h: u16, addr: u8, b: &[u8]) -> u64 {
        with(|a| a.input(t, s, h, addr, b)).unwrap_or(0)
    }
    pub fn finish(n: u64, t: u64, g: u64, c: u8, k: Option<Metadata>) {
        with(|a| a.finish(n, t, g, c, k));
    }
    pub fn page(boot: u64, after: u64, tx: &mut [u8]) -> Result<usize, Error> {
        let guard = OWNER.try_lock().map_err(|_| Error::Busy)?;
        guard.as_ref().ok_or(Error::Conflict)?.page(boot, after, tx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec;
    fn base() -> Base {
        Base {
            boot: 5,
            prefix_us: 100,
            generation: 3,
            order: 0,
            event_seq: 0,
            dictionary: 2,
            config: 1,
            instance: [1; 24],
            board: [2; 6],
            approved: true,
            empty: true,
            bound: true,
            verified: true,
        }
    }
    const S: Session = Session {
        device: 4,
        selection: 3,
        connection: 2,
    };
    #[test]
    fn gates_and_prefix() {
        let mut bytes = vec![9; RING_BYTES];
        for b in [
            Base {
                approved: false,
                ..base()
            },
            Base {
                empty: false,
                ..base()
            },
            Base {
                bound: false,
                ..base()
            },
            Base {
                verified: false,
                ..base()
            },
        ] {
            assert!(Ap::new(&mut bytes, b).is_none());
        }
        assert_eq!(bytes[0], 9);
        let mut a = Ap::new(&mut bytes, base()).unwrap();
        assert!(!a.trigger(120000101));
        assert_ne!(a.errors(), 0);
    }
    #[test]
    fn wrong_length_and_overflow() {
        let mut bytes = vec![0; RING_BYTES];
        let mut a = Ap::new(&mut bytes, base()).unwrap();
        a.route = (4, 3, 2);
        let id = a.input(101, S, 1, 0, &[42; 14]);
        assert_eq!(id, 1);
        assert_eq!(a.buf[RAW + 119], 0);
        a.finish(id, 102, 3, 8, None);
        assert_eq!(&a.buf[RAW + 120..RAW + 134], &[42; 14]);
        assert_eq!(&a.buf[RAW + 118..RAW + 120], &[8, 4]);
        assert_eq!(a.errors(), 0);
        assert_eq!(a.input(103, S, 1, 0, &[42; 41]), 0);
        assert_ne!(a.errors(), 0);
        for n in 2..=2048 {
            assert_eq!(a.input(104, S, 1, 0, &[43; 13]), n);
        }
        assert_eq!(a.input(104, S, 1, 0, &[44; 13]), 0);
        assert_eq!(a.buf[RAW + 120], 42);
    }
    #[test]
    fn event_capacity_loss_boundary_and_extra_limits() {
        let mut bytes = vec![0; RING_BYTES];
        let mut a = Ap::new(&mut bytes, base()).unwrap();
        let mut summary = [0; 2944];
        let mut loss = [0; 88];
        let mut slot = [0; 192];
        put32(&mut slot, 0, 8);
        put32(&mut slot, 4, 1);
        put(&mut slot, 24, 5);
        put(&mut slot, 48, 1);
        slot[61] = 1;
        slot[62] = 128;
        for n in 1..=86400 {
            put(&mut slot, 8, n);
            put(&mut slot, 16, n);
            put(&mut slot, 32, 100 + ((n - 1) / 60) * 1000000);
            if n > 2562 {
                put(&mut loss, 0, n - 2562);
                put32(&mut loss, 16, 5);
                summary[..4].copy_from_slice(b"F1L1");
            }
            a.event(&slot, &slot, 3 + n, 41, &loss, &summary, None);
        }
        assert_eq!(a.errors(), 0);
        assert_eq!(get(a.buf, BLOCK + 1439 * 128 + 8), 86400);
        assert_eq!(get(a.buf, BLOCK + 1439 * 128 + 24), 86403);
        assert_eq!(get(&loss, 0), 83838);
        let before = Sha256::digest(&a.buf[TIMES..FINAL]);
        a.event(&slot, &slot, 86404, 41, &loss, &summary, None);
        assert_eq!(a.errors(), FULL);
        assert_eq!(before, Sha256::digest(&a.buf[TIMES..FINAL]));
        for i in 0..128 {
            a.extra(&[i as u8; 512]);
        }
        a.extra(&[255; 512]);
        assert_eq!(get(a.buf, 88), 128);
        assert_eq!(a.buf[EXTRA + 16], 0);
        for i in 0..64 {
            assert_eq!(a.take(72, 64), Some(i))
        }
        assert_eq!(a.take(72, 64), None);
    }
    #[test]
    fn immutable_pages_and_tail() {
        let mut bytes = vec![0; RING_BYTES];
        let mut tx = vec![0; 32768];
        let mut a = Ap::new(&mut bytes, base()).unwrap();
        assert!(a.trigger(200));
        let end = 3640000200;
        assert_eq!(a.input(end, S, 1, 0, &[1]), 1);
        assert_eq!(a.input(end + 1, S, 1, 0, &[1]), 0);
        assert_eq!(a.page(0, 0, &mut tx), Err(Error::Conflict));
        for i in 0..128 {
            a.tick(end + 2000000 + i);
        }
        assert!(a.errors() & 8 != 0);
        assert_eq!(a.page(6, 0, &mut tx), Err(Error::Conflict));
        assert_eq!(a.page(0, 1, &mut tx), Err(Error::Conflict));
        let mut saved = vec![];
        for i in (0..4096).step_by(63) {
            let n = a.page(if i == 0 { 0 } else { 5 }, i, &mut tx).unwrap();
            let sum = get32(&tx, 80);
            put32(&mut tx, 80, 0);
            assert_eq!(crc32c(&tx[..n]), sum);
            saved.extend_from_slice(&tx[128..n]);
        }
        assert_eq!(saved, a.buf);
        assert_eq!(&tx[48..80], &Sha256::digest(&saved)[..]);
        assert_eq!(a.page(5, 4096, &mut tx), Ok(128));
        a.finish(1, end + 3000000, 3, 1, None);
        assert_eq!(saved, a.buf);
    }
}
