//! F1ER is part of the protected dictionary, not a guess from a legacy id.
use super::*;

const MAGIC: &[u8; 8] = b"F1ER\x01\0\0\0";
const _: () = assert!(END_ENV == 4040 && PAGE == 4096);

pub(in super::super) fn ordinal(id: u64) -> Option<u64> {
    if id == 0 {
        return Some(0);
    }
    (id <= atomfast_core::loss::LAST_ID && matches!(id % 8, 1..=5)).then_some(1 + id / 8)
}

pub(in super::super) fn issue(previous: u64, reason: u8) -> Option<u64> {
    let n = ordinal(previous)?;
    if n >= 1 << 53 || !(1..=5).contains(&reason) {
        return None;
    }
    Some(n * 8 + u64::from(reason))
}

pub(super) fn valid(p: &Page, t: Totals) -> bool {
    let n = wide(p, END_ENV + 8);
    &p[END_ENV..END_ENV + 8] == MAGIC
        && ordinal(t.last_id) == Some(n)
        && n != 0
        && p[END_ENV + 16..].iter().all(|&v| v == 0)
}

pub(super) fn stamp(p: &mut Page, prev: Totals, next: Totals) -> Option<()> {
    let before = ordinal(prev.last_id)?;
    let after = ordinal(next.last_id)?;
    if after == 0 || (next.last_id != prev.last_id && after != before + 1) {
        return None;
    }
    p[END_ENV..END_ENV + 8].copy_from_slice(MAGIC);
    put(p, END_ENV + 8, after);
    Some(())
}

impl<F: Flash> Store<'_, F> {
    /// Resolve a source against the writer's authenticated current or staged descriptor.
    pub fn f1_loss_index(
        &mut self,
        source: u32,
        d: &Descriptor,
        p: &mut Page,
    ) -> Result<Option<u32>, Error<F::Error>> {
        let t = self.summary(d, p, self.generation().saturating_add(1))?;
        self.contexts(t, p)?;
        Ok(match source {
            1 => Some(1),
            crate::afm_store::events::STREAM => Some(2),
            _ => (3..=64).find(|&i| entry(p, i).is_some_and(|r| r.0 == source)),
        })
    }

    /// Caller holds the writer for the entire cut. Capture once before emitting F1H1.
    pub fn f1_loss_snapshot(
        &mut self,
        d: &mut Descriptor,
        p: &mut Page,
        contexts: &mut [u8; 1184],
    ) -> Result<[u8; 24], Error<F::Error>> {
        let t = self.loss_totals(d, p)?;
        self.contexts(t, p)?;
        let mut header = [0; 24];
        header[..16].copy_from_slice(&p[END_ENV..END_ENV + 16]);
        put(&mut header, 16, t.last_id);
        contexts.copy_from_slice(&p[64..END_ROWS]);
        Ok(header)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_and_format() {
        assert_eq!(issue(0, 3), Some(3));
        assert_eq!(issue(3, 4), Some(12));
        assert_eq!(issue(12, 4), Some(20));
        for code in [0, 6, 7] {
            assert_eq!(issue(3, code), None);
            assert_eq!(ordinal(8 + u64::from(code)), None);
        }
        let last = (1u64 << 56) - 3;
        assert_eq!(issue(last - 8, 5), Some(last));
        assert_eq!(issue(last, 1), None);
        assert_eq!(ordinal(last + 8), None);
        let mut page = [0; PAGE];
        let t = Totals {
            lost: 2,
            last_id: 12,
            ..Totals::default()
        };
        assert!(!valid(&page, t));
        let old = Totals {
            lost: 1,
            last_id: 3,
            ..Totals::default()
        };
        stamp(&mut page, old, t).unwrap();
        assert!(valid(&page, t));
        for i in [4040, 4044, 4048, 4056, 4095] {
            page[i] ^= 1;
            assert!(!valid(&page, t));
            page[i] ^= 1;
        }
    }
}

impl<F: Flash> Store<'_, F> {
    /// Local F1L1, never AFQ1. Full traversal is required without a verified
    /// change chain. The caller must budget this before holding the writer.
    /// None means that the selected root has no loss snapshot.
    pub fn f1_loss_projection(
        &mut self,
        d: &mut Descriptor,
        p: &mut Page,
        out: &mut [u8; 2944],
    ) -> Result<Option<[u8; 32]>, Error<F::Error>> {
        d.copy_from_slice(self.active_descriptor(p)?);
        self.f1_staged_projection(d, p, out)
    }

    fn verify_selected(&mut self, d: &Descriptor, p: &mut Page) -> Result<(), Error<F::Error>> {
        if self.uncertain() || self.reload || self.active_descriptor(p)? != d {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    /// Read back under the newly selected root, before or after copy-back.
    pub fn f1_staged_loss(
        &mut self, index: usize, d: &Descriptor, p: &mut Page,
    ) -> Result<Interval, Error<F::Error>> {
        self.verify_selected(d, p)?;
        let t = self.summary(d, p, self.generation())?;
        let mask = self.contexts(t, p)?;
        if index >= t.count() {
            return Err(Error::InvalidEdit);
        }
        self.loss_page(d, index / ROWS, t.count(), p, self.generation())?;
        row(p, index % ROWS)
            .filter(|v| mask & (1 << v.context()) != 0)
            .ok_or(Error::Dependencies)
    }

    pub fn f1_staged_projection(
        &mut self, d: &Descriptor, p: &mut Page, out: &mut [u8; 2944],
    ) -> Result<Option<[u8; 32]>, Error<F::Error>> {
        use sha2::{Digest, Sha256};
        out.fill(0);
        self.verify_selected(d,p)?;
        let volume = crate::volume::Volume::load(self.media, p)?;
        let area = volume.accounting_area.ok_or(Error::Dependencies)?;
        let t = self.summary(d, p, self.generation())?;
        if volume.instance != self.instance()
            || area == [0; 24]
            || area == d[8..32]
            || volume.effective(d).is_none()
        {
            return Err(Error::Conflict);
        }
        if t.count() == 0 {
            return Ok(None);
        }
        let full = Debt::read(t, d, p).ok_or(Error::Dependencies)?.full;
        self.contexts(t, p)?;
        let mut catalog = Sha256::new();
        let mut rows = 0u8;
        for i in 1..=64u32 {
            let (stream, lost) = match i {
                1 => (1, t.lost - t.environment),
                2 => (crate::afm_store::events::STREAM, t.events),
                _ => match entry(p, i) {
                    Some(v) => v,
                    None => break,
                },
            };
            rows += 1;
            catalog.update(u64::from(i).to_le_bytes());
            catalog.update(self.instance());
            catalog.update(stream.to_le_bytes());
            put(out, 384 + 24 * (i as usize - 1), lost);
        }
        out[132] = rows;
        out[160..192].copy_from_slice(&catalog.finalize());
        out[1920..2432].copy_from_slice(&p[END_ROWS + 1024..END_ROWS + 1536]);
        out[2432..].copy_from_slice(&p[END_ROWS..END_ROWS + 512]);
        for (offset, value) in [
            (32, wide(d, BASE + 8)),
            (40, full),
            (48, t.events),
            (56, t.lost),
            (64, t.events_without_detail),
            (72, t.without_detail),
            (80, t.first_order),
            (88, t.last_order),
            (192, t.count() as u64),
            (232, wide(p, UNCONFIRMED)),
            (240, u64::from(t.events_without_detail != 0) << 1),
        ] {
            put(out, offset, value);
        }
        out[128] = 1 | (u8::from(t.events_without_detail != 0) << 3);
        out[136..160].copy_from_slice(&self.instance());
        // Recheck every sealed page and collect comparable bounds in one pass.
        let mut bounds = Bounds::default();
        if self.validate_losses(d, p, |v| bounds.observe(v))? != t {
            return Err(Error::Conflict);
        }
        if t.events_without_detail == 0 {
            if let Some(boot) = bounds.boot.filter(|&boot| boot != 0) {
                out[128] |= 6;
                put(out, 96, boot);
                put(out, 104, bounds.min);
                put(out, 112, boot);
                put(out, 120, bounds.max);
            }
        }
        if bounds.unknown {
            out[128] |= 64;
        }
        out[..8].copy_from_slice(b"F1L1\x01\0\0\0");
        out[8..32].copy_from_slice(&area);
        Ok(Some(Sha256::digest(out).into()))
    }
}

#[derive(Default)]
struct Bounds {
    boot: Option<u64>,
    min: u64,
    max: u64,
    unknown: bool,
}

impl Bounds {
    fn observe(&mut self, v: Interval) {
        self.unknown |= v.flags & OUTCOME_UNKNOWN != 0;
        self.min = if self.boot.is_none() {
            v.start_us
        } else {
            self.min.min(v.start_us)
        };
        self.max = self.max.max(v.end_us);
        self.boot = Some(match self.boot {
            Some(old) if old != v.boot => 0,
            _ => v.boot,
        });
    }
}
