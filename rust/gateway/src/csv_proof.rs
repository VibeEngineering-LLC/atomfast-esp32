//! A single deferred compatible CSV row. The 256-byte parent and
//! reviewed segments and address table occupy the unsent tail of the private HTTP buffer.
use super::{preview::Positions, Flash, Journal, Page};
use atomfast_core::{
    afm::SLOTS, history_plan::HistoryPlan, measure_record::Record, raw, replay::Members,
};
fn word_at(b: &[u8], k: usize) -> u64 {
    u64::from_le_bytes(b[k..k + 8].try_into().unwrap())
}
// Half-open by default. A packet closing a segment at its exact end
// belongs to it only if the committed last timestamp proves inclusion.
fn locate(parts: &[[u8; 48]], t: u64) -> Option<usize> {
    let i = parts.partition_point(|s| word_at(s, 8) < t);
    for k in i..parts.len() {
        let s = &parts[k];
        if word_at(s, 0) > t {
            break;
        }
        let count = u32::from_le_bytes(s[40..44].try_into().unwrap());
        if word_at(s, 8) > t || (count != 0 && word_at(s, 24) == t) {
            return Some(k);
        }
    }
    None
}
pub(crate) struct Proof {
    generation: u64,
    next: u16,
    pages: u16,
    keys: Positions,
    cursor: u64,
    members: Option<Members>,
    source: Option<(u32, crate::catalog::Source)>,
    pub utc: i64,
}
impl<F: Flash> Journal<'_, F> {
    pub(crate) fn begin_csv(&self, utc: i64, buf: &mut [u8]) -> Option<Proof> {
        if !self.settled() {
            return None;
        }
        let n = usize::try_from(word_at(buf.get(..256)?, 248)).ok()?;
        if !(1..=448).contains(&n) {
            return None;
        }
        buf.get_mut(256 + 48 * n..)?.fill(0);
        Some(Proof {
            generation: self.prefix_generation,
            next: 0,
            pages: self.store.count(),
            keys: Positions::default(),
            cursor: 0,
            members: None,
            source: None,
            utc,
        })
    }
    pub(crate) fn csv_proof(
        &mut self,
        j: &mut Proof,
        plan: Option<&HistoryPlan>,
        dict: u64,
        buf: &mut [u8],
        p: &mut Page,
    ) -> Result<Option<(u64, u64)>, ()> {
        if !self.settled() || j.generation != self.prefix_generation {
            return Err(());
        }
        let (parent, table) = buf.split_at_mut_checked(256).ok_or(())?;
        let r: &Record = (&*parent).try_into().map_err(|_| ())?;
        let (parts, table) = table
            .split_at_mut_checked(48 * word_at(r, 248) as usize)
            .ok_or(())?;
        let parts = parts.as_chunks::<48>().0;
        let table = table.as_chunks_mut::<3>().0;
        let word = |k: usize| u64::from_le_bytes(r[k..k + 8].try_into().unwrap());
        if (plan.is_some() && parts.len() != 1)
            || word(120) == 0
            || word(128) != 0
            || parts.iter().any(|s| s[47] & 0x80 != 0)
            || !(1..=3).contains(&r[60])
        {
            return Err(());
        }
        if j.members.is_none() {
            for _ in 0..8 {
                if j.next == j.pages {
                    break;
                }
                let page = j.next;
                self.store.read_page(page, p).map_err(|_| ())?;
                j.next += 1;
                for (i, b) in p[64..].as_chunks::<192>().0.iter().enumerate() {
                    if b[24] != 1 || b[..24] != self.instance() {
                        continue;
                    }
                    let v = raw::decode(b).map_err(|_| ())?;
                    if v.meta.boot != word(24)
                        || v.meta.registration_order >= word(16)
                        || locate(parts, v.mono_us).is_none()
                    {
                        continue;
                    }
                    j.keys
                        .insert(table, v.meta.seq, page as usize * SLOTS + i)
                        .map_err(|_| ())?;
                }
            }
            if j.next < j.pages {
                return Ok(None);
            }
            if j.keys.count != word(120) {
                return Err(());
            }
            j.members = Some(Members::new(self.instance(), plan, j.keys.count));
            j.cursor = j.keys.first;
            return Ok(None);
        }
        let mut cache = None;
        for _ in 0..16 {
            let Some(loc) = j.keys.at(table, j.cursor) else {
                if j.cursor >= j.keys.last {
                    return Err(());
                }
                j.cursor += 1;
                continue;
            };
            let page = loc / SLOTS;
            if page >= j.pages as usize {
                return Err(());
            }
            if cache != Some(page) {
                self.store.read_page(page as u16, p).map_err(|_| ())?;
                cache = Some(page)
            }
            let v = raw::decode(&p[64..].as_chunks::<192>().0[loc % SLOTS]).map_err(|_| ())?;
            if v.meta.instance != self.instance() || v.meta.seq != j.cursor {
                return Err(());
            }
            let idx = v.meta.dictionary_index;
            if j.source.is_none() {
                j.source = Some((idx, self.store.source(idx, p).map_err(|_| ())?));
                cache = None;
            }
            let (key, src) = j.source.ok_or(())?;
            if idx != key
                || v.meta.source_id != src.source_id
                || v.meta.config_revision != src.config_revision
                || src.dictionary_revision != dict
            {
                return Err(());
            }
            let k = locate(parts, v.mono_us).ok_or(())?;
            j.members
                .as_mut()
                .ok_or(())?
                .add(&v, r, plan, &parts[k], k)
                .ok_or(())?;
            if j.cursor == j.keys.last {
                if !j.members.take().ok_or(())?.verify(r, plan) {
                    return Err(());
                }
                return Ok(Some((j.keys.first, j.keys.last)));
            }
            j.cursor += 1;
        }
        Ok(None)
    }
}
