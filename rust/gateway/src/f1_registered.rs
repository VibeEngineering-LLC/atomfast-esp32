//! GET-OBS projection for a settled local raw journal. Unrecognised objects,
//! recovery work, unresolved versions and incomplete lineage are fatal.
use super::*;
use crate::{
    afm_store::{batch, status, Descriptor, Store},
    catalog, registration,
    volume::FORMAT,
};
use atomfast_core::{
    afm::{page_crc, Slot},
    raw::{self, Timestamp},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Plan {
    pub generation: u64,
    pub boot: u64,
    pub limit: u64,
    pub projection: Hash,
    pub expected: Hash,
    pub config: Option<crate::settings::Active>,
}
impl Plan {
    pub fn ap_eligible(&self) -> bool {
        self.boot != 0
            && self.limit == 0
            && self.config.is_some_and(|a| {
                a.generation != 0
                    && a.selection.revision != 0
                    && a.peer
                        .is_some_and(|p| Some(p.device()) == a.selection.device && p.device() != 0)
            })
    }
    pub fn transition(
        &self,
        code: u8,
        boot: u64,
        generation: u64,
        limit: u64,
        root: Hash,
    ) -> Option<crate::f1_window::Transition> {
        if boot != self.boot.checked_add(1)?
            || generation != self.generation.checked_add(1)?
            || limit != self.limit
            || root != self.expected
        {
            return None;
        }
        let old = match code {
            1 => self.generation,
            2 | 3 => generation,
            _ => return None,
        };
        Some(crate::f1_window::Transition {
            old,
            new: generation,
            limit,
            root,
        })
    }
}
fn digest(bytes: &[u8]) -> Option<Hash> {
    let mut h = StreamHash::new()?;
    h.push(bytes)?;
    h.finish()
}
fn wide(p: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(p[at..at + 8].try_into().unwrap())
}
fn put(p: &mut [u8], at: usize, n: u64) {
    p[at..at + 8].copy_from_slice(&n.to_le_bytes())
}
fn blank(p: &Page) -> bool {
    p.iter().all(|&b| b == 255)
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Cfg {
    generation: u64,
    selection: u64,
    len: usize,
    crc: [u8; 4],
}
impl Cfg {
    fn page(&mut self, id: u32, p: &Page, active: u64) -> Option<()> {
        let bank = match id {
            19..=25 | 33 => 0,
            _ => 1,
        };
        if !matches!(id, 19 | 26 | 33 | 34) {
            return blank(p).then_some(());
        }
        let g = if (active & 1) == 1 - bank {
            active
        } else {
            active.saturating_sub(1)
        };
        if g == 0 {
            return blank(p).then_some(());
        }
        let n = u32::from_le_bytes(p[16..20].try_into().ok()?) as usize;
        if p[4] != 1
            || p[5] != bank as u8
            || p[7] != 1
            || wide(p, 8) != g
            || p[60..64] != page_crc(p).to_le_bytes()
            || !matches!(n, crate::selection_record::SIZE | crate::wifi_record::END)
        {
            return None;
        }
        if id < 33 {
            if &p[..4] != b"M1CF"
                || p[6] != 0
                || p[20..60] != [0; 40]
                || p[64 + n..].iter().any(|&v| v != 0)
            {
                return None;
            }
            let data = &p[64..64 + n];
            let (sel, _) = crate::selection_record::decode(data)?;
            crate::wifi_record::decode(data)?;
            *self = Self {
                generation: g,
                selection: sel.revision,
                len: n,
                crc: p[60..64].try_into().ok()?,
            };
        } else if &p[..4] != b"M1CS"
            || p[6] != 255
            || self.generation != g
            || self.len != n
            || self.crc != p[20..24]
            || p[24..60] != [0; 36]
            || p[64..].iter().any(|&v| v != 0)
        {
            return None;
        }
        Some(())
    }
}

const REG: usize = batch::END;
fn predict(p: &mut Page, g: u64, boot: u64) -> Option<()> {
    put(p, 32, g.checked_add(1)?);
    put(p, 64 + REG + 32, boot.checked_add(1)?);
    p[64 + REG + 56..64 + REG + 80].fill(0);
    p[60..64].fill(0);
    let crc = page_crc(p);
    p[60..64].copy_from_slice(&crc.to_le_bytes());
    Some(())
}

fn allowed(v: Volume, d: &Descriptor) -> bool {
    d[4] == 1
        && d[5] == 98
        && v.effective(d) == Some(v.binding)
        && d[194..208] == [0; 14]
        && d[status::SIZE..REG].iter().all(|&b| b == 0)
        && d[catalog::END..].iter().all(|&b| b == 0)
}

// Confirm both roots before allowing the earlier bank into the projection.
// A no-op recovery path must not publish a replacement, gap or checkpoint.
fn roots<F: Flash>(
    m: &mut Media<F>,
    v: Volume,
    d: &mut Descriptor,
    p: &mut Page,
    q: &mut Page,
) -> Option<(registration::Head, u64, [Hash; 2], Hash)> {
    if Volume::load(m, p).ok()? != v
        || v.binding.target != [0; 24]
        || v.binding.database_generation != 0
        || v.binding.revision != 1
        || v.accounting_area.is_none()
    {
        return None;
    }
    let mut st = Store::mount(m, FORMAT, v.instance, p, |d| allowed(v, d)).ok()?;
    let head = registration::check_lineage(&mut st, d, q).ok()?;
    let g = st.generation();
    if !st.settled() || head.boot == 0 || g < 2 || st.active_descriptor(p).ok()? != d {
        return None;
    }
    let mut hashes = [[0; 32]; 2];
    let bank = ((g - 1) & 1) as usize;
    hashes[bank] = digest(p)?;
    hashes[bank ^ 1] = digest(q)?;
    let prev = registration::read((&q[64..]).try_into().ok()?, v.instance)?;
    if prev.boot.checked_add(1)? != head.boot {
        return None;
    }
    predict(q, g - 1, prev.boot)?;
    if q != p {
        return None;
    }
    predict(p, g, head.boot)?;
    Some((head, g, hashes, digest(p)?))
}

pub fn project<F: Flash>(
    m: &mut Media<F>,
    v: Volume,
    pages: &mut [Page; 2],
    d: &mut Descriptor,
) -> Option<Plan> {
    pass(m, v, pages, d, |_| true)
}
/// The caller owns the physical link and must discard both candidates on
/// any failure, then independently compare the two durable copies.
pub fn inspect<F: Flash>(
    m: &mut Media<F>,
    v: Volume,
    pages: &mut [Page; 2],
    d: &mut Descriptor,
    mut emit: impl FnMut(u8, &[u8]) -> bool,
) -> Option<Plan> {
    let a = pass(m, v, pages, d, |b| emit(1, b))?;
    let b = pass(m, v, pages, d, |b| emit(2, b))?;
    (a == b).then_some(a)
}
/// One complete, independently checked F1B1 candidate. The callback sees
/// only the projection. Completion is conditional on the closing readback.
pub fn pass<F: Flash>(
    m: &mut Media<F>,
    v: Volume,
    [p, q]: &mut [Page; 2],
    d: &mut Descriptor,
    mut emit: impl FnMut(&[u8]) -> bool,
) -> Option<Plan> {
    let (head, g, hashes, expected) = roots(m, v, d, p, q)?;
    let config = crate::settings::load(m, p, None).ok()?;
    let cfg = config.map_or(0, |a| a.generation);
    let mut configs = [Cfg::default(); 2];
    let mut h = StreamHash::new()?;
    let mut send = |data: &[u8]| {
        h.push(data)?;
        emit(data).then_some(())
    };
    let mut header = [0; 128];
    header[..4].copy_from_slice(b"F1B1");
    header[4..8].copy_from_slice(&COUNT.to_le_bytes());
    header[8..32].copy_from_slice(&v.instance);
    for (i, n) in [g, head.boot, head.order, head.order]
        .into_iter()
        .enumerate()
    {
        put(&mut header, 32 + 8 * i, n)
    }
    send(&header)?;
    let mut st = Store::mount(m, FORMAT, v.instance, p, |r| r == d).ok()?;
    if !st.settled() || st.generation() != g {
        return None;
    }
    let sources = st.sources(d, q).ok()?;
    let catalog_hash = digest(q)?;
    let count = catalog::source_count(d) as usize;
    let prior_rows = digest(&q[128..128 + 48 * count.saturating_sub(1)])?;
    let mut prior_seen = false;
    let mut per_stream = [0u32; 64];
    let mut total = 0;
    let mut seq = 0u64;
    for (id, region, off) in sectors() {
        let mut b = block(id);
        let page = (off as usize) / PAGE;
        st.settings_media().read(region, off, p).ok()?;
        match id {
            19..=34 => {
                let c = &mut configs[(b[6] - 1) as usize];
                c.page(id, p, cfg)?;
                if matches!(id, 19 | 26 | 33 | 34) {
                    put(&mut b, 8, c.generation);
                    put(&mut b, 16, c.selection)
                }
                p.fill(0)
            }
            38..=39 if !blank(p) => {
                let row = FORMAT.validate(p).ok()?;
                let index = u16::try_from(row.number).ok()?;
                if index >= st.count() {
                    return None;
                }
                st.read_page(index, q).ok()?;
                if p != q {
                    return None;
                }
                b[4] = 3;
                put(&mut b, 8, row.generation);
                let mask = mask(p);
                put(&mut b, 24, mask);
            }
            3008..=7672 if page < usize::from(st.count()) => {
                if page % status::GROUP == 0 {
                    st.placement_group(v.binding, page / status::GROUP, d, q)
                        .ok()?;
                }
                let row = FORMAT.validate(p).ok()?;
                if row.number != page as u64 || row.generation > g {
                    return None;
                }
                b[4] = 1;
                put(&mut b, 8, row.generation);
                let mask = mask(p);
                put(&mut b, 24, mask);
                put(&mut b, 32, mask);
                for (i, data) in p[64..].chunks_exact(192).enumerate() {
                    let s = status::placement_status(q, page, i)?;
                    if data[24] == 0 {
                        if s != status::Status::EMPTY {
                            return None;
                        }
                        continue;
                    }
                    let slot: &Slot = data.try_into().ok()?;
                    let r = raw::decode(slot).ok()?;
                    seq = seq.checked_add(1)?;
                    if !registration::is_raw_stream(r.meta.stream) {
                        return None;
                    }
                    let index = (r.meta.stream & 0x7fff_ffff).checked_sub(1)? as usize;
                    let last = per_stream.get_mut(index)?;
                    *last = last.checked_add(1)?;
                    if !s.internal
                        || s.card
                        || s.correction
                        || s.state != status::State::Ready
                        || r.meta.instance != v.instance
                        || r.meta.version != 1
                        || r.meta.config_revision > cfg
                        || r.meta.seq != u64::from(*last)
                        || r.meta.registration_order != seq
                        || matches!(r.meta.timestamp, Timestamp::Derived(_))
                        || r.sample().is_none()
                        || !registration::covers(d, head, slot)
                        || !sources.accepts(slot, r.meta.dictionary_index)
                        || r.meta.boot >= head.boot
                    {
                        return None;
                    }
                }
            }
            7675 | 7676 => {
                let bank = (id - 7675) as usize;
                if digest(p)? != hashes[bank] {
                    return None;
                }
                let pg = wide(p, 32);
                b[4] = if pg == g { 1 } else { 2 };
                put(&mut b, 8, pg);
                if p[64 + REG + 56..64 + REG + 64] != [0; 8] {
                    p[64 + REG + 56..64 + REG + 64].fill(0);
                    p[60..64].fill(0);
                }
            }
            7743 | 7775 => {
                let bank = u8::from(id == 7775);
                if !encode(v, bank, q) || p != q {
                    return None;
                }
                p[185..191].fill(0);
                p[60..64].fill(0)
            }
            7741 | 7773 if !blank(p) => {
                let bank = u8::from(id == 7773);
                let active = d[registration::END + 5] == bank;
                let n = count.checked_sub(usize::from(!active))?;
                if !(1..=64).contains(&n) {
                    return None;
                }
                if active {
                    if digest(p)? != catalog_hash {
                        return None;
                    }
                } else {
                    let end = 128 + 48 * n;
                    if &p[..4] != b"M1SC"
                        || p[4..8] != [1, bank, n as u8, 0]
                        || p[8..32] != v.instance
                        || !(1..wide(d, registration::END + 8)).contains(&wide(p, 32))
                        || p[40..60] != [0; 20]
                        || p[60..64] != page_crc(p).to_le_bytes()
                        || p[64..128] != [0; 64]
                        || digest(&p[128..end])? != prior_rows
                        || p[end..].iter().any(|&v| v != 0)
                    {
                        return None;
                    }
                    prior_seen = true;
                }
                let bits = u64::MAX >> (64 - n);
                b[4] = if active { 1 } else { 2 };
                b[6] = bank + 1;
                put(&mut b, 8, wide(p, 32));
                put(&mut b, 24, bits);
                if active {
                    put(&mut b, 32, bits);
                }
                for k in 0..n {
                    let at = 128 + k * 48;
                    if p[at + 4] != 1 {
                        return None;
                    }
                    p[at + 8..at + 16].fill(0)
                }
                p[60..64].fill(0);
            }
            7805..=7902 | 7913..=7928 if !blank(p) => {
                let address = if id < 7913 { id - 7805 } else { id - 7805 - 10 };
                let logical = p[5] as usize;
                if logical >= 98 {
                    return None;
                }
                st.placement_group(v.binding, logical, d, q).ok()?;
                if d[80 + logical] == address as u8 {
                    if p != q {
                        return None;
                    }
                    b[4] = 1;
                } else {
                    // Only an older prefix from the two mapped spare sets.
                    if !d[178..194].contains(&(address as u8))
                        || p[..32] != q[..32]
                        || !(1..wide(q, 32)).contains(&wide(p, 32))
                        || p[40..60] != [0; 20]
                        || p[60..64] != page_crc(p).to_le_bytes()
                    {
                        return None;
                    }
                    let end = p[64..].chunks_exact(4).take_while(|w| *w != [0; 4]).count() * 4 + 64;
                    if end == 64 || p[64..end] != q[64..end] || p[end..].iter().any(|&v| v != 0) {
                        return None;
                    }
                    b[4] = 2;
                }
                put(&mut b, 8, wide(p, 32));
                for (k, word) in p[64..].chunks_exact(4).enumerate() {
                    let pos = logical * 1008 + k;
                    if pos >= seq as usize && word != [0; 4] {
                        return None;
                    }
                }
            }
            _ => {
                if !blank(p) {
                    return None;
                }
                p.fill(0)
            }
        }
        send(&b)?;
        send(p)?;
        total += 1;
    }
    if prior_seen != (count > 1)
        || u64::from(st.count()) != seq.div_ceil(21)
        || total != COUNT
        || seq != head.order
        || config != crate::settings::load(m, p, None).ok()?
        || roots(m, v, d, p, q)? != (head, g, hashes, expected)
    {
        return None;
    }
    Some(Plan {
        generation: g,
        boot: head.boot,
        limit: seq,
        projection: h.finish()?,
        expected,
        config,
    })
}
fn mask(p: &Page) -> u64 {
    p[64..]
        .chunks_exact(192)
        .enumerate()
        .fold(0, |mask, (i, slot)| mask | (u64::from(slot[24] != 0) << i))
}

#[cfg(test)]
#[path = "f1_registered_tests.rs"]
mod tests;
