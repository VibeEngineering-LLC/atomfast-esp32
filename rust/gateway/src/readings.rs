//! Local raw stream 1. One append-only cut with bounded work per owner turn.
//! Unavailable sequence numbers stay gaps, never synthesized measurements.
use super::{registration, Flash, Journal, Page};
use crate::{
    afm_store::{status, Descriptor, DESCRIPTOR},
    http::Writer,
};
use atomfast_core::raw::{self, Timestamp, SLOT_SIZE};
use core::fmt::{self, Write};

const N: usize = 64;
// Use only the empty slots in the HTTP scratch buffer. Byte 24 stays
// zero so an interval can never be decoded as an instrument reading.
#[derive(Default)]
pub(crate) struct Evictions {
    next: usize,
    done: bool,
    mask: u64,
}
impl Evictions {
    pub(crate) fn step<F: Flash>(
        &mut self,
        store: &mut crate::afm_store::Store<'_, F>,
        first: u64,
        last: u64,
        slots: &mut [[u8; SLOT_SIZE]],
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<bool, u16> {
        if self.done {
            return Ok(true);
        }
        if last == 0 || slots[..=(last - first) as usize].iter().all(|r| r[24] != 0) {
            self.done = true;
            return Ok(true);
        }
        let (totals, rows) = store
            .loss_block(self.next, d, p)
            .map_err(|_| 503u16)?
            .ok_or(409u16)?;
        self.next += 1;
        self.done =
            totals.lost == 0 || self.next * crate::afm_store::loss_store::ROWS >= totals.count();
        for v in rows {
            if v.stream != 1 || !(first..=last).contains(&v.first) {
                continue;
            }
            let i = (v.first - first) as usize;
            let bit = 1u64 << i;
            if slots[i][24] != 0 || self.mask & bit != 0 {
                return Err(503);
            }
            slots[i][64..128].copy_from_slice(&v.encode().ok_or(503u16)?);
            self.mask |= bit;
        }
        Ok(self.done)
    }
    pub(crate) fn write(&self, w: &mut Writer<'_>, slots: &[[u8; SLOT_SIZE]]) -> fmt::Result {
        w.write_char('[')?;
        let mut bits = self.mask;
        while bits != 0 {
            let i = bits.trailing_zeros() as usize;
            let v = atomfast_core::loss::Interval::decode(
                slots[i][64..128].try_into().map_err(|_| fmt::Error)?,
            )
            .ok_or(fmt::Error)?;
            if bits != self.mask {
                w.write_char(',')?
            }
            write!(
                w,
                r#"{{"id":"{}","seq":"{}","revision":{},"boot":"{}","mono_us":"{}"}}"#,
                v.id(),
                v.first,
                v.version,
                v.boot,
                v.start_us
            )?;
            bits &= bits - 1;
        }
        w.write_char(']')
    }
}
pub struct Readings {
    evictions: Evictions,
    generation: u64,
    render_generation: u64,
    retries: u8,
    pages: u16,
    next: u16,
    before: Option<u64>,
    first: u64,
    last: u64,
    cursor: usize,
    count: usize,
    used: usize,
    instance: [u8; 24],
    boot: u64,
}
fn before(path: &str) -> Option<Option<u64>> {
    if path == "/api/v1/readings" {
        return Some(None);
    }
    let v = path.strip_prefix("/api/v1/readings?before=")?;
    if v.is_empty() || v.len() > 20 || !v.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    v.parse().ok().filter(|n| *n != 0).map(Some)
}
fn row(w: &mut Writer<'_>, r: raw::RawSlot, delivery: status::State) -> fmt::Result {
    let m = r.meta;
    let sample = r.sample().ok_or(fmt::Error)?;
    let (kind, time) = match m.timestamp {
        Timestamp::Unknown => ("unknown", None),
        Timestamp::Rtc(t) => ("rtc", Some(t)),
        Timestamp::Ntp(t) => ("ntp", Some(t)),
        Timestamp::Browser(t) => ("browser", Some(t)),
        Timestamp::Derived(t) => ("derived", Some(t)),
    };
    // Use decimal strings for wide counters. A browser Number cannot
    // distinguish adjacent sequence numbers above 2^53.
    write!(
        w,
        r#"{{"seq":"{}","revision":{},"boot":"{}","session":"{}","source":"{}","mono_us":"{}","time_quality":"{}","utc_us":"#,
        m.seq, m.version, m.boot, m.session, m.source_id, r.mono_us, kind
    )?;
    if let Some(t) = time {
        write!(w, r#""{t}""#)?
    } else {
        w.write_str("null")?
    }
    write!(
        w,
        r#","flags":{},"dose_msv":{},"rate_usvh":{},"pulses_2s":{},"cps":{},"temp_c":{},"battery_pct":"#,
        sample.flags,
        sample.dose_msv,
        sample.rate_usvh,
        sample.pulses_2s,
        sample.cps,
        sample.temp_c
    )?;
    if let Some(v) = sample.battery_pct {
        write!(w, "{v}")?
    } else {
        w.write_str("null")?
    }
    write!(w, r#","delivery":{}}}"#, delivery as u8)
}
impl<F: Flash> Journal<'_, F> {
    pub(super) fn read_step(
        &mut self,
        job: &mut Option<Readings>,
        path: &str,
        p: &mut Page,
        dst: &mut [u8],
    ) -> Result<Option<usize>, u16> {
        let limit = before(path).ok_or(400u16)?;
        if !self.settled() {
            return Err(503);
        }
        let (output, tail) = dst
            .split_at_mut_checked(
                dst.len()
                    .checked_sub(N * (SLOT_SIZE + 4) + DESCRIPTOR)
                    .ok_or(503u16)?,
            )
            .ok_or(503u16)?;
        let (d, tail) = tail.split_at_mut(DESCRIPTOR);
        let d: &mut Descriptor = d.try_into().map_err(|_| 503u16)?;
        let (locations, tail) = tail.split_at_mut(N * 4);
        let locations = locations.as_chunks_mut::<4>().0;
        let slots = tail.as_chunks_mut::<SLOT_SIZE>().0;
        if job.is_none() {
            let instance = self.instance();
            let d = self.store.active_descriptor(p).map_err(|_| 503u16)?;
            let high = registration::last(d, instance, 1).ok_or(503u16)?;
            let last = limit.map_or(high, |v| high.min(v - 1));
            let first = last.saturating_sub(N as u64 - 1).max(1);
            slots.fill([0; SLOT_SIZE]);
            *job = Some(Readings {
                evictions: Evictions::default(),
                generation: self.prefix_generation,
                render_generation: 0,
                retries: 0,
                pages: self.store.count(),
                next: 0,
                before: limit,
                first,
                last,
                cursor: 0,
                count: 0,
                used: 0,
                instance,
                boot: self.boot.number(),
            });
        }
        let j = job.as_mut().ok_or(503u16)?;
        if limit != j.before || self.instance() != j.instance || self.boot.number() != j.boot {
            return Err(409);
        }
        if self.prefix_generation != j.generation {
            let change = self.replacement.as_ref().ok_or(409u16)?;
            if change.from != j.generation
                || change.to != self.prefix_generation
                || change.inserted <= j.last
                || (j.first..=j.last).contains(&change.removed)
            {
                return Err(409);
            }
            j.generation = change.to;
        }
        if j.last != 0 && j.next < j.pages {
            for _ in 0..8 {
                if j.next == j.pages {
                    break;
                }
                self.store.read_page(j.next, p).map_err(|_| 503u16)?;
                j.next += 1;
                for (index, b) in p[64..].as_chunks::<SLOT_SIZE>().0.iter().enumerate() {
                    if b[24] != 1 || b[..24] != j.instance {
                        continue;
                    }
                    let m = raw::decode(b).map_err(|_| 503u16)?.meta;
                    if m.stream != 1 || !(j.first..=j.last).contains(&m.seq) {
                        continue;
                    }
                    let dest = &mut slots[(m.seq - j.first) as usize];
                    if dest[24] != 0 {
                        return Err(503);
                    }
                    let pos = usize::from(j.next - 1) * atomfast_core::afm::SLOTS + index;
                    locations[(m.seq - j.first) as usize] = (pos as u32).to_le_bytes();
                    *dest = *b;
                }
            }
            return Ok(None);
        }
        if !j
            .evictions
            .step(&mut self.store, j.first, j.last, slots, d, p)?
        {
            return Ok(None);
        }
        // Pin status reads only during rendering. Appends during the longer
        // data walk do not change retained slots. Never mix receipt generations.
        if j.cursor != 0 && j.render_generation != self.generation() {
            if j.retries == 2 {
                return Err(409);
            }
            j.retries += 1;
            j.cursor = 0;
            j.count = 0;
            j.used = 0;
        }
        let binding = self.directory.local_binding();
        let mut loaded = None;
        let mut w = Writer {
            dst: output,
            used: j.used,
        };
        if j.used == 0 {
            j.render_generation = self.generation();
            write!(
                w,
                r#"{{"first":"{}","last":"{}","more":{},"binding_revision":"{}","rows":["#,
                j.first,
                j.last,
                j.first > 1,
                binding.revision
            )
            .map_err(|_| 503u16)?;
        }
        for _ in 0..8 {
            if j.cursor == N {
                break;
            }
            let b = &slots[j.cursor];
            j.cursor += 1;
            if b[24] == 0 {
                continue;
            }
            if j.count != 0 {
                w.write_char(',').map_err(|_| 503u16)?
            }
            let pos = u32::from_le_bytes(locations[j.cursor - 1]) as usize;
            let page = pos / atomfast_core::afm::SLOTS;
            let group = page / status::GROUP;
            if loaded != Some(group) {
                self.store
                    .placement_group(binding, group, d, p)
                    .map_err(|_| 503u16)?;
                loaded = Some(group);
            }
            let delivery = status::placement_status(p, page, pos % atomfast_core::afm::SLOTS)
                .filter(|s| s.internal && s.state != status::State::Empty)
                .ok_or(503u16)?;
            row(&mut w, raw::decode(b).map_err(|_| 503u16)?, delivery.state).map_err(|_| 503u16)?;
            j.count += 1;
        }
        j.used = w.used;
        if j.cursor < N {
            return Ok(None);
        }
        w.write_str(r#"],"evicted":"#).map_err(|_| 503u16)?;
        j.evictions.write(&mut w, slots).map_err(|_| 503u16)?;
        w.write_char('}').map_err(|_| 503u16)?;
        Ok(Some(w.used))
    }
}
impl<D: crate::radio_task::Driver, S: crate::discovery::Scanner, F: Flash>
    crate::runtime::Running<'_, D, S, F>
{
    pub fn readings_step(
        &mut self,
        job: &mut Option<Readings>,
        path: &str,
        access: crate::http::Access,
        p: &mut Page,
        dst: &mut [u8],
    ) -> Result<Option<usize>, u16> {
        if !access.authorized {
            return Err(401);
        }
        self.journal.read_step(job, path, p, dst)
    }
}
#[test]
fn cursor_is_exclusive_positive_and_exact() {
    assert_eq!(before("/api/v1/readings"), Some(None));
    assert_eq!(
        before("/api/v1/readings?before=18446744073709551615"),
        Some(Some(u64::MAX))
    );
    for v in [
        "",
        "0",
        "-1",
        "18446744073709551616",
        "12&before=13",
        " 1",
        "+1",
    ] {
        extern crate std;
        assert_eq!(before(&std::format!("/api/v1/readings?before={v}")), None)
    }
}
