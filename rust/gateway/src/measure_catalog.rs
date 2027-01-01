//! M1PC on protected pages 4..23 / 36..55. The M1MJ root selects each
//! page. Legacy v1 pages contain only live plans. V2 uses bits 40..48
//! (little endian u64) for history entries, 112 bytes plus a local
//! command receipt (8-byte id, 32-byte request fingerprint).
use super::*;
use atomfast_core::history_plan::HistoryPlan;
const START: usize = 3880;
const FIRST: usize = START + 4;
const PAGES: usize = 20;
pub(super) const MAX_HISTORY: usize = PAGES * ((PAGE - 64) / 152);
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Receipt {
    pub plan: HistoryPlan,
    pub command: u64,
    pub request: [u8; 32],
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Entry {
    Live(SavedPlan),
    History(Receipt),
}
impl Entry {
    pub(super) fn key(self) -> (u64, u64) {
        match self {
            Self::Live(v) => (v.id, v.revision),
            Self::History(v) => (v.plan.id, v.plan.revision),
        }
    }
}
fn place(i: usize, bank: u8) -> u32 {
    4 + i as u32 + 32 * u32::from(bank)
}
fn count(m: &Page) -> usize {
    usize::from(u16::from_le_bytes([m[START], m[START + 1]]))
}
#[derive(Default)]
pub(super) struct Tail {
    pages: usize,
    end: usize,
}
impl<F: Flash> Store<'_, F> {
    pub(super) fn plans(
        &mut self,
        m: &Page,
        p: &mut Page,
        mut check: impl FnMut(Entry),
    ) -> Result<Tail, Error<F::Error>> {
        let n = count(m);
        let pages = match m[START + 2] {
            0 => n.div_ceil(50),
            k => k as usize,
        };
        if n > 1000
            || pages > PAGES
            || m[START + 3] != 0
            || m[FIRST + 5 * pages..3984].iter().any(|&v| v != 0)
        {
            return Err(Error::Dependencies);
        }
        let mut prev = (0, 0);
        let mut seen = 0;
        let mut end = 0;
        for i in 0..pages {
            let k = FIRST + 5 * i;
            if m[k] > 1 {
                return Err(Error::Dependencies);
            }
            self.media
                .read(Region::Protected, place(i, m[k]) * PAGE as u32, p)?;
            let len = p[6] as usize;
            let bits = get(p, 40);
            if &p[..4] != b"M1PC"
                || !matches!(p[4], 1 | 2)
                || (p[4] == 1 && bits != 0)
                || (m[START + 2] == 0 && (p[4] != 1 || len != (n - i * 50).min(50)))
                || p[5] as usize != i
                || !(1..=50).contains(&len)
                || bits >> len != 0
                || p[7] != m[k]
                || p[8..32] != self.instance()
                || !(1..=get(m, 32)).contains(&get(p, 32))
                || p[48..60] != [0; 12]
                || p[60..64] != m[k + 1..k + 5]
                || p[60..64] != page_crc(p).to_le_bytes()
            {
                return Err(Error::Dependencies);
            }
            end = 64;
            for j in 0..len {
                let item = if bits & (1 << j) == 0 {
                    let b = p.get(end..end + 80).ok_or(Error::Dependencies)?;
                    let v = SavedPlan::decode(b.try_into().unwrap()).ok_or(Error::Dependencies)?;
                    if matches!(
                        v.plan.start,
                        atomfast_core::measurement::Start::History { .. }
                    ) {
                        return Err(Error::Dependencies);
                    }
                    end += 80;
                    Entry::Live(v)
                } else {
                    let b = p.get(end..end + 152).ok_or(Error::Dependencies)?;
                    let plan = HistoryPlan::decode(b[..112].try_into().unwrap())
                        .ok_or(Error::Dependencies)?;
                    let command = get(b, 112);
                    if command == 0 || plan.series > get(m, 144) {
                        return Err(Error::Dependencies);
                    }
                    end += 152;
                    Entry::History(Receipt {
                        plan,
                        command,
                        request: b[120..].try_into().unwrap(),
                    })
                };
                if item.key() <= prev {
                    return Err(Error::Dependencies);
                }
                prev = item.key();
                check(item);
                seen += 1;
            }
            if p[end..].iter().any(|&v| v != 0) {
                return Err(Error::Dependencies);
            }
        }
        if seen != n {
            return Err(Error::Dependencies);
        }
        Ok(Tail { pages, end })
    }
    pub(super) fn save_plan(
        &mut self,
        m: &mut Page,
        p: &mut Page,
        plan: SavedPlan,
        g: u64,
    ) -> Result<(), Error<F::Error>> {
        if matches!(
            plan.plan.start,
            atomfast_core::measurement::Start::History { .. }
        ) {
            return Err(Error::Dependencies);
        }
        self.save_entry(m, p, Entry::Live(plan), g)
    }
    pub(super) fn save_entry(
        &mut self,
        m: &mut Page,
        p: &mut Page,
        item: Entry,
        g: u64,
    ) -> Result<(), Error<F::Error>> {
        let mut found = None;
        let mut last = (0, 0);
        let mut duplicate = false;
        let tail = self.plans(m, p, |old| {
            last = old.key();
            if item.key() == last {
                found = Some(old)
            }
            if let (Entry::History(a), Entry::History(b)) = (old, item) {
                duplicate |= a.command == b.command || a.plan.series == b.plan.series;
            }
        })?;
        if duplicate {
            return Err(Error::Conflict);
        }
        if let Some(old) = found {
            return if old == item {
                Ok(())
            } else {
                Err(Error::Conflict)
            };
        }
        if item.key() <= last {
            return Err(Error::Conflict);
        }
        let n = count(m);
        let width = if matches!(item, Entry::History(_)) {
            152
        } else {
            80
        };
        let fresh = tail.pages == 0 || tail.end + width > p.len();
        let i = if fresh { tail.pages } else { tail.pages - 1 };
        if i >= PAGES {
            return Err(Error::Exhausted);
        }
        let k = FIRST + 5 * i;
        let bank = m[k] ^ 1;
        if fresh {
            p.fill(0);
            p[..4].copy_from_slice(b"M1PC");
            p[5] = i as u8;
            p[8..32].copy_from_slice(&self.instance());
        }
        let end = if fresh { 64 } else { tail.end };
        match item {
            Entry::Live(v) => {
                p[end..end + 80].copy_from_slice(&v.encode().ok_or(Error::Dependencies)?)
            }
            Entry::History(v) => {
                let bits = get(p, 40) | (1u64 << p[6]);
                put(p, 40, bits);
                p[end..end + 112].copy_from_slice(&v.plan.encode().ok_or(Error::Dependencies)?);
                put(p, end + 112, v.command);
                p[end + 120..end + 152].copy_from_slice(&v.request);
            }
        }
        p[4] = 2;
        p[6] += 1;
        p[7] = bank;
        put(p, 32, g);
        seal(p);
        self.stage(Region::Protected, place(i, bank), p)?;
        m[START..START + 2].copy_from_slice(&((n + 1) as u16).to_le_bytes());
        m[START + 2] = (i + 1) as u8;
        m[k] = bank;
        m[k + 1..k + 5].copy_from_slice(&p[60..64]);
        Ok(())
    }
    pub fn measurement_plan(
        &mut self,
        id: u64,
        rev: u64,
        d: &mut Descriptor,
        m: &mut Page,
        p: &mut Page,
    ) -> Result<Option<SavedPlan>, Error<F::Error>> {
        d.copy_from_slice(self.active_descriptor(p)?);
        self.measure_map(d, m)?;
        let mut saved = None;
        self.plans(m, p, |item| {
            if let Entry::Live(v) = item {
                if item.key() == (id, rev) {
                    saved = Some(v)
                }
            }
        })?;
        Ok(saved)
    }
    pub(crate) fn history_for_series(
        &mut self,
        series: u64,
        d: &mut Descriptor,
        m: &mut Page,
        p: &mut Page,
    ) -> Result<Option<HistoryPlan>, Error<F::Error>> {
        d.copy_from_slice(self.active_descriptor(p)?);
        self.measure_map(d, m)?;
        let mut saved = None;
        let mut duplicate = false;
        self.plans(m, p, |item| {
            if let Entry::History(v) = item {
                if v.plan.series == series {
                    duplicate |= saved.replace(v.plan).is_some()
                }
            }
        })?;
        if duplicate {
            return Err(Error::Dependencies);
        }
        Ok(saved)
    }
    pub(crate) fn history_receipt(
        &mut self,
        command: u64,
        d: &mut Descriptor,
        m: &mut Page,
        p: &mut Page,
    ) -> Result<Option<Receipt>, Error<F::Error>> {
        d.copy_from_slice(self.active_descriptor(p)?);
        self.measure_map(d, m)?;
        let mut saved = None;
        let mut duplicate = false;
        self.plans(m, p, |item| {
            if let Entry::History(v) = item {
                if v.command == command {
                    duplicate |= saved.replace(v).is_some()
                }
            }
        })?;
        if duplicate {
            return Err(Error::Dependencies);
        }
        Ok(saved)
    }
}
