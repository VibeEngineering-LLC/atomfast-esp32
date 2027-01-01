//! Reassemble AFJ1 attempts in registration order. No physical-sector order
//! is assumed. Each request has private index storage between BLE turns.
use super::*;
use atomfast_core::measurement::Counts;

pub const INDEX_BYTES: usize = N * 15 * 2;
#[derive(Default, Debug)]
pub struct Summary {
    pub rows: usize,
    pub valid: usize,
    pub total: Counts,
    pub plan: Option<(u64, u64)>,
    pub statistics: crate::measure_summary::Statistics,
}

// Local uncorrected M1 is append-only. Logical slots are stable even when
// a growing page moves to another physical sector. Refresh its mapping on
// each turn and exclude all sequence numbers beyond the initial cut.
pub const PAGE_BUDGET: usize = 8;
pub const ROW_BUDGET: usize = 32;
#[derive(Default)]
pub struct Walk {
    instance: [u8; 24],
    boot: u64,
    order: u64,
    generation: u64,
    id: u64,
    catalog: bool,
    limit: usize,
    scan: usize,
    cursor: usize,
    previous: u64,
    seen: usize,
    result: u32,
    attempt: u32,
    successful: bool,
    review: Option<measure_record::Review>,
    parts: usize,
    out: Summary,
    closed: bool,
    single: bool,
    budget: usize,
    pub(crate) dictionary: u64,
}
impl Walk {
    // The index describes the original append-only prefix. Keep it across
    // both passes, even if the physical page mapping has since changed.
    pub(crate) fn rewind(&mut self, rows: usize, budget: usize) {
        *self = Self {
            instance: self.instance,
            boot: self.boot,
            order: self.order,
            generation: self.generation,
            id: self.id,
            limit: self.limit,
            scan: N,
            out: Summary {
                rows,
                ..Summary::default()
            },
            budget,
            ..Self::default()
        }
    }
    pub(crate) fn catalog() -> Self {
        Self {
            catalog: true,
            ..Self::default()
        }
    }

    pub(crate) fn csv(id: u64) -> Self {
        Self {
            single: true,
            ..Self::new(id)
        }
    }
    pub fn new(id: u64) -> Self {
        Self {
            id,
            ..Self::default()
        }
    }
}
pub(crate) enum Item<'a> {
    Part(&'a Record),
    Parent(usize, usize, u64, &'a Record, bool),
}
impl<F: Flash> Store<'_, F> {
    /// A failure invalidates the walk and any tentative output. Keep the
    /// same private index until Some(summary). Never expose partial rows.
    pub fn walk_attempts(
        &mut self,
        w: &mut Walk,
        index: &mut [u8],
        d: &mut Descriptor,
        m: &mut Page,
        p: &mut Page,
        mut emit: impl FnMut(usize, usize, &Record, bool) -> bool,
    ) -> Result<Option<Summary>, Error<F::Error>> {
        self.walk_items(w, index, d, m, p, |item| match item {
            Item::Parent(i, n, _, r, u) => emit(i, n, r, u),
            Item::Part(_) => true,
        })
    }
    pub(crate) fn walk_items(
        &mut self,
        w: &mut Walk,
        index: &mut [u8],
        d: &mut Descriptor,
        m: &mut Page,
        p: &mut Page,
        mut emit: impl FnMut(Item<'_>) -> bool,
    ) -> Result<Option<Summary>, Error<F::Error>> {
        if w.closed || self.uncertain() || self.staged() || (!w.catalog && w.id == 0) {
            return Err(Error::Conflict);
        }
        w.closed = true;
        d.copy_from_slice(self.active_descriptor(p)?);
        let scratch = self.measure_map(d, m)?;
        let n = get(m, 40) as usize;
        let head = registration::read(d, self.instance()).ok_or(Error::Dependencies)?;
        if w.generation == 0 {
            w.instance = self.instance();
            w.boot = head.boot;
            w.order = head.order;
            w.limit = n;
            index.get_mut(..2 * n).ok_or(Error::Exhausted)?.fill(0);
            if n == 0 {
                return Ok(Some(Summary::default()));
            }
            self.measure_words(d, m, p, &scratch, None, false)?;
        } else if self.instance() != w.instance
            || head.boot != w.boot
            || head.order < w.order
            || n < w.limit
            || self.generation() < w.generation
        {
            return Err(Error::Conflict);
        }
        w.generation = self.generation();
        let index = index.get_mut(..2 * w.limit).ok_or(Error::Exhausted)?;
        let mut reads = 0;
        if w.scan < N {
            while w.scan < N && reads < PAGE_BUDGET {
                let i = w.scan;
                w.scan += 1;
                if count(m, i) == 0 {
                    continue;
                }
                self.measure_data(m, i, p)?;
                reads += 1;
                for j in 0..count(m, i) {
                    let r = row(p, j);
                    let seq = get(r, 8);
                    if !(1..=n as u64).contains(&seq)
                        || get(r, 16) > head.order
                        || get(r, 24) > head.boot
                    {
                        return Err(Error::Dependencies);
                    }
                    if seq > w.limit as u64 {
                        continue;
                    }
                    if get(r, 16) > w.order {
                        return Err(Error::Dependencies);
                    }
                    let k = (seq as usize - 1) * 2;
                    if index[k] != 0 {
                        return Err(Error::Dependencies);
                    }
                    index[k] = i as u8 + 1;
                    index[k + 1] = j as u8;
                    if p[6] == 4 && (w.catalog || get(r, 64) == w.id) {
                        w.out.rows += 1;
                    }
                }
            }
            w.closed = false;
            return Ok(None);
        }
        let mut cached = N;
        for _ in 0..if w.budget == 0 {
            ROW_BUDGET
        } else {
            w.budget.min(ROW_BUDGET)
        } {
            if w.cursor == w.limit {
                break;
            }
            let i = usize::from(index[2 * w.cursor]).wrapping_sub(1);
            let j = usize::from(index[2 * w.cursor + 1]);
            if i >= N || j >= count(m, i) {
                return Err(Error::Dependencies);
            }
            if cached != i {
                if reads == PAGE_BUDGET {
                    break;
                }
                self.measure_data(m, i, p)?;
                reads += 1;
                cached = i;
            }
            let r = row(p, j);
            w.cursor += 1;
            if get(r, 8) != w.cursor as u64
                || get(r, 16) <= w.previous
                || get(r, 16) > w.order
                || get(r, 24) > w.boot
            {
                return Err(Error::Dependencies);
            }
            w.previous = get(r, 16);
            let dict = get(p, 40);
            if let Some(review) = w.review.as_mut() {
                if p[6] != 6 || w.parts == 0 {
                    return Err(Error::Dependencies);
                }
                review.part(dict, r).ok_or(Error::Dependencies)?;
                if w.single && get(review.parent(), 64) == w.id && !emit(Item::Part(r)) {
                    return Err(Error::Exhausted);
                }
                w.parts -= 1;
            } else {
                let segments = get(r, 248);
                if p[6] != 4 || !(1..=checkpoint::MAX_SEGMENTS as u64).contains(&segments) {
                    return Err(Error::Dependencies);
                }
                w.parts = (segments - 1).div_ceil(3) as usize;
                if w.parts > w.limit - w.cursor {
                    return Err(Error::Dependencies);
                }
                w.review = Some(
                    measure_record::Review::new(w.instance, dict, *r).ok_or(Error::Dependencies)?,
                );
            }
            if w.parts != 0 {
                continue;
            }
            let review = w.review.take().ok_or(Error::Dependencies)?;
            let (c, unknown) = review.finish().ok_or(Error::Dependencies)?;
            let parent = review.parent();
            let series = get(parent, 64);
            if w.catalog && series != w.id {
                // A single local writer allocates strictly increasing series.
                if series < w.id {
                    return Err(Error::Dependencies);
                }
                w.id = series;
                w.out.plan = None;
                w.attempt = 0;
                w.result = 0;
                w.successful = false;
            }
            if series == w.id {
                let out = &mut w.out;
                let plan = (get(parent, 176), get(parent, 184));
                let result = u32::from_le_bytes(parent[72..76].try_into().unwrap());
                let attempt = u32::from_le_bytes(parent[76..80].try_into().unwrap());
                // An append-only local run starts at result 1. Retrying a
                // successful result would count it twice in the summary.
                let new_result = w.result.checked_add(1) == Some(result) && attempt == 1;
                let retry = w.result == result && !w.successful && w.attempt + 1 == attempt;
                if out.plan.is_some_and(|k| k != plan) || !(new_result || retry) {
                    return Err(Error::Dependencies);
                }
                out.plan = Some(plan);
                w.result = result;
                w.attempt = attempt;
                w.successful = parent[61] == 1;
                if w.successful && !w.catalog {
                    if !out.statistics.push(c) {
                        return Err(Error::Dependencies);
                    }
                    out.valid += 1;
                    out.total = out.statistics.total();
                }
                if !emit(Item::Parent(w.seen, out.rows, dict, parent, unknown)) {
                    return Err(Error::Exhausted);
                }
                w.seen += 1;
                if w.single {
                    w.dictionary = dict;
                    w.closed = false;
                    return Ok(None);
                }
            }
        }
        if w.cursor < w.limit {
            w.closed = false;
            return Ok(None);
        }
        if w.review.is_some() || w.seen != w.out.rows {
            return Err(Error::Dependencies);
        }
        Ok(Some(core::mem::take(&mut w.out)))
    }
    /// Synchronous adapter for offline callers.
    pub fn visit_attempts(
        &mut self,
        id: u64,
        index: &mut [u8],
        d: &mut Descriptor,
        m: &mut Page,
        p: &mut Page,
        mut emit: impl FnMut(usize, usize, &Record, bool) -> bool,
    ) -> Result<Summary, Error<F::Error>> {
        let mut walk = Walk::new(id);
        loop {
            if let Some(sum) = self.walk_attempts(&mut walk, index, d, m, p, &mut emit)? {
                return Ok(sum);
            }
        }
    }
}
