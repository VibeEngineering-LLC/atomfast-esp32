//! AFO1 single-owner observer. Neither allocation nor publication waits for
//! a station, a socket, a flash read or a remote acknowledgement.
use atomfast_core::{
    batch::crc32c,
    decoder::{CHARACTERISTIC, SERVICE},
};

pub const RING_BYTES: usize = 4096 * 512;
pub const TX_BYTES: usize = 32768;
const COUNT: u64 = 4096;
const SLOT: usize = 512;
const CHUNK: usize = 384;
const HEAD: usize = 128;
// Leave 10 ms to the control owner for the final sweep and marker writes.
const FILL_US: u64 = 190_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Busy,
    Conflict,
}
#[derive(Clone, Copy, Default)]
#[repr(C)]
struct Range {
    first: u64,
    boot: u64,
    deadline: u64,
    count: u16,
    state: u8,
    reason: u8,
    done: u32,
}
const _: () = assert!(core::mem::size_of::<Range>() == 32);
const FILL: u8 = 1;
const READY: u8 = 2;
const CANCELLED: u8 = 3;
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Ticket {
    first: u64,
    boot: u64,
}

/// The caller supplies one exclusively borrowed PSRAM allocation. Hold the
/// owner in internal memory, including when PSRAM is temporarily unavailable.
pub struct Observer<'a> {
    #[cfg(feature = "f1")]
    route: (u64, u64, u64),
    board: Option<[u8; 6]>,
    #[cfg(feature = "f1")]
    source_sent: [u64; crate::catalog::MAX],
    #[cfg(feature = "f1")]
    delta: Option<records::Delta>,
    #[cfg(feature = "f1")]
    clock_sent: u32,
    ring: &'a mut [u8],
    ranges: [Range; 64],
    instance: [u8; 24],
    boot: u64,
    generation: u64,
    published: u64,
    allocated: u64,
    inputs: u64,
    missed: u64,
    last_us: u64,
    lost_interval: Option<(u64, u64)>,
    enabled: bool,
    overflow: bool,
}
const _: () = assert!(core::mem::size_of::<Observer<'static>>() <= 4096);
fn put(b: &mut [u8], i: usize, v: u64) {
    b[i..i + 8].copy_from_slice(&v.to_le_bytes())
}
fn wide(b: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(b[i..i + 8].try_into().unwrap())
}
fn at(n: u64) -> usize {
    ((n - 1) % COUNT) as usize * SLOT
}

impl<'a> Observer<'a> {
    pub fn new(buf: &'a mut [u8], instance: [u8; 24], boot: u64, generation: u64) -> Option<Self> {
        if buf.len() != RING_BYTES
            || instance == [0; 24]
            || instance == [255; 24]
            || boot == 0
            || generation == 0
            || generation == u64::MAX
        {
            return None;
        }
        buf.fill(0);
        Some(Self {
            #[cfg(feature = "f1")]
            route: (0, 0, 0),
            board: None,
            #[cfg(feature = "f1")]
            source_sent: [0; crate::catalog::MAX],
            #[cfg(feature = "f1")]
            delta: None,
            #[cfg(feature = "f1")]
            clock_sent: 0,
            ring: buf,
            ranges: [Range::default(); 64],
            instance,
            boot,
            generation,
            published: 0,
            allocated: 0,
            inputs: 0,
            missed: 0,
            last_us: 0,
            lost_interval: None,
            enabled: false,
            overflow: false,
        })
    }
    /// First installation only: registration publishes one new root, then
    /// BASE-C 3 enables observation without an additional write.
    pub fn enable(&mut self, generation: u64) -> bool {
        if self.enabled || self.generation.checked_add(1) != Some(generation) {
            return false;
        }
        self.generation = generation;
        self.enabled = true;
        true
    }
    pub fn set_board(&mut self, board: [u8; 6]) -> bool {
        if self.board.is_some() || self.allocated != 0 || board == [0; 6] || board == [255; 6] {
            return false;
        }
        self.board = Some(board);
        true
    }
    pub fn ready(&self) -> bool {
        self.enabled && !self.overflow && self.missed == 0
    }
    /// Can be called with the cache disabled. No PSRAM dereference.
    pub fn unavailable(&mut self, n: u64, now: u64) {
        if n == 0 {
            return;
        }
        if let Some(v) = self.missed.checked_add(n) {
            self.missed = v
        } else {
            self.overflow = true;
            self.missed = u64::MAX
        }
        let t = self.lost_interval.get_or_insert((now, now));
        t.0 = t.0.min(now);
        t.1 = t.1.max(now);
    }
    pub fn lost_interval(&self) -> Option<(u64, u64)> {
        self.lost_interval
    }
    fn release(&mut self) {
        while let Some(want) = self.published.checked_add(1) {
            let Some(d) = self
                .ranges
                .iter_mut()
                .find(|d| d.first == want && matches!(d.state, READY | CANCELLED))
            else {
                return;
            };
            self.published = d.first + (d.count as u64 - 1);
            *d = Range::default();
        }
    }
    fn abort(&mut self, index: usize, reason: u8, now: u64) {
        let d = self.ranges[index];
        let last = d.first + (d.count as u64 - 1);
        for n in d.first..=last {
            let b = &mut self.ring[at(n)..at(n) + SLOT];
            b.fill(0);
            put(b, 0, n);
            put(b, 8, d.first);
            b[104] = 16;
            b[112] = 16;
            b[114] = 7;
            b[116] = reason;
            b[124] = 8;
            put(b, 128, d.first);
            put(b, 136, last);
        }
        self.unavailable(d.count as u64, now);
        self.ranges[index].state = CANCELLED;
        self.ranges[index].reason = reason;
        self.release();
    }
    /// Call every control turn (at most 10 ms apart during observation),
    /// also before reservations, bounded fragment copies and page selection.
    pub fn tick(&mut self, now: u64) -> bool {
        if !self.enabled || self.overflow {
            return false;
        }
        if now < self.last_us {
            self.overflow = true;
            return false;
        }
        self.last_us = now;
        for i in 0..64 {
            let d = self.ranges[i];
            if d.state == FILL && now >= d.deadline {
                self.abort(i, 2, now)
            }
        }
        true
    }
    fn find(&self, t: Ticket) -> Option<usize> {
        self.ranges
            .iter()
            .position(|d| d.state == FILL && t.first == d.first && t.boot == d.boot)
    }
    pub fn cancel(&mut self, t: Ticket, reason: u8, now: u64) -> bool {
        if !matches!(reason, 1 | 3) || !self.tick(now) {
            return false;
        }
        let Some(i) = self.find(t) else { return false };
        self.abort(i, reason, now);
        true
    }
    fn reserve(&mut self, now: u64, total: usize) -> Option<Ticket> {
        let count = total.div_ceil(CHUNK).max(1) as u64;
        if !self.tick(now) {
            return None;
        }
        let (Some(last), Some(deadline)) =
            (self.allocated.checked_add(count), now.checked_add(FILL_US))
        else {
            self.unavailable(count, now);
            self.overflow = true;
            return None;
        };
        let free = self.ranges.iter().position(|d| d.state == 0);
        if free.is_none() || last - self.published > COUNT {
            self.unavailable(count, now);
            return None;
        }
        let first = self.allocated + 1;
        self.ranges[free?] = Range {
            first,
            boot: self.boot,
            deadline,
            count: count as u16,
            state: FILL,
            reason: 0,
            done: 0,
        };
        self.allocated = last;
        Some(Ticket {
            first,
            boot: self.boot,
        })
    }
    /// Reserve and write the identity of an input before the BLE decoder.
    /// Notification fragments are copied by input_part with a fresh timestamp.
    pub fn begin_input(
        &mut self,
        now: u64,
        source: u64,
        device: u64,
        selection: u64,
        connection: u64,
        handle: u16,
        address_type: u8,
        version: u8,
        bytes: u16,
    ) -> Option<Ticket> {
        if !self.enabled || self.overflow {
            return None;
        }
        let Some(n) = self.inputs.checked_add(1) else {
            self.overflow = true;
            return None;
        };
        self.inputs = n;
        let total = 40 + bytes as usize;
        let t = self.reserve(now, total)?;
        let b = &mut self.ring[at(t.first)..at(t.first) + SLOT];
        b.fill(0);
        for (i, v) in [
            t.first,
            t.first,
            self.generation,
            n,
            now,
            device,
            selection,
            connection,
            source,
        ]
        .into_iter()
        .enumerate()
        {
            put(b, i * 8, v)
        }
        b[104..108].copy_from_slice(&(total as u32).to_le_bytes());
        b[114] = 1;
        b[124] = 1;
        if handle != 0 {
            b[128..144].copy_from_slice(&SERVICE.to_be_bytes());
            b[144..160].copy_from_slice(&CHARACTERISTIC.to_be_bytes());
        } else {
            b[116] = 1
        }
        b[160..162].copy_from_slice(&handle.to_le_bytes());
        b[162] = version;
        b[163] = address_type;
        b[164..166].copy_from_slice(&bytes.to_le_bytes());
        Some(t)
    }
    pub fn input_part(&mut self, t: Ticket, part: u32, payload: &[u8], now: u64) -> bool {
        if !self.tick(now) {
            return false;
        }
        let Some(i) = self.find(t) else { return false };
        let d = self.ranges[i];
        let first = at(d.first);
        let total =
            u32::from_le_bytes(self.ring[first + 104..first + 108].try_into().unwrap()) as usize;
        if d.done != part
            || total < 40
            || total > 65575
            || total.div_ceil(CHUNK) != d.count as usize
        {
            self.abort(i, 1, now);
            return false;
        }
        let offset = part as usize * CHUNK;
        let len = (total - offset).min(CHUNK);
        let skip = if part == 0 { 40 } else { 0 };
        if payload.len() != len - skip {
            self.abort(i, 1, now);
            return false;
        }
        let n = d.first + part as u64;
        let start = at(n);
        if part > 0 {
            self.ring.copy_within(first..first + 128, start);
            self.ring[start + 128..start + SLOT].fill(0);
        }
        let b = &mut self.ring[start..start + SLOT];
        put(b, 0, n);
        b[108..112].copy_from_slice(&(offset as u32).to_le_bytes());
        b[112..114].copy_from_slice(&(len as u16).to_le_bytes());
        b[128 + skip..128 + len].copy_from_slice(payload);
        self.ranges[i].done += 1;
        if self.ranges[i].done == u32::from(d.count) {
            b[124] |= 8;
            self.ranges[i].state = READY;
            self.release()
        }
        true
    }
    /// Short notification fast path, never silently truncates a payload.
    pub fn capture(
        &mut self,
        now: u64,
        source: u64,
        device: u64,
        selection: u64,
        connection: u64,
        handle: u16,
        address_type: u8,
        version: u8,
        payload: &[u8],
    ) -> Option<u64> {
        if payload.len() > 344 {
            self.unavailable((payload.len() + 40).div_ceil(CHUNK) as u64, now);
            return None;
        }
        let t = self.begin_input(
            now,
            source,
            device,
            selection,
            connection,
            handle,
            address_type,
            version,
            payload.len() as u16,
        )?;
        self.input_part(t, 0, payload, now).then_some(self.inputs)
    }
    /// Keep the original session even if the selected device has changed.
    /// A stale ticket never borrows the identity of a replacement slot.
    #[cfg(feature = "f1")]
    fn complete(
        &mut self,
        first: u64,
        now: u64,
        code: u8,
        key: Option<atomfast_core::raw::Metadata>,
    ) -> bool {
        if first == 0 {
            return false;
        }
        let src = at(first);
        let b = &self.ring[src..src + HEAD];
        if first <= self.allocated.saturating_sub(COUNT)
            || wide(b, 0) != first
            || b[114] != 1
            || wide(b, 8) != first
            || code > 14
            || (code == 0) != key.is_some()
            || key.is_some_and(|k| {
                k.instance != self.instance
                    || k.boot != self.boot
                    || k.source_id != wide(b, 64)
                    || !k.valid
            })
        {
            self.unavailable(1, now);
            return false;
        }
        let Some(t) = self.reserve(now.max(self.last_us), 0) else {
            return false;
        };
        let Some(i) = self.find(t) else { return false };
        let dst = at(t.first);
        self.ring.copy_within(src + 24..src + 72, dst + 24);
        let b = &mut self.ring[dst..dst + SLOT];
        b[72..].fill(0);
        put(b, 0, t.first);
        put(b, 8, t.first);
        put(b, 16, self.generation);
        put(b, 32, now);
        b[114] = 2;
        b[116] = code;
        b[124] = 9;
        if let Some(k) = key {
            put(b, 72, k.seq);
            put(b, 80, k.registration_order);
            put(b, 88, k.boot);
            b[96..100].copy_from_slice(&k.stream.to_le_bytes());
            b[100..104].copy_from_slice(&k.version.to_le_bytes());
            b[115] = 1;
            b[124] |= 2;
        }
        self.ranges[i].state = READY;
        self.release();
        true
    }
    /// Copy a stable prefix under single ownership. Return only the populated
    /// bytes. Authorization and HTTP dispatch belong to the station owner.
    pub fn page(
        &mut self,
        boot: u64,
        after: u64,
        now: u64,
        tx: &mut [u8],
        finish: impl FnOnce() -> (u64, u64),
    ) -> Result<usize, Error> {
        if tx.len() < TX_BYTES || !self.enabled {
            return Err(Error::Busy);
        }
        if (boot != self.boot && (boot != 0 || after != 0)) || after > self.published {
            return Err(Error::Conflict);
        }
        if !self.tick(now) && !self.overflow {
            return Err(Error::Busy);
        }
        let first = self.allocated.saturating_sub(COUNT) + 1;
        let cursor = after.max(first - 1);
        let count = self.published.saturating_sub(cursor).min(63) as usize;
        let len = HEAD + count * SLOT;
        tx[..HEAD].fill(0);
        tx[..4].copy_from_slice(b"AFO1");
        tx[4] = 1;
        tx[6] = count as u8;
        tx[8..32].copy_from_slice(&self.instance);
        let returned = if count == 0 { 0 } else { cursor + 1 };
        for (i, v) in [self.boot, first, self.published, returned, self.generation]
            .into_iter()
            .enumerate()
        {
            put(tx, 32 + i * 8, v)
        }
        for i in 0..count {
            let n = cursor + i as u64 + 1;
            let src = &self.ring[at(n)..at(n) + SLOT];
            if wide(src, 0) != n {
                return Err(Error::Conflict);
            }
            let out = HEAD + i * SLOT;
            tx[out..out + SLOT].copy_from_slice(src);
            if tx[out..out + SLOT] != *src || wide(src, 0) != n {
                return Err(Error::Conflict);
            }
        }
        let (end, generation) = finish();
        if end < now || generation < self.generation {
            return Err(Error::Conflict);
        }
        put(tx, 72, generation);
        put(tx, 80, end);
        put(tx, 88, self.missed);
        put(tx, 96, self.inputs);
        tx[104] = u8::from(after < first - 1)
            | (u8::from(generation != self.generation) << 1)
            | (u8::from(self.missed != 0) << 2)
            | (u8::from(self.overflow) << 3);
        put(tx, 112, self.allocated);
        put(tx, 120, now);
        let crc = crc32c(&tx[..len]);
        tx[108..112].copy_from_slice(&crc.to_le_bytes());
        Ok(len)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::vec;
    #[cfg(feature = "f1")]
    #[test]
    fn ingress_page_for_station() {
        use atomfast_core::{
            decoder::{decode, Session},
            ledger::Reading,
            raw::{self, Metadata, RawSlot, Timestamp},
        };
        let mut b = vec![0; RING_BYTES];
        let mut tx = vec![0; TX_BYTES];
        let mut o = Observer::new(&mut b, [b'I'; 24], 1, 1).unwrap();
        assert!(o.enable(2));
        let session = Session {
            device: 7,
            selection: 8,
            connection: 9,
        };
        for (index, len) in [12, 14, 13].into_iter().enumerate() {
            let now = 10 + 10 * index as u64;
            let bytes = &[0u8; 14][..len];
            let first = o.allocated + 1;
            assert_eq!(
                o.capture(now, 11, 7, 8, 9, 42, 0, 1, bytes),
                Some(index as u64 + 1)
            );
            let frame = crate::ble_frame::Frame::capture(session, now, 42, bytes);
            let (code, key) = match decode(Some(session), frame.notification()) {
                Err(e) => (crate::afm_store::ingress_log::rejection(e), None),
                Ok(value) => {
                    let reading = Reading {
                        session,
                        at_us: now,
                        value,
                    };
                    let meta = Metadata {
                        instance: [b'I'; 24],
                        dictionary_index: 1,
                        stream: 1,
                        version: 1,
                        seq: 1,
                        registration_order: 1,
                        boot: 1,
                        timestamp: Timestamp::Unknown,
                        config_revision: 1,
                        valid: true,
                        session: 1,
                        source_id: 11,
                        interval_us: 0,
                        sample_flags: 0,
                    };
                    let saved = RawSlot::from_reading(meta, &reading)
                        .encode(&reading)
                        .unwrap();
                    let checked = raw::decode(&saved).unwrap();
                    checked.verify_reading(&reading).unwrap();
                    (0, Some(checked.meta))
                }
            };
            assert_eq!(code, if len == 13 { 0 } else { 8 });
            assert!(o.complete(first, now + 1, code, key));
        }
        let len = o.page(0, 0, 40, &mut tx, || (41, 2)).unwrap();
        assert_eq!(len, 128 + 6 * SLOT);
        for (i, n) in [12, 14, 13].into_iter().enumerate() {
            let e = &tx[128 + i * 2 * SLOT..];
            assert_eq!(
                (e[114], e[164], e[512 + 114], e[512 + 116]),
                (1, n, 2, if n == 13 { 0 } else { 8 })
            );
            assert_eq!(wide(e, 24), wide(e, SLOT + 24));
        }
        let save = |name: &str, data: &[u8]| {
            if let Some(dir) = std::env::var_os("AF_F1_VECTOR_DIR") {
                std::fs::write(std::path::Path::new(&dir).join(name), data).unwrap();
            }
        };
        save("afo1.bin", &tx[..len]);
        let t = o.begin_input(50, 11, 7, 8, 9, 42, 0, 1, 13).unwrap();
        assert!(o.cancel(t, 1, 51));
        let len = o.page(1, 6, 60, &mut tx, || (61, 2)).unwrap();
        assert_eq!((tx[104], tx[128 + 114], wide(&tx, 88)), (4, 7, 1));
        save("afo1-gap.bin", &tx[..len]);
    }
    #[cfg(feature = "f1")]
    #[test]
    fn live_fragments_and_lost_before_registration() {
        let ring = std::boxed::Box::leak(vec![0; RING_BYTES].into_boxed_slice());
        let mut tx = vec![0; TX_BYTES];
        assert!(live::install(start(ring)));
        let session = atomfast_core::decoder::Session {
            device: 7,
            selection: 8,
            connection: 9,
        };
        live::route(1, 7, 8, 11, 2);
        let first = live::input(2, session, 42, 0, false, &[3; 345], || 3);
        assert_eq!(first, 1);
        live::finish(first, 4, 2, 12, None);
        let size = live::page(0, 0, 5, &mut tx, || (6, 2)).unwrap();
        assert_eq!(size, HEAD + 3 * SLOT);
        let a = &tx[HEAD..];
        assert_eq!((wide(a, 64), a[116], a[160]), (11, 1, 42));
        assert_eq!(&a[128..160], &[0; 32]);
        assert_eq!(&a[168..512], &[3; 344]);
        assert_eq!(a[SLOT + 128], 3);
        assert_eq!((wide(a, 2 * SLOT + 24), a[2 * SLOT + 116]), (1, 12));
        let ticket = live::input(7, session, 42, 0, true, &[0; 13], || 8);
        live::finish(ticket, 9, 2, 0, None);
        assert_eq!(live::page(1, 3, 10, &mut tx, || (11, 2)), Ok(HEAD + SLOT));
        assert_eq!((wide(&tx, 88), tx[104]), (1, 4));
    }
    fn get(b: &[u8], at: usize) -> u64 {
        u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
    }
    fn start(buf: &mut [u8]) -> Observer<'_> {
        let mut o = Observer::new(buf, [1; 24], 1, 1).unwrap();
        assert!(o.enable(2));
        o
    }
    #[test]
    fn first_page_requires_registration_and_consistent_clock() {
        let mut b = vec![255; RING_BYTES];
        let mut tx = vec![255; TX_BYTES];
        assert!(Observer::new(&mut b[1..], [1; 24], 1, 1).is_none());
        let mut o = Observer::new(&mut b, [1; 24], 1, 1).unwrap();
        assert_eq!(o.page(0, 0, 0, &mut tx, || (1, 1)), Err(Error::Busy));
        assert!(!o.enable(1));
        assert!(o.enable(2));
        assert!(!o.enable(2));
        assert_eq!(o.page(0, 0, 10, &mut tx, || (11, 2)), Ok(128));
        assert_eq!(&tx[..8], b"AFO1\x01\0\0\0");
        assert_eq!(
            (get(&tx, 32), get(&tx, 40), get(&tx, 48), get(&tx, 56)),
            (1, 1, 0, 0)
        );
        assert_eq!(
            (get(&tx, 64), get(&tx, 72), get(&tx, 80), get(&tx, 120)),
            (2, 2, 11, 10)
        );
        let crc = u32::from_le_bytes(tx[108..112].try_into().unwrap());
        tx[108..112].fill(0);
        assert_eq!(crc, crc32c(&tx[..128]));
        assert_eq!(o.page(2, 0, 20, &mut tx, || (21, 2)), Err(Error::Conflict));
        assert_eq!(o.page(1, 1, 20, &mut tx, || (21, 2)), Err(Error::Conflict));
        assert_eq!(o.page(0, 0, 20, &mut tx, || (19, 2)), Err(Error::Conflict));
    }
    #[test]
    fn cancelled_head_publishes_contiguous_prefix_without_stale_writes() {
        let mut b = vec![0; RING_BYTES];
        let mut tx = vec![0; TX_BYTES];
        let mut o = start(&mut b);
        let input = o.begin_input(1, 1, 1, 1, 1, 1, 0, 1, 400).unwrap();
        assert!(o.input_part(input, 0, &[9; 344], 2));
        assert!(o.capture(3, 1, 1, 1, 1, 1, 0, 1, &[4; 13]).is_some());
        assert_eq!(o.page(0, 0, 4, &mut tx, || (5, 2)), Ok(128));
        assert_eq!((get(&tx, 48), get(&tx, 112)), (0, 3));
        assert_eq!(
            o.page(0, 0, 200001, &mut tx, || (200002, 2)),
            Ok(128 + 3 * 512)
        );
        assert_eq!((get(&tx, 48), get(&tx, 88), tx[104]), (3, 2, 4));
        for at in [128, 640] {
            assert_eq!((tx[at + 114], tx[at + 116], tx[at + 124]), (7, 2, 8));
            assert_eq!((get(&tx, at + 128), get(&tx, at + 136)), (1, 2));
            assert!(tx[at + 144..at + 512].iter().all(|&x| x == 0));
        }
        assert!(!o.input_part(input, 1, &[8; 56], 200003));
        assert!(!o.cancel(input, 1, 200004));
        assert_eq!(tx[1152 + 114], 1);
    }
    #[test]
    fn station_absent_does_not_stop_producer() {
        let mut b = vec![0; RING_BYTES];
        let mut tx = vec![0; TX_BYTES];
        let mut o = start(&mut b);
        for n in 1..=4097 {
            assert_eq!(o.capture(n, 1, 1, 1, 1, 1, 0, 1, &[7; 14]), Some(n));
            if n == 64 {
                assert_eq!(o.page(0, 0, n, &mut tx, || (n, 2)), Ok(32384));
                assert_eq!(o.page(1, 63, n, &mut tx, || (n, 2)), Ok(640));
                assert_eq!((get(&tx, 128), tx[128 + 128 + 36]), (64, 14));
            }
        }
        assert_eq!(o.page(0, 0, 4100, &mut tx, || (4101, 2)), Ok(32384));
        assert_eq!(
            (get(&tx, 40), get(&tx, 48), get(&tx, 56), tx[104]),
            (2, 4097, 2, 1)
        );
    }
}

#[cfg(feature = "f1")]
pub(crate) mod records;
#[cfg(feature = "f1")]
pub mod live {
    use super::*;
    #[cfg(any(test, target_os = "espidf"))]
    use crate::f1_ap::live as ap;
    use core::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Mutex;
    type Owner = Mutex<Option<Observer<'static>>>;
    #[cfg(not(test))]
    static OWNER: Owner = Mutex::new(None);
    #[cfg(test)]
    std::thread_local! {
        // Each synthetic board has a separate journal and ring.
        static OWNER: Owner = const { Mutex::new(None) };
    }
    fn owner<T>(op: impl FnOnce(&Owner) -> T) -> T {
        #[cfg(test)]
        {
            OWNER.with(op)
        }
        #[cfg(not(test))]
        {
            op(&OWNER)
        }
    }
    static MISSED: AtomicU32 = AtomicU32::new(0);
    pub fn install(o: Observer<'static>) -> bool {
        owner(|state| {
            let Ok(mut slot) = state.try_lock() else {
                return false;
            };
            if !o.ready() || slot.is_some() {
                return false;
            }
            *slot = Some(o);
            true
        })
    }
    pub(super) fn with<T>(
        now: u64,
        lost: u32,
        operation: impl FnOnce(&mut Observer<'static>) -> T,
    ) -> Option<T> {
        owner(|state| {
            let Ok(mut slot) = state.try_lock() else {
                let _ = MISSED.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                    Some(n.saturating_add(lost))
                });
                return None;
            };
            let o = slot.as_mut()?;
            let missing = MISSED.swap(0, Ordering::Relaxed);
            if missing == u32::MAX {
                o.overflow = true
            }
            o.unavailable(missing.into(), now);
            Some(operation(o))
        })
    }
    pub(crate) fn routed(now: u64, s: atomfast_core::decoder::Session) -> bool {
        with(now, 0, |o| {
            o.route.0 == s.device && o.route.1 == s.selection && o.route.2 != 0
        })
        .unwrap_or(false)
    }
    pub fn route(now: u64, device: u64, selection: u64, source: u64, generation: u64) {
        #[cfg(any(test, target_os = "espidf"))]
        if ap::active() {
            return ap::route(now, device, selection, source, generation);
        }
        let _ = with(now, 0, |o| {
            o.route = (device, selection, source);
            if generation > o.generation {
                // Keep the last proven root: a poll is not evidence of a commit.
                if o.missed == 0 {
                    o.unavailable(1, now);
                }
            }
        });
    }
    pub fn lost(now: u64) {
        #[cfg(any(test, target_os = "espidf"))]
        if ap::active() {
            return ap::lost(now);
        }
        let _ = with(now, 1, |o| o.unavailable(1, now));
    }
    pub fn input(
        at_us: u64,
        session: atomfast_core::decoder::Session,
        handle: u16,
        address_type: u8,
        bound: bool,
        bytes: &[u8],
        clock: impl Fn() -> u64,
    ) -> u64 {
        #[cfg(any(test, target_os = "espidf"))]
        if ap::active() {
            if !bound {
                ap::lost(at_us);
                return 0;
            }
            return ap::input(at_us, session, handle, address_type, bytes);
        }
        let Ok(size) = u16::try_from(bytes.len()) else {
            lost(at_us);
            return 0;
        };
        let count = (bytes.len() + 40).div_ceil(CHUNK) as u32;
        let Some(ticket) = with(at_us, count, |o| {
            let (device, selection, source) = o.route;
            let source = if device == session.device && selection == session.selection {
                source
            } else {
                0
            };
            let t = o.begin_input(
                at_us.max(o.last_us),
                source,
                session.device,
                session.selection,
                session.connection,
                if bound { handle } else { 0 },
                address_type,
                1,
                size,
            )?;
            let start = at(t.first);
            put(o.ring, start + 32, at_us);
            o.ring[start + 160..start + 162].copy_from_slice(&handle.to_le_bytes());
            Some(t)
        })
        .flatten() else {
            return 0;
        };
        let mut rest = bytes;
        for part in 0..count {
            let take = rest.len().min(if part == 0 { 344 } else { 384 });
            let now = clock();
            if with(now, 0, |o| {
                o.input_part(ticket, part, &rest[..take], now.max(o.last_us))
            }) != Some(true)
            {
                // A contested copy remains reserved until the timed cancellation.
                return 0;
            }
            rest = &rest[take..];
        }
        ticket.first
    }
    pub fn finish(
        first: u64,
        now: u64,
        generation: u64,
        code: u8,
        key: Option<atomfast_core::raw::Metadata>,
    ) {
        if first == 0 {
            return;
        }
        #[cfg(any(test, target_os = "espidf"))]
        if ap::active() {
            return ap::finish(first, now, generation, code, key);
        }
        let _ = with(now, 1, |o| {
            if generation > o.generation {
                // Keep the last proven root: a poll is not evidence of a commit.
                if o.missed == 0 {
                    o.unavailable(1, now);
                }
            }
            o.complete(first, now.max(o.last_us), code, key)
        });
    }
    pub fn tick(now: u64) {
        #[cfg(any(test, target_os = "espidf"))]
        if ap::active() {
            return ap::tick(now);
        }
        let _ = with(now, 0, |o| o.tick(now.max(o.last_us)));
    }
    pub fn page(
        boot: u64,
        after: u64,
        now: u64,
        tx: &mut [u8],
        finish: impl FnOnce() -> (u64, u64),
    ) -> Result<usize, Error> {
        with(now, 0, |o| {
            if now < o.last_us {
                Err(Error::Busy)
            } else {
                o.page(boot, after, now, tx, finish)
            }
        })
        .ok_or(Error::Busy)?
    }
}
