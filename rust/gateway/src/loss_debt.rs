//! AFQ1 §154,249,279. Both masks and the interval mapping change at
//! the same root. An old page without proof is never treated as settled.
use super::*;
use sha2::{Digest, Sha256};
pub(super) const START: usize = 2176;
pub(super) const META: usize = 576;
#[derive(Clone, Copy)]
pub(super) enum Pin<'a> {
    Clear,
    Keep,
    Save(&'a [u8; 2944], export::Access),
}
pub(super) fn authority(a: export::Access) -> [u8; 48] {
    let mut r = [0; 48];
    for (i, n) in [
        a.epoch,
        a.eligible,
        a.debt,
        a.dependencies,
        u64::from(a.full_due),
        a.dictionary,
    ]
    .into_iter()
    .enumerate()
    {
        put(&mut r, 8 * i, n);
    }
    r
}
pub(super) fn frozen(p: &Page) -> bool {
    &p[META..META + 4] == b"AFP1"
}
pub(super) fn valid_tail(p: &Page, at: usize, t: Totals) -> bool {
    let end = at + 56 + PAGES;
    if at != 256 || !frozen(p) {
        return p[end..].iter().all(|&v| v == 0);
    }
    let n = wide(p, META + 8);
    p[end..META]
        .iter()
        .chain(&p[META + 4..META + 8])
        .chain(&p[META + 64..START])
        .all(|&v| v == 0)
        && n > 0
        && n <= t.count() as u64
        && wide(p, 72) > 0
        && wide(p, START + 32) == wide(p, 72)
        && &p[START..START + 8] == b"AFQ1\x01\0\0\0"
        && wide(p, START + 192) <= n
}
impl<F: Flash> Store<'_, F> {
    pub(super) fn pin_page(
        &mut self,
        d: &Descriptor,
        p: &mut Page,
        t: Totals,
        pin: Pin<'_>,
    ) -> Result<(), Error<F::Error>> {
        match pin {
            Pin::Clear => p.fill(0),
            Pin::Save(bytes, a) => {
                p.fill(0);
                p[184..216].copy_from_slice(&Sha256::digest(bytes));
                p[META..META + 4].copy_from_slice(b"AFP1");
                put(p, META + 8, t.count() as u64);
                p[META + 16..META + 64].copy_from_slice(&authority(a));
                p[START..].copy_from_slice(&bytes[..1920]);
            }
            Pin::Keep => {
                self.media
                    .read(Region::Protected, u32::from(d[BASE + 5]) * PAGE as u32, p)?;
                if !sealed(
                    p,
                    b"M1LQ",
                    self.instance(),
                    self.generation(),
                    &d[BASE + 16..BASE + 20],
                ) || !frozen(p)
                {
                    return Err(Error::Conflict);
                }
                p[..184].fill(0);
                p[216..META].fill(0);
            }
        }
        Ok(())
    }
}
const MIXED: &[u8; 4] = b"AFD3";
const TAG: &[u8; 4] = b"AFD2";

#[derive(Default, Debug, Copy, Clone, PartialEq, Eq)]
pub struct Debt {
    pub pending: u64,
    pub changed: u64,
    pub pinned: u64,
    pub full: u64,
}
pub(super) fn offset(p: &Page) -> usize {
    if &p[48..52] == TAG || &p[48..52] == MIXED {
        256
    } else {
        64
    }
}
pub(super) fn counts(p: &Page) -> &[u8] {
    let i = offset(p) + 56;
    &p[i..i + PAGES]
}
impl Debt {
    pub(super) fn read(t: Totals, d: &Descriptor, p: &Page) -> Option<Self> {
        if t == Totals::default() {
            return Some(Self::default());
        }
        if (t.lost == 0 && t.events == 0) || (offset(p) == 256 && t.count() == 0) {
            return None;
        }
        let new_target = Self {
            pending: if offset(p) == 64 {
                3
            } else {
                3 | (wide(p, 228) & !3)
            },
            ..Self::default()
        };
        if offset(p) == 64 {
            return (p[48..60] == [0; 12]).then_some(new_target);
        }
        let state = Self {
            pending: wide(p, 228),
            changed: wide(p, 236),
            pinned: wide(p, 72),
            full: wide(p, 80),
        };
        if (&p[48..52] == MIXED) != (t.environment != 0)
            || wide(p, 52) != t.environment
            || wide(p, 64) != wide(p, 32)
            || wide(p, 96) != t.last_id
            || p[152..184].iter().chain(&p[216..228]).any(|&x| x != 0)
            || (!frozen(p) && p[184..216] != [0; 32])
            || p[244..256] != [0; 12]
            || (state.pending > 3) != (t.environment != 0)
            || state.changed & !state.pending != 0
            || state.pinned > wide(p, 64)
            || state.full >= wide(p, 64)
            || (state.pinned == 0 && state.changed != 0)
            || (state.pinned != 0 && state.pinned <= state.full)
        {
            return None;
        }
        if p[88..96] != d[32..40] || p[104..128] != d[8..32] || p[128..152] != d[40..64] {
            return Some(new_target);
        }
        Some(state)
    }
    pub(super) fn write(self, d: &Descriptor, p: &mut Page, t: Totals, g: u64) {
        p[48..52].copy_from_slice(if t.environment == 0 { TAG } else { MIXED });
        put(p, 52, t.environment);
        put(p, 64, g);
        put(p, 72, self.pinned);
        put(p, 80, self.full);
        p[88..96].copy_from_slice(&d[32..40]);
        put(p, 96, t.last_id);
        p[104..128].copy_from_slice(&d[8..32]);
        p[128..152].copy_from_slice(&d[40..64]);
        put(p, 228, self.pending);
        put(p, 236, self.changed);
    }
    pub(super) fn mark(&mut self, old: Totals, new: Totals, stream: u32) {
        let mask = (u64::from(old.lost != new.lost) << (stream - 1))
            | (u64::from(
                old.events != new.events || old.events_without_detail != new.events_without_detail,
            ) << 1);
        self.pending |= mask;
        if self.pinned != 0 {
            self.changed |= mask;
        }
    }
}
impl<F: Flash> Store<'_, F> {
    pub fn loss_debt(&mut self, d: &mut Descriptor, p: &mut Page) -> Result<Debt, Error<F::Error>> {
        let t = self.loss_totals(d, p)?;
        Debt::read(t, d, p).ok_or(Error::Dependencies)
    }
    pub(super) fn update_debt(
        &mut self,
        d: &mut Descriptor,
        p: &mut Page,
        expected: Totals,
        state: Debt,
    ) -> Result<(), Error<F::Error>> {
        self.publish_pin(d, p, expected, state, Pin::Clear)
    }
    pub(super) fn publish_pin(
        &mut self,
        d: &mut Descriptor,
        p: &mut Page,
        expected: Totals,
        state: Debt,
        pin: Pin<'_>,
    ) -> Result<(), Error<F::Error>> {
        let g = self.generation().checked_add(1).ok_or(Error::Exhausted)?;
        let t = self.loss_totals(d, p)?;
        if t != expected || t.count() == 0 {
            return Err(Error::Conflict);
        }
        let mut saved = [0; PAGES];
        saved.copy_from_slice(counts(p));
        let (_, crc, _) = self.prepare_context(d, t, t, 0, g, p, pin, None, false)?;
        self.stage_summary(d, p, t, g, state, &saved, crc, pin)?;
        self.publish_status(d, p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn empty_loss_history_requires_zero_counters() {
        let d = [0; super::super::super::DESCRIPTOR];
        let p = [0; PAGE];
        assert_eq!(Debt::read(Totals::default(), &d, &p), Some(Debt::default()));
        for t in [
            Totals {
                last_id: 4,
                ..Totals::default()
            },
            Totals {
                environment: 1,
                ..Totals::default()
            },
            Totals {
                first_order: 1,
                ..Totals::default()
            },
        ] {
            assert!(Debt::read(t, &d, &p).is_none());
        }
    }

    #[test]
    fn legacy_counts_are_read_without_inventing_a_receipt() {
        let t = Totals {
            events: 2,
            ..Totals::default()
        };
        let mut p = [0; PAGE];
        let d = [0; super::super::super::DESCRIPTOR];
        p[120] = 2;
        assert_eq!(counts(&p)[0], 2);
        assert_eq!(
            Debt::read(t, &d, &p),
            Some(Debt {
                pending: 3,
                ..Debt::default()
            })
        );
        p[48] = 1;
        assert!(Debt::read(t, &d, &p).is_none());
    }
}
