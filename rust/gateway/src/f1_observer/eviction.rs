use super::*;
use crate::{afm_store::Descriptor, placement::Reason};
use atomfast_core::loss::Interval;

pub(crate) struct Delta {
    generation: u64,
    at: usize,
    previous: u64,
    old: Option<Interval>,
    new: Interval,
}
/// This only records a candidate. Publication requires a fresh read of the selected root.
pub(crate) fn loss(
    generation: u64,
    at: usize,
    previous: u64,
    old: Option<Interval>,
    new: Interval,
) {
    let _ = live::with(time(0), 0, |o| {
        o.delta = Some(Delta {
            generation,
            at,
            previous,
            old,
            new,
        })
    });
}
pub(super) struct Eviction<'a> {
    delta: Delta,
    summary: &'a [u8; 2944],
    hash: [u8; 32],
    prior: raw::Metadata,
    status: u32,
    reason: u8,
}
impl<'a> Eviction<'a> {
    pub(super) fn read<F: Flash>(
        store: &mut Store<'_, F>,
        d: &Descriptor,
        p: &mut Page,
        old: &[u8; 192],
        context: (Option<&'a mut Page>, Reason, u32),
    ) -> Option<Self> {
        let (free, reason, status) = context;
        let reason = match reason {
            Reason::Free => return None,
            Reason::Confirmed => 1,
            Reason::Disabled => 2,
            Reason::Reclaim => 3,
            Reason::Own => 4,
        };
        let prior = raw::decode(old).ok()?;
        let delta = live::with(time(0), 0, |o| o.delta.take())??;
        let v = delta.new;
        if delta.generation != store.generation()
            || prior.meta.instance != store.instance()
            || v.event()
            || v.boot != prior.meta.boot
            || v.first != prior.meta.seq
            || v.version != prior.meta.version
            || v.start_us != prior.mono_us
            || v.end_us != prior.mono_us
            || v.additional != 0
            || v.basis % 8 != u64::from(reason)
            || store.f1_loss_index(prior.meta.stream, d, p).ok()?? != v.stream as u32
            || store.f1_staged_loss(delta.at, d, p).ok()? != v
            || delta
                .old
                .is_some_and(|i| delta.previous == 0 || i.encode().is_none())
            || v.encode().is_none()
        {
            return None;
        }
        let summary: &mut [u8; 2944] = (&mut free?[..2944]).try_into().ok()?;
        let hash = store.f1_staged_projection(d, p, summary).ok()??;
        if wide(summary, 32) != delta.generation || wide(summary, 192) <= delta.at as u64 {
            return None;
        }
        Some(Self {
            delta,
            summary,
            hash,
            prior: prior.meta,
            status,
            reason,
        })
    }
    pub(super) fn emit(
        &self,
        o: &mut Observer<'_>,
        first: u64,
        e: &mut [u8; SLOT],
        now: u64,
        start: bool,
    ) {
        let g = self.delta.generation;
        let area = &self.summary[8..32];
        let snapshot = wide(self.summary, 32);
        for i in 0..8 {
            base(e, g, now, 6, 0, 384);
            e[104..108].copy_from_slice(&3072u32.to_le_bytes());
            e[108..112].copy_from_slice(&((i * 384) as u32).to_le_bytes());
            e[116] = 5;
            e[124] = if i == 7 {
                8
            } else if start && i == 0 {
                32
            } else {
                0
            };
            if i == 0 {
                e[144..168].copy_from_slice(area);
                put(e, 232, 1);
                put(e, 240, snapshot);
                e[252] = 16;
                e[256..].copy_from_slice(&self.summary[..256]);
            } else {
                e[128..].copy_from_slice(&self.summary[i * 384 - 128..i * 384 + 256]);
            }
            let n = first + i as u64;
            o.write_item(n, e);
            put(o.ring, at(n) + 8, first);
        }
        let count = 1 + u8::from(self.delta.old.is_some());
        base(e, g, now, 8, 0, 4 + 104 * u16::from(count));
        e[131] = count;
        for (i, (action, id, interval)) in self
            .delta
            .old
            .map(|v| (2, self.delta.previous, v))
            .into_iter()
            .chain(core::iter::once((1, snapshot, self.delta.new)))
            .enumerate()
        {
            e[128 + i] = action;
            let j = 132 + 104 * i;
            e[j..j + 24].copy_from_slice(area);
            put(e, j + 24, id);
            put(e, j + 32, self.delta.at as u64 + 1);
            e[j + 40..j + 104].copy_from_slice(&interval.encode().unwrap());
        }
        o.write_item(first + 8, e);
        base(e, g, now, 5, 6, 77);
        key(e, &self.prior);
        e[115] = 1;
        e[116] = self.reason;
        e[120..124].copy_from_slice(&self.status.to_le_bytes());
        e[128] = 1;
        put(e, 132, first + 8);
        e[140..164].copy_from_slice(area);
        put(e, 164, snapshot);
        e[172..204].copy_from_slice(&self.hash);
        o.write_item(first + 9, e);
    }
}
