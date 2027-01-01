//! M1MA: UTC provenance for live attempts, protected pair 35 / 67.
//! The measurement index publishes the exact bank, generation and CRC.
//! A bit certifies an exact affine start reconstructed from the end.
//! Other proven starts have an explicit entry. Zero means no evidence.
use super::*;
const END: usize = 64 + 465;
const MAX: usize = (PAGE - END) / 10;
const LINK: core::ops::Range<usize> = 48..60;
fn count(p: &Page) -> usize {
    u16::from_le_bytes([p[6], p[7]]) as usize
}
fn key(p: &Page, i: usize) -> usize {
    let k = END + 10 * i;
    u16::from_le_bytes([p[k], p[k + 1]]) as usize
}
fn physical(bank: u8) -> u32 {
    35 + 32 * u32::from(bank)
}
fn linear(p: &Page, seq: usize) -> bool {
    p[64 + (seq - 1) / 8] & (1 << ((seq - 1) % 8)) != 0
}
fn instant(r: &Record) -> Option<i64> {
    if !matches!(r[60], 1..=3) {
        return None;
    }
    let dt = get(r, 96).checked_sub(get(r, 88))?;
    (get(r, 40) as i64).checked_sub(i64::try_from(dt).ok()?)
}
pub(crate) fn start(p: &Page, r: &Record) -> Option<i64> {
    let seq = usize::try_from(get(r, 8)).ok()?;
    if !(1..=3720).contains(&seq) {
        return None;
    }
    if linear(p, seq) {
        return instant(r);
    }
    let mut lo = 0;
    let mut hi = count(p).min(MAX);
    while lo < hi {
        let i = (lo + hi) / 2;
        match key(p, i).cmp(&seq) {
            core::cmp::Ordering::Equal => return Some(get(p, END + i * 10 + 2) as i64),
            core::cmp::Ordering::Less => lo = i + 1,
            core::cmp::Ordering::Greater => hi = i,
        }
    }
    None
}
// This cache is subordinate to the attempt record. When exceptions
// fill the page the clock log remains the only evidence for that start.
// Never block a measurement or guess the start from the final offset.
fn extra_fits(p: &Page, r: &Record, utc: i64) -> bool {
    count(p) < MAX || instant(r) == Some(utc)
}
fn add(p: &mut Page, r: &Record, utc: i64) -> bool {
    let Ok(seq) = usize::try_from(get(r, 8)) else {
        return false;
    };
    if !(1..=3720).contains(&seq) || utc <= 0 || linear(p, seq) {
        return false;
    }
    let n = count(p);
    if n > MAX || (n > 0 && key(p, n - 1) >= seq) {
        return false;
    }
    if instant(r) == Some(utc) {
        p[64 + (seq - 1) / 8] |= 1 << ((seq - 1) % 8);
    } else {
        if n >= MAX {
            return false;
        }
        let k = END + n * 10;
        p[k..k + 2].copy_from_slice(&(seq as u16).to_le_bytes());
        put(p, k + 2, utc as u64);
        p[6..8].copy_from_slice(&((n + 1) as u16).to_le_bytes());
    }
    true
}
impl<F: Flash> Store<'_, F> {
    pub(super) fn anchors(&mut self, m: &Page, p: &mut Page) -> Result<(), Error<F::Error>> {
        let link = &m[LINK];
        if link == [0; 12] {
            p.fill(0);
            return Ok(());
        }
        if &link[..5] != b"M1MA\x01" || link[5] > 1 || link[6..8] != [0; 2] {
            return Err(Error::Dependencies);
        }
        self.media
            .read(Region::Protected, physical(link[5]) * PAGE as u32, p)?;
        let n = count(p);
        let limit = get(m, 40);
        if p[..6] != link[..6]
            || p[8..32] != self.instance()
            || !(1..=get(m, 32)).contains(&get(p, 32))
            || p[40..60] != [0; 20]
            || p[60..64] != link[8..12]
            || p[60..64] != page_crc(p).to_le_bytes()
            || n > MAX
            || p[END + n * 10..].iter().any(|&v| v != 0)
            || limit > 3720
            || (limit as usize + 1..=3720).any(|s| linear(p, s))
        {
            return Err(Error::Dependencies);
        }
        let mut prior = 0;
        for i in 0..n {
            let seq = key(p, i);
            if seq <= prior
                || seq as u64 > limit
                || linear(p, seq)
                || get(p, END + i * 10 + 2) as i64 <= 0
            {
                return Err(Error::Dependencies);
            }
            prior = seq;
        }
        Ok(())
    }
    pub(super) fn save_anchor(
        &mut self,
        m: &mut Page,
        p: &mut Page,
        r: &Record,
        g: u64,
    ) -> Result<(), Error<F::Error>> {
        let utc = get(m, 152) as i64;
        put(m, 152, 0);
        if utc == 0 {
            return Ok(());
        }
        self.anchors(m, p)?;
        if !extra_fits(p, r, utc) {
            return Ok(());
        }
        if !add(p, r, utc) {
            return Err(Error::Exhausted);
        }
        let bank = m[53] ^ 1;
        p[..5].copy_from_slice(b"M1MA\x01");
        p[5] = bank;
        p[8..32].copy_from_slice(&self.instance());
        put(p, 32, g);
        seal(p);
        self.stage(Region::Protected, physical(bank), p)?;
        m[48..54].copy_from_slice(&p[..6]);
        m[56..60].copy_from_slice(&p[60..64]);
        Ok(())
    }
    pub(crate) fn read_anchors(
        &mut self,
        d: &mut Descriptor,
        m: &mut Page,
        p: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        d.copy_from_slice(self.active_descriptor(p)?);
        self.measure_map(d, m)?;
        self.anchors(m, p)
    }
}
#[test]
fn affine_and_exception_slots_never_alias() {
    let mut p = [0; 4096];
    let mut r = [0; 256];
    r[60] = 2;
    put(&mut r, 40, 5000);
    put(&mut r, 96, 300);
    for seq in 1..=3720 {
        put(&mut r, 8, seq);
        let utc = if seq <= MAX as u64 { 500 } else { 4700 };
        if seq == MAX as u64 + 1 {
            assert!(!extra_fits(&p, &r, 501));
            assert_eq!(start(&p, &r), None);
        }
        assert!(extra_fits(&p, &r, utc));
        assert!(add(&mut p, &r, utc));
        assert_eq!(start(&p, &r), Some(utc));
    }
    assert_eq!(count(&p), MAX);
    assert!(!add(&mut p, &r, 4700));
}
