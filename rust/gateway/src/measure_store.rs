//! Append-only local M1 measurement journal. A single M1RT switch publishes
//! the AFJ1-T parent, AFJ1 parts, delivery words and registration counters.
//! For the unassigned route, no corrections, card, imports or prior debts.
use super::{
    ingress_log, registration, status, Descriptor, Error, Flash, Page, Region, Store, PAGE,
};
use atomfast_core::{
    afm::page_crc,
    measure_page::{self, Group},
    measure_record::{self, Binding, Position, Record},
    measurement::{Attempt, Segment},
    raw::Timestamp,
};
#[path = "measure_anchor.rs"]
pub(crate) mod anchor;
#[path = "measure_checkpoint.rs"]
pub mod checkpoint;
#[path = "measure_history.rs"]
pub mod history;
#[path = "measure_catalog.rs"]
mod plans;
use atomfast_core::measure_plan::SavedPlan;
pub(crate) use plans::Receipt as HistoryReceipt;
const BASE: usize = ingress_log::END;
pub(crate) const END: usize = BASE + 6;
const _: () = assert!(END == super::DESCRIPTOR);
const STREAM: u32 = 4;
const N: usize = 248;
const TABLE: usize = 160;
const WORDS: usize = status::WORDS;
const READY: u32 = 9;
fn get(p: &[u8], k: usize) -> u64 {
    u64::from_le_bytes(p[k..k + 8].try_into().unwrap())
}
fn put(p: &mut [u8], k: usize, v: u64) {
    p[k..k + 8].copy_from_slice(&v.to_le_bytes())
}
fn seal(p: &mut Page) {
    let crc = page_crc(p);
    p[60..64].copy_from_slice(&crc.to_le_bytes())
}
fn entry(i: usize) -> usize {
    TABLE + i * 15
}
fn count(m: &Page, i: usize) -> usize {
    usize::from(m[entry(i) + 2])
}
fn addr(v: u8) -> (Region, u32) {
    if usize::from(v) < N {
        (Region::Measurements, v.into())
    } else {
        (Region::MeasurementSpare, u32::from(v) - N as u32)
    }
}
fn row(p: &Page, j: usize) -> &Record {
    p[64 + j * 256..64 + (j + 1) * 256].try_into().unwrap()
}
fn group(m: &Page, i: usize) -> Group {
    let k = entry(i);
    Group {
        instance: m[8..32].try_into().unwrap(),
        dictionary_revision: get(m, k + 3),
        kind: m[k + 1],
        id: i as u16,
    }
}
struct Scratch {
    taken: [bool; 250],
    old: [u8; N],
}
impl Scratch {
    fn scan(m: &Page) -> Option<Self> {
        let mut s = Self {
            taken: [false; 250],
            old: [0; N],
        };
        let mut total = 0;
        for i in 0..N {
            let k = entry(i);
            let n = count(m, i);
            if n == 0 {
                if m[k..k + 15] != [0; 15] {
                    return None;
                }
                continue;
            }
            let v = s.taken.get_mut(usize::from(m[k]))?;
            if *v || n > 15 || !matches!(m[k + 1], 4 | 6) || get(m, k + 3) == 0 {
                return None;
            }
            *v = true;
            s.old[i] = n as u8;
            total += n;
        }
        (total as u64 == get(m, 40)).then_some(s)
    }
    fn spare(&mut self) -> Option<u8> {
        let i = self.taken.iter().position(|&v| !v)?;
        self.taken[i] = true;
        Some(i as u8)
    }
}
/// Catalog references must already be durable. No inferred plan on recovery.
pub struct Measurement<'a> {
    pub series: u64,
    pub plan: SavedPlan,
    pub config: u64,
    pub dictionary: u64,
    pub attempt: &'a Attempt,
    pub segments: &'a [Segment],
}
impl<F: Flash> Store<'_, F> {
    fn measure_map(&mut self, d: &Descriptor, m: &mut Page) -> Result<Scratch, Error<F::Error>> {
        let seq = registration::last(d, self.instance(), STREAM).ok_or(Error::Dependencies)?;
        let link = &d[BASE..END];
        if !status::valid(d) || d[5] as usize != status::PAGES {
            return Err(Error::Dependencies);
        }
        if link == [0; 6] {
            if seq != 0 {
                return Err(Error::Dependencies);
            }
            m.fill(0);
            m[8..32].copy_from_slice(&self.instance());
        } else {
            if link[0] != 1 || link[1] > 1 {
                return Err(Error::Dependencies);
            }
            self.media.read(
                Region::MeasurementIndex,
                u32::from(link[1]) * PAGE as u32,
                m,
            )?;
            if &m[..5] != b"M1MJ\x01"
                || m[5] != link[1]
                || m[6..8] != [0; 2]
                || m[8..32] != self.instance()
                || !(1..=self.generation()).contains(&get(m, 32))
                || get(m, 40) != seq
                || m[60..64] != link[2..]
                || m[60..64] != page_crc(m).to_le_bytes()
                || m[64..120] != d[8..64]
                || m[120] & !15 != 0
                || m[121..128] != [0; 7]
                || (get(m, 152) != 0
                    && (m[checkpoint::START] != 1
                        || m[checkpoint::START + 2] == 0
                        || get(m, 152) > i64::MAX as u64))
            {
                return Err(Error::Dependencies);
            }
        }
        Scratch::scan(m).ok_or(Error::Dependencies)
    }
    fn measure_data(&mut self, m: &Page, i: usize, p: &mut Page) -> Result<(), Error<F::Error>> {
        let k = entry(i);
        let (r, v) = addr(m[k]);
        self.media.read(r, v * PAGE as u32, p)?;
        if p[60..64] != m[k + 11..k + 15]
            || measure_page::validate(p, group(m, i), get(m, 32)) != Some(count(m, i))
            || p[3904..].iter().any(|&b| b != 0)
        {
            return Err(Error::Dependencies);
        }
        Ok(())
    }
    fn measure_words(
        &mut self,
        d: &mut Descriptor,
        m: &mut Page,
        p: &mut Page,
        s: &Scratch,
        write: Option<u64>,
        raw_staged: bool,
    ) -> Result<(), Error<F::Error>> {
        let mut changed = 0;
        for block in 0..4 {
            let at = 128 + block * 4;
            let exists = m[120] & (1 << block) != 0;
            if exists {
                let (r, v) = status::location(status::measure_id(d, block));
                self.media.read(r, v * PAGE as u32, p)?;
                if &p[..5] != b"M1MS\x01"
                    || p[5] as usize != block
                    || p[6..8] != [0; 2]
                    || p[8..32] != self.instance()
                    || !(1..=get(m, 32)).contains(&get(p, 32))
                    || p[40..60] != [0; 20]
                    || p[60..64] != m[at..at + 4]
                    || p[60..64] != page_crc(p).to_le_bytes()
                {
                    return Err(Error::Dependencies);
                }
            } else {
                if m[at..at + 4] != [0; 4] {
                    return Err(Error::Dependencies);
                }
                p.fill(0);
                p[..5].copy_from_slice(b"M1MS\x01");
                p[5] = block as u8;
                p[8..32].copy_from_slice(&self.instance());
            }
            let mut dirty = false;
            let mut occupied = false;
            for j in 0..WORDS {
                let pos = block * WORDS + j;
                let (i, n) = (pos / 15, pos % 15);
                let old = i < N && n < usize::from(s.old[i]);
                let new = i < N && n < count(m, i);
                let k = 64 + 4 * j;
                occupied |= old;
                if p[k..k + 4] != (if old { READY } else { 0 }).to_le_bytes() || old && !new {
                    return Err(Error::Dependencies);
                }
                if new && !old {
                    dirty = true;
                    p[k..k + 4].copy_from_slice(&READY.to_le_bytes())
                }
            }
            if exists != occupied {
                return Err(Error::Dependencies);
            }
            if dirty {
                put(p, 32, write.ok_or(Error::Dependencies)?);
                seal(p);
                // A joint raw write already swapped slot 0 and flipped the bank.
                // Consume slots 1..4 of that same bank before publication.
                if raw_staged {
                    d[6] ^= 1;
                }
                let (r, v) = status::swap_measure(d, block, changed + usize::from(raw_staged));
                if raw_staged {
                    d[6] ^= 1;
                }
                self.stage(r, v, p)?;
                changed += 1;
                m[at..at + 4].copy_from_slice(&p[60..64]);
                m[120] |= 1 << block;
            }
        }
        if changed != 0 && !raw_staged {
            d[6] ^= 1
        }
        Ok(())
    }
    /// Return whether recovery must publish a checkpoint closure.
    pub(crate) fn check_measures(
        &mut self,
        d: &mut Descriptor,
        m: &mut Page,
        p: &mut Page,
    ) -> Result<bool, Error<F::Error>> {
        let s = self.measure_map(d, m)?;

        let boot = registration::read(d, self.instance())
            .ok_or(Error::Dependencies)?
            .boot;
        self.verify_checkpoint(m, p, boot)?;
        let checkpoint = m[checkpoint::START] != 0;
        self.anchors(m, p)?;
        if get(m, 40) != 0 {
            self.measure_words(d, m, p, &s, None, false)?;
        }
        let head = registration::read(d, self.instance()).ok_or(Error::Dependencies)?;
        // The writer is idle during open. Reuse descriptor scratch instead of
        // placing a second page on the task stack. Restore it before success.
        const MASK_BYTES: usize = plans::MAX_HISTORY.div_ceil(8);
        let mut unclaimed = [0u8; MASK_BYTES];
        {
            let mut extra = [0u64; plans::MAX_HISTORY.saturating_sub(super::DESCRIPTOR / 8)];
            let mut histories = 0;
            let mut previous = 0;
            let mut bad = false;
            self.plans(m, p, |entry| {
                if let plans::Entry::History(v) = entry {
                    let commands = d.as_chunks_mut::<8>().0;
                    let split = commands.len();
                    if histories >= plans::MAX_HISTORY
                        || v.plan.series <= previous
                        || commands[..histories.min(split)].contains(&v.command.to_le_bytes())
                        || extra.contains(&v.command)
                    {
                        bad = true;
                        return;
                    }
                    previous = v.plan.series;
                    if histories < split {
                        commands[histories] = v.command.to_le_bytes()
                    } else {
                        extra[histories - split] = v.command
                    }
                    unclaimed[histories / 8] |= 1 << (histories % 8);
                    histories += 1;
                }
            })?;
            if bad {
                return Err(Error::Dependencies);
            }
        }
        // Visit parent pages first, reserving the exact number of segments
        // in each subsequent part. Consume each reservation exactly once.
        let mut claims = [0u8; 930];
        let mut parents = [0u8; 465];
        let mut expected = 0u64;
        for kind in [4, 6] {
            for i in 0..N {
                if count(m, i) == 0 || group(m, i).kind != kind {
                    continue;
                }
                self.measure_data(m, i, p)?;

                for j in 0..count(m, i) {
                    let r = row(p, j);
                    let n = get(r, 8);
                    if n == 0
                        || n > get(m, 40)
                        || r[..4] != STREAM.to_le_bytes()
                        || get(r, 24) > head.boot
                        || get(r, 16) > head.order
                        || get(r, 16) < n
                        || r[4..8] != 1u32.to_le_bytes()
                    {
                        return Err(Error::Dependencies);
                    }
                    let bit = (n - 1) as usize;
                    let mask = 1 << (bit % 8);
                    let shift = (bit % 4) * 2;
                    let claimed = (claims[bit / 4] >> shift) & 3;
                    if p[6] == 6 {
                        let parent = get(r, 92);
                        if r[64..88] != self.instance()
                            || r[88..92] != STREAM.to_le_bytes()
                            || parent == 0
                            || parent >= n
                            || get(r, 100) != 2 + (n - parent - 1) * 3
                        {
                            return Err(Error::Dependencies);
                        }
                        let id = (parent - 1) as usize;
                        // This writer assigns a contiguous sequence to a parent
                        // and all its parts. Never cross a later parent.
                        if parents[id / 8] & (1 << (id % 8)) == 0
                            || claimed != r[108]
                            || (id + 1..bit).any(|i| parents[i / 8] & (1 << (i % 8)) != 0)
                        {
                            return Err(Error::Dependencies);
                        }
                        claims[bit / 4] &= !(3 << shift);
                    } else {
                        if parents[bit / 8] & mask != 0 || claimed != 0 {
                            return Err(Error::Dependencies);
                        }
                        parents[bit / 8] |= mask;
                        d[256 * j..256 * (j + 1)].copy_from_slice(r);
                        let segments = get(r, 248);
                        if segments == 0 || (segments - 1).div_ceil(3) > get(m, 40) - n {
                            return Err(Error::Dependencies);
                        }
                        let parts = (segments - 1).div_ceil(3);
                        expected += 1 + parts;
                        if expected > get(m, 40) {
                            return Err(Error::Dependencies);
                        }
                        for offset in 0..parts {
                            let slot = (n + offset) as usize;
                            let shift = (slot % 4) * 2;
                            if parents[slot / 8] & (1 << (slot % 8)) != 0
                                || claims[slot / 4] & (3 << shift) != 0
                            {
                                return Err(Error::Dependencies);
                            }
                            claims[slot / 4] |= ((segments - 1 - offset * 3).min(3) as u8) << shift;
                        }
                    }
                }
                if kind == 4 {
                    let mut found = 0u16;
                    let len = count(m, i);
                    let mut ordinal = 0;
                    self.plans(m, p, |plan| {
                        for (j, r) in d.as_chunks::<256>().0[..len].iter().enumerate() {
                            if (get(r, 176), get(r, 184)) != plan.key() {
                                continue;
                            }
                            match plan {
                                plans::Entry::Live(_) if r[80..84] != 10u32.to_le_bytes() => {
                                    found |= 1 << j
                                }
                                plans::Entry::History(h) if h.plan.matches_result(r) => {
                                    let bit = 1 << (ordinal % 8);
                                    if ordinal < plans::MAX_HISTORY
                                        && unclaimed[ordinal / 8] & bit != 0
                                    {
                                        unclaimed[ordinal / 8] &= !bit;
                                        found |= 1 << j;
                                    }
                                }
                                _ => (),
                            }
                        }
                        if matches!(plan, plans::Entry::History(_)) {
                            ordinal += 1
                        }
                    })?;
                    if found.count_ones() as usize != len {
                        return Err(Error::Dependencies);
                    }
                }
            }
        }
        if expected != get(m, 40) || claims.iter().any(|&b| b != 0) || unclaimed != [0; MASK_BYTES]
        {
            return Err(Error::Dependencies);
        }
        d.copy_from_slice(self.active_descriptor(p)?);
        Ok(checkpoint)
    }
    /// Physical read only. The caller must resolve the plan and all dependent
    /// parts before exporting or displaying an attempt.
    pub fn measurement_row(
        &mut self,
        n: u64,
        d: &mut Descriptor,
        m: &mut Page,
        p: &mut Page,
    ) -> Result<(u8, u64, Record), Error<F::Error>> {
        d.copy_from_slice(self.active_descriptor(p)?);
        self.measure_map(d, m)?;
        if n == 0 || n > get(m, 40) {
            return Err(Error::Conflict);
        }
        for i in 0..N {
            if count(m, i) == 0 {
                continue;
            }
            self.measure_data(m, i, p)?;
            for j in 0..count(m, i) {
                let r = row(p, j);
                if get(r, 8) == n {
                    return Ok((p[6], get(p, 40), *r));
                }
            }
        }
        Err(Error::Dependencies)
    }
    fn put_measure_row(
        &mut self,
        m: &mut Page,
        p: &mut Page,
        s: &mut Scratch,
        g: u64,
        dict: u64,
        kind: u8,
        r: &Record,
        flush: bool,
    ) -> Result<(), Error<F::Error>> {
        let i = (0..N)
            .find(|&i| {
                count(m, i) > 0
                    && count(m, i) < 15
                    && group(m, i).kind == kind
                    && group(m, i).dictionary_revision == dict
            })
            .or_else(|| (0..N).find(|&i| count(m, i) == 0))
            .ok_or(Error::Exhausted)?;
        let k = entry(i);
        let n = count(m, i);
        let extending = n > usize::from(s.old[i]);
        if n == 0 {
            m[k + 1] = kind;
            put(m, k + 3, dict)
        } else if !extending {
            self.measure_data(m, i, p)?
        }
        let group = group(m, i);
        let ok = if extending {
            measure_page::extend(p, group, g, n, r)
        } else {
            measure_page::append(p, group, g, n, r)
        };
        if !ok {
            return Err(Error::Dependencies);
        }
        m[k + 2] += 1;
        if flush || n == 14 {
            let id = s.spare().ok_or(Error::Exhausted)?;
            let (region, v) = addr(id);
            self.stage(region, v, p)?;
            m[k] = id;
            m[k + 11..k + 15].copy_from_slice(&p[60..64]);
        }
        Ok(())
    }
    pub fn append_measurement(
        &mut self,
        expected: u64,
        input: Measurement<'_>,
        d: &mut Descriptor,
        m: &mut Page,
        p: &mut Page,
        verify: impl FnOnce(&Binding, u64) -> bool,
    ) -> Result<u64, Error<F::Error>> {
        self.append_and_next(expected, input, d, m, p, verify, None)
    }
    pub fn append_and_next(
        &mut self,
        expected: u64,
        input: Measurement<'_>,
        d: &mut Descriptor,
        m: &mut Page,
        p: &mut Page,
        verify: impl FnOnce(&Binding, u64) -> bool,
        next: Option<&crate::measure_session::Session>,
    ) -> Result<u64, Error<F::Error>> {
        self.prepare_attempt(expected, input, d, m, p, verify, next, false, None)
    }
    pub(crate) fn prepare_attempt(
        &mut self,
        expected: u64,
        input: Measurement<'_>,
        d: &mut Descriptor,
        m: &mut Page,
        p: &mut Page,
        verify: impl FnOnce(&Binding, u64) -> bool,
        next: Option<&crate::measure_session::Session>,
        joint: bool,
        history: Option<(HistoryReceipt, Timestamp)>,
    ) -> Result<u64, Error<F::Error>> {
        if expected != self.generation() || self.staged() || self.uncertain() {
            return Err(Error::Conflict);
        }
        if !joint {
            d.copy_from_slice(self.active_descriptor(p)?);
        }
        let mut s = self.measure_map(d, m)?;
        if d[8..40] != [0; 32]
            || input.dictionary == 0
            || input.segments.len() as u64 != input.attempt.segments
            || input.segments.is_empty()
        {
            return Err(Error::Dependencies);
        }
        let g = expected.checked_add(1).ok_or(Error::Exhausted)?;
        let head = registration::read(d, self.instance()).ok_or(Error::Dependencies)?;
        if head.boot == 0 {
            return Err(Error::Dependencies);
        }
        let (seq, order) = registration::advance(d, head, STREAM).ok_or(Error::Exhausted)?;
        let parts = (input.attempt.segments - 1).div_ceil(3);
        if parts + seq > 3720 {
            return Err(Error::Exhausted);
        }
        let parent = Position {
            seq,
            order,
            revision: 1,
            // Replayed attempts and cold recovery have no current clock.
            time: if let Some((_, time)) = history {
                time
            } else if !matches!(
                input.plan.plan.start,
                atomfast_core::measurement::Start::History { .. }
            ) && m[checkpoint::START..].iter().any(|&b| b != 0)
            {
                self.wall.raw(input.attempt.end_us)
            } else {
                Timestamp::Unknown
            },
        };
        let b = Binding {
            instance: self.instance(),
            boot: head.boot,
            stream: STREAM,
            series: input.series,
            plan: input.plan.id,
            plan_revision: input.plan.revision,
            config: input.config,
            parent,
        };
        if !verify(&b, input.dictionary) {
            return Err(Error::Dependencies);
        }
        if m[checkpoint::START..].iter().any(|&b| b != 0) {
            self.verify_checkpoint(m, p, head.boot)?;
            if get(m, checkpoint::START + 24) != input.series
                || get(m, checkpoint::START + 32) != input.dictionary
                || get(m, checkpoint::START + 40) != input.config
                || get(m, checkpoint::START + 48) != input.plan.id
                || get(m, checkpoint::START + 56) != input.plan.revision
            {
                return Err(Error::Conflict);
            }
        }
        if let Some((h, _)) = history {
            if !checkpoint::room(m, input.dictionary, 1, 0) {
                return Err(Error::Exhausted);
            }
            if joint
                || next.is_some()
                || m[checkpoint::START] != 0
                || h.command == 0
                || h.plan.series != input.series
                || h.plan.id != input.plan.id
                || h.plan.revision != input.plan.revision
                || get(m, 144).checked_add(1) != Some(input.series)
                || input.attempt.reason != atomfast_core::measurement::Reason::HistoryEnd
            {
                return Err(Error::Conflict);
            }
            self.save_entry(m, p, plans::Entry::History(h), g)?;
        } else {
            if input.attempt.reason == atomfast_core::measurement::Reason::HistoryEnd {
                return Err(Error::Dependencies);
            }
            self.save_plan(m, p, input.plan, g)?;
        }
        let mut err = None;
        let primary = measure_record::encode(
            b,
            input.attempt,
            input.segments.iter().copied(),
            |_| {
                let h = registration::read(d, b.instance)?;
                let (seq, order) = registration::advance(d, h, STREAM)?;
                Some(Position {
                    seq,
                    order,
                    ..parent
                })
            },
            |first, r| match self.put_measure_row(
                m,
                p,
                &mut s,
                g,
                input.dictionary,
                6,
                r,
                first + 2 >= input.attempt.segments,
            ) {
                Ok(()) => true,
                Err(e) => {
                    err = Some(e);
                    false
                }
            },
        );
        let primary = primary.map_err(|_| err.unwrap_or(Error::Dependencies))?;
        if history.is_some_and(|(receipt, _)| !receipt.plan.matches_result(&primary)) {
            return Err(Error::Dependencies);
        }
        self.put_measure_row(m, p, &mut s, g, input.dictionary, 4, &primary, true)?;
        if history.is_none() && m[checkpoint::START] != 0 {
            if get(m, 152) == 0 {
                if let Some(utc) = self.wall.at(input.attempt.start_us) {
                    put(m, 152, utc as u64)
                }
            }
            self.save_anchor(m, p, &primary, g)?;
        }
        self.measure_words(d, m, p, &s, Some(g), joint)?;
        if let Some(session) = next {
            let (key, _, _, _) = session.reservation();
            if key.dictionary_revision != input.dictionary || m[checkpoint::START] == 0 {
                return Err(Error::Conflict);
            }
            let c = checkpoint::Checkpoint {
                series: input.series,
                config: input.config,
                plan: input.plan,
                session,
                closed: &[],
            };
            let current = registration::read(d, self.instance()).ok_or(Error::Dependencies)?;
            self.stage_stop(
                c,
                m,
                p,
                g,
                current,
                seq + parts,
                m[checkpoint::START + 1] ^ 1,
            )?;
        } else {
            m[checkpoint::START..].fill(0);
        }
        let high = get(m, 144).max(input.series);
        put(m, 144, high);
        self.stage_measure_map(d, m, g, seq + parts)?;
        if !joint {
            self.publish_status(d, p)?;
        }
        Ok(seq)
    }
    fn publish_measure(
        &mut self,
        d: &mut Descriptor,
        m: &mut Page,
        p: &mut Page,
        g: u64,
        total: u64,
    ) -> Result<(), Error<F::Error>> {
        self.stage_measure_map(d, m, g, total)?;
        self.publish_status(d, p)
    }
    fn stage_measure_map(
        &mut self,
        d: &mut Descriptor,
        m: &mut Page,
        g: u64,
        total: u64,
    ) -> Result<(), Error<F::Error>> {
        let bank = d[BASE + 1] ^ 1;
        m[..5].copy_from_slice(b"M1MJ\x01");
        m[5] = bank;
        put(m, 32, g);
        put(m, 40, total);
        m[64..120].copy_from_slice(&d[8..64]);
        seal(m);
        d[BASE] = 1;
        d[BASE + 1] = bank;
        d[BASE + 2..END].copy_from_slice(&m[60..64]);
        self.stage(Region::MeasurementIndex, bank.into(), m)
    }
}

/// Borrowed only while constructing the same successor as the raw slot.
pub(crate) struct Joint<'a> {
    pub candidate: checkpoint::Checkpoint<'a>,
    pub attempt: Option<&'a atomfast_core::measurement::Attempt>,
    pub map: &'a mut Page,
}
impl<F: Flash> Store<'_, F> {
    pub(crate) fn stage_joint(
        &mut self,
        g: u64,
        j: Joint<'_>,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        let c = j.candidate;
        let (key, plan, held, _) = c.session.reservation();
        if key.instance != self.instance() || plan != c.plan.plan || d[BASE] != 1 {
            return Err(Error::Dependencies);
        }
        if let Some(a) = j.attempt {
            let input = Measurement {
                series: c.series,
                config: c.config,
                plan: c.plan,
                dictionary: key.dictionary_revision,
                attempt: a,
                segments: c.closed,
            };
            self.prepare_attempt(
                g,
                input,
                d,
                j.map,
                p,
                |b, k| b.instance == key.instance && k == key.dictionary_revision,
                (held.primary != 0).then_some(c.session),
                true,
                None,
            )?;
        } else if held.primary == 0 {
            self.stage_cancel_waiting(c, d, j.map, p)?;
        } else {
            self.prepare_checkpoint(g, c, d, j.map, p, true)?;
        }
        Ok(())
    }
}
