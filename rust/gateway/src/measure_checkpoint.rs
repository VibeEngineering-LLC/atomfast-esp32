//! Durable stop image of a live series. No reconstructed live BLE state.
//! Pages 24..33 and 56..65 in Protected. An M1MJ link names all pages.
//! The interrupted parent follows its parts so a single scratch page suffices.
use super::*;
use crate::measure_session::Session;
use atomfast_core::measurement::Phase;
pub(super) const START: usize = 3984;
const CRC: usize = START + 72;
const PER: usize = 15;
const PAGES: usize = 10;
const _: () = assert!(CRC + 4 * PAGES == PAGE);
pub const MAX_SEGMENTS: usize = 1 + 3 * (PAGES * PER - 1);
pub struct Checkpoint<'a> {
    pub series: u64,
    pub config: u64,
    pub plan: SavedPlan,
    pub session: &'a Session,
    pub closed: &'a [Segment],
}
fn page(bank: u8, id: usize) -> u32 {
    24 + 32 * u32::from(bank) + id as u32
}
pub(super) fn room(m: &Page, dict: u64, primary: u32, parts: u32) -> bool {
    let mut occupied = 0u64;
    let mut free = [0u64; 2];
    for i in 0..N {
        let n = count(m, i);
        if n != 0 {
            occupied += 1;
            let g = group(m, i);
            if g.dictionary_revision == dict {
                free[usize::from(g.kind == 6)] += (15 - n) as u64
            }
        }
    }
    occupied
        + u64::from(primary).saturating_sub(free[0]).div_ceil(15)
        + u64::from(parts).saturating_sub(free[1]).div_ceil(15)
        <= N as u64
}
impl<F: Flash> Store<'_, F> {
    fn checkpoint_row(
        &mut self,
        m: &mut Page,
        p: &mut Page,
        n: usize,
        rows: usize,
        r: &Record,
    ) -> Result<(), Error<F::Error>> {
        let (id, j) = (n / PER, n % PER);
        if n >= rows || rows > PAGES * PER {
            return Err(Error::Exhausted);
        }
        if j == 0 {
            p.fill(0);
            p[..5].copy_from_slice(b"M1IN\x01");
            p[5] = m[START + 1];
            p[6] = id as u8;
            p[8..32].copy_from_slice(&self.instance());
            p[32..56].copy_from_slice(&m[START + 8..START + 32])
        }
        p[64 + j * 256..320 + j * 256].copy_from_slice(r);
        if j + 1 == PER || n + 1 == rows {
            p[7] = (j + 1) as u8;
            seal(p);
            self.stage(Region::Protected, page(p[5], id), p)?;
            m[CRC + 4 * id..CRC + 4 * id + 4].copy_from_slice(&p[60..64])
        }
        Ok(())
    }
    pub fn checkpoint_measurement(
        &mut self,
        expected: u64,
        c: Checkpoint<'_>,
        d: &mut Descriptor,
        m: &mut Page,
        p: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        self.prepare_checkpoint(expected, c, d, m, p, false)
    }
    pub(crate) fn prepare_checkpoint(
        &mut self,
        expected: u64,
        c: Checkpoint<'_>,
        d: &mut Descriptor,
        m: &mut Page,
        p: &mut Page,
        joint: bool,
    ) -> Result<(), Error<F::Error>> {
        if expected != self.generation() || self.staged() || self.uncertain() {
            return Err(Error::Conflict);
        }
        if !joint {
            d.copy_from_slice(self.active_descriptor(p)?);
        }
        self.measure_map(d, m)?;
        let h = registration::read(d, self.instance()).ok_or(Error::Dependencies)?;
        let g = expected.checked_add(1).ok_or(Error::Exhausted)?;
        let (key, plan, held, closed) = c.session.reservation();
        let dict = key.dictionary_revision;
        if h.boot == 0
            || key.instance != self.instance()
            || dict == 0
            || c.series == 0
            || c.config == 0
            || plan != c.plan.plan
            || held.primary == 0
            || closed != c.closed.len() as u64
            || d[8..40] != [0; 32]
        {
            return Err(Error::Dependencies);
        }
        if !room(m, dict, held.primary, held.continuation) {
            return Err(Error::Exhausted);
        }
        let seq = get(m, 40);
        let bank = m[START + 1] ^ 1;
        self.verify_checkpoint(m, p, h.boot)?;
        if m[START] != 0
            && (get(m, START + 24) != c.series
                || get(m, START + 32) != dict
                || get(m, START + 40) != c.config
                || get(m, START + 48) != c.plan.id
                || get(m, START + 56) != c.plan.revision)
        {
            return Err(Error::Conflict);
        }
        if m[START] == 0 {
            if get(m, 144).checked_add(1) != Some(c.series) {
                return Err(Error::Conflict);
            }
            put(m, 144, c.series);
        }
        self.save_plan(m, p, c.plan, g)?;
        self.stage_stop(c, m, p, g, h, seq, bank)?;
        self.stage_measure_map(d, m, g, seq)?;
        if joint {
            Ok(())
        } else {
            self.publish_status(d, p)
        }
    }
    pub(super) fn stage_stop(
        &mut self,
        c: Checkpoint<'_>,
        m: &mut Page,
        p: &mut Page,
        g: u64,
        h: registration::Head,
        seq: u64,
        bank: u8,
    ) -> Result<(), Error<F::Error>> {
        let (key, plan, held, closed) = c.session.reservation();
        let dict = key.dictionary_revision;
        if key.instance != self.instance()
            || plan != c.plan.plan
            || closed != c.closed.len() as u64
            || held.primary == 0
            || !room(m, dict, held.primary, held.continuation)
        {
            return Err(Error::Dependencies);
        }
        let mut state = *c.session.series();
        let active = matches!(state.phase(), Phase::Active | Phase::Paused);
        let stop = state.interrupt().map_err(|_| Error::Dependencies)?;
        if active != stop.attempt.is_some() {
            return Err(Error::Dependencies);
        }
        let rows = stop.attempt.map_or(0, |a| 1 + (a.segments - 1).div_ceil(3));
        if rows > PAGES as u64 * PER as u64
            || rows.saturating_sub(1) != u64::from(held.continuation)
        {
            return Err(Error::Exhausted);
        }

        m[START..].fill(0);
        m[START] = 1;
        m[START + 1] = bank;
        m[START + 2] = rows as u8;
        for (i, v) in [
            g,
            h.boot,
            c.series,
            dict,
            c.config,
            c.plan.id,
            c.plan.revision,
            u64::from(held.primary),
        ]
        .into_iter()
        .enumerate()
        {
            put(m, START + 8 + i * 8, v)
        }
        if stop.attempt.is_none() {
            put(m, 152, 0)
        }
        if let Some(a) = stop.attempt {
            if get(m, 152) == 0 {
                if let Some(utc) = self.wall.at(a.start_us) {
                    put(m, 152, utc as u64)
                }
            }
            let first = Position {
                seq: seq + 1,
                order: h.order.checked_add(1).ok_or(Error::Exhausted)?,
                revision: 1,
                time: Timestamp::Unknown,
            };
            let b = Binding {
                instance: self.instance(),
                stream: STREAM,
                boot: h.boot,
                config: c.config,
                series: c.series,
                plan: c.plan.id,
                plan_revision: c.plan.revision,
                parent: first,
            };
            let mut fault = None;
            let main = measure_record::encode(
                b,
                &a,
                c.closed.iter().copied().chain(stop.segment),
                |i| {
                    let offset = 1 + (i - 2) / 3;
                    Some(Position {
                        seq: first.seq + offset,
                        order: first.order.checked_add(offset)?,
                        ..first
                    })
                },
                |i, r| match self.checkpoint_row(m, p, ((i - 2) / 3) as usize, rows as usize, r) {
                    Ok(()) => true,
                    Err(e) => {
                        fault = Some(e);
                        false
                    }
                },
            )
            .map_err(|_| fault.unwrap_or(Error::Dependencies))?;
            self.checkpoint_row(m, p, rows as usize - 1, rows as usize, &main)?;
        }
        Ok(())
    }
    pub(super) fn verify_checkpoint(
        &mut self,
        m: &Page,
        p: &mut Page,
        boot: u64,
    ) -> Result<(), Error<F::Error>> {
        let b = &m[START..];
        if b.iter().all(|&v| v == 0) {
            return Ok(());
        }
        let rows = usize::from(b[2]);
        let n = rows.div_ceil(PER);
        let mut found = false;
        self.plans(m, p, |v| {
            if matches!(v, plans::Entry::Live(_)) && v.key() == (get(b, 48), get(b, 56)) {
                found = true
            }
        })?;
        if !found
            || b[0] != 1
            || b[1] > 1
            || n > PAGES
            || b[3..8] != [0; 5]
            || !(1..=get(m, 32)).contains(&get(b, 8))
            || get(b, 16) != boot
            || boot == 0
            || [get(b, 24), get(b, 32), get(b, 40), get(b, 64)].contains(&0)
            || get(b, 64) > 3000
            || m[CRC + 4 * n..].iter().any(|&x| x != 0)
            || !room(
                m,
                get(b, 32),
                get(b, 64) as u32,
                rows.saturating_sub(1) as u32,
            )
        {
            return Err(Error::Dependencies);
        }
        let seq = get(m, 40) + 1;
        let mut segments = 1;
        for i in 0..n {
            self.media
                .read(Region::Protected, page(b[1], i) * PAGE as u32, p)?;
            let len = (rows - i * PER).min(PER);
            if &p[..5] != b"M1IN\x01"
                || p[5] != b[1]
                || p[6] as usize != i
                || p[7] as usize != len
                || p[8..32] != self.instance()
                || p[32..56] != b[8..32]
                || p[56..60] != [0; 4]
                || p[60..64] != m[CRC + 4 * i..CRC + 4 * i + 4]
                || p[60..64] != page_crc(p).to_le_bytes()
                || p[64 + 256 * len..].iter().any(|&v| v != 0)
            {
                return Err(Error::Dependencies);
            }
            for j in 0..len {
                let r = row(p, j);
                let ordinal = i * PER + j;
                if r[..4] != STREAM.to_le_bytes()
                    || r[4..8] != 1u32.to_le_bytes()
                    || get(r, 24) != boot
                    || get(r, 48) != get(b, 40)
                {
                    return Err(Error::Dependencies);
                }
                if ordinal + 1 == rows {
                    if get(r, 8) != seq
                        || get(r, 64) != get(b, 24)
                        || get(r, 176) != get(b, 48)
                        || get(r, 184) != get(b, 56)
                        || get(r, 248) != segments
                        || r[80..84] != 6u32.to_le_bytes()
                        || r[61] != 0
                    {
                        return Err(Error::Dependencies);
                    }
                } else {
                    if get(r, 8) != seq + 1 + ordinal as u64
                        || r[64..88] != self.instance()
                        || r[88..92] != STREAM.to_le_bytes()
                        || get(r, 92) != seq
                        || get(r, 100) != segments + 1
                        || !(1..=3).contains(&r[108])
                        || r[109..112] != [0; 3]
                        || (ordinal + 2 < rows && r[108] != 3)
                    {
                        return Err(Error::Dependencies);
                    }
                    segments += u64::from(r[108])
                }
            }
        }
        Ok(())
    }
    /// Finish the previous boot only after all other dependencies have passed
    /// validation. The same root publishes the records and clears the link.
    // True only after publishing one recovery transaction.
    pub(crate) fn close_interrupted(
        &mut self,
        d: &mut Descriptor,
        m: &mut Page,
        p: &mut Page,
    ) -> Result<bool, Error<F::Error>> {
        if self.uncertain() || self.staged() {
            return Err(Error::Conflict);
        }
        d.copy_from_slice(self.active_descriptor(p)?);
        if d[BASE..END] == [0; 6] {
            return Ok(false);
        }
        let mut s = self.measure_map(d, m)?;
        if m[START] == 0 {
            return Ok(false);
        }
        let mut h = registration::read(d, self.instance()).ok_or(Error::Dependencies)?;
        self.verify_checkpoint(m, p, h.boot)?;
        let rows = usize::from(m[START + 2]);
        let g = self.generation().checked_add(1).ok_or(Error::Exhausted)?;
        let dict = get(m, START + 32);
        let seq = get(m, 40);
        for i in 0..rows {
            // Assign fresh global order after any later raw events. The measurement
            // stream itself remained reserved for this session.
            let at = if i == 0 { rows - 1 } else { i - 1 };
            let offset =
                page(m[START + 1], at / PER) * PAGE as u32 + (64 + 256 * (at % PER)) as u32;
            let mut r = [0; 256];
            self.media.read(Region::Protected, offset, &mut r)?;
            let (id, order) = registration::advance(d, h, STREAM).ok_or(Error::Exhausted)?;
            h.order = order;
            if id != get(&r, 8) {
                return Err(Error::Dependencies);
            }
            put(&mut r, 16, order);
            if i == 0 {
                self.save_anchor(m, p, &r, g)?;
            }
            self.put_measure_row(
                m,
                p,
                &mut s,
                g,
                dict,
                if i == 0 { 4 } else { 6 },
                &r,
                i == 0 || i + 1 == rows,
            )?;
        }
        if rows != 0 {
            self.measure_words(d, m, p, &s, Some(g), false)?
        }
        m[START..].fill(0);
        self.publish_measure(d, m, p, g, seq + rows as u64)?;
        Ok(true)
    }
}

impl<F: Flash> Store<'_, F> {
    pub(crate) fn cancel_waiting(
        &mut self,
        c: Checkpoint<'_>,
        d: &mut Descriptor,
        m: &mut Page,
        p: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        d.copy_from_slice(self.active_descriptor(p)?);
        self.stage_cancel_waiting(c, d, m, p)?;
        self.publish_status(d, p)
    }
    pub(super) fn stage_cancel_waiting(
        &mut self,
        c: Checkpoint<'_>,
        d: &mut Descriptor,
        m: &mut Page,
        p: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        self.measure_map(d, m)?;
        let h = registration::read(d, self.instance()).ok_or(Error::Dependencies)?;
        self.verify_checkpoint(m, p, h.boot)?;
        if m[START] != 1
            || m[START + 2] != 0
            || get(m, START + 24) != c.series
            || get(m, START + 32) != c.session.reservation().0.dictionary_revision
            || get(m, START + 40) != c.config
            || get(m, START + 48) != c.plan.id
            || get(m, START + 56) != c.plan.revision
            || !matches!(
                c.session.series().phase(),
                Phase::Stopped | Phase::Interrupted
            )
        {
            return Err(Error::Conflict);
        }
        let seq = get(m, 40);
        let g = self.generation().checked_add(1).ok_or(Error::Exhausted)?;
        m[START..].fill(0);
        self.stage_measure_map(d, m, g, seq)
    }
}

use crate::measure_space::{Counts, Group as Budget, Key};
impl<F: Flash> Store<'_, F> {
    pub(crate) fn new_series(
        &mut self,
        dict: u64,
        plan: atomfast_core::measurement::Plan,
        d: &mut Descriptor,
        m: &mut Page,
        p: &mut Page,
    ) -> Result<(u64, SavedPlan, Budget, u32), Error<F::Error>> {
        d.copy_from_slice(self.active_descriptor(p)?);
        self.measure_map(d, m)?;
        if dict == 0 || m[START] != 0 || self.staged() || self.uncertain() {
            return Err(Error::Conflict);
        }
        let mut last = 0;
        let mut reuse = None;
        self.plans(m, p, |v| {
            last = v.key().0;
            if let plans::Entry::Live(saved) = v {
                if saved.plan == plan {
                    reuse = Some(saved)
                }
            }
        })?;
        let saved = match reuse {
            Some(v) => v,
            None => SavedPlan {
                id: last.checked_add(1).ok_or(Error::Exhausted)?,
                revision: 1,
                plan,
            },
        };
        let mut occupied = Counts::default();
        let mut other = 0;
        for i in 0..N {
            let n = count(m, i) as u32;
            if n == 0 {
                continue;
            }
            let g = group(m, i);
            if g.dictionary_revision != dict {
                other += 1
            } else if g.kind == 4 {
                occupied.primary += n
            } else {
                occupied.continuation += n
            }
        }
        let key = Key {
            instance: self.instance(),
            dictionary_revision: dict,
        };
        Ok((
            get(m, 144).checked_add(1).ok_or(Error::Exhausted)?,
            saved,
            Budget {
                key,
                occupied,
                promised: Counts::default(),
            },
            other,
        ))
    }
}
