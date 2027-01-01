//! Observation is strictly subsequent to committed, independently reread data.
use super::*;
impl<F: Flash> Store<'_, F> {
    pub(super) fn observe_event(
        &mut self,
        slot: &Slot,
        expected: &Slot,
        g: u64,
        dictionary: u64,
        d: &mut Descriptor,
        map: &mut Page,
        p: &mut Page,
    ) -> bool {
        if get(map, 48) != dictionary || get(map, 32) != g || slot != expected {
            return false;
        }
        let seq = get(slot, 8);
        let mut loss = [0; 88];
        let summary: &mut [u8; 2944] = (&mut map[..2944]).try_into().unwrap();
        let Ok(snapshot) = self.f1_loss_projection(d, p, summary) else {
            return false;
        };
        if seq <= CAPACITY as u64 {
            if snapshot.is_some() {
                return false;
            }
        } else {
            let removed = seq - CAPACITY as u64;
            if snapshot.is_none()
                || get(summary, 48) != removed
                || get(summary, 56) != 0
                || get(summary, 64) != 0
                || get(summary, 192) != 1
                || get(summary, 232) != removed
            {
                return false;
            }
            let Ok(x) = self.loss(0, d, p) else {
                return false;
            };
            if !x.event()
                || x.first != 1
                || x.last() != Some(removed)
                || x.boot != get(slot, 24)
                || x.basis % 8 != 5
                || x.version != 1
                || x.attempt != 0
            {
                return false;
            }
            let Some(data) = x.encode() else { return false };
            put(&mut loss, 0, removed);
            put(&mut loss, 8, x.basis);
            loss[16] = 5;
            loss[24..].copy_from_slice(&data);
        }
        // Actual local events must be stored verbatim. A test schedule is not
        // inferred from payload similarity or from its position within a burst.
        let mut e = [0; 512];
        put(&mut e, 16, g);
        put(&mut e, 32, crate::f1_observer::records::time(get(slot, 32)));
        e[72..96].copy_from_slice(&slot[8..32]);
        e[96..104].copy_from_slice(&slot[..8]);
        e[104..108].copy_from_slice(&320u32.to_le_bytes());
        e[112..114].copy_from_slice(&320u16.to_le_bytes());
        e[114] = 3;
        e[115] = 5;
        e[124] = 110;
        put(&mut e, 128, dictionary);
        put(&mut e, 136, get(slot, 48));
        e[248..250].copy_from_slice(&LINK.to_le_bytes());
        e[256..448].copy_from_slice(slot);
        crate::f1_ap::live::event(slot, expected, g, 0, &loss, summary, Some(&e));
        true
    }
}
