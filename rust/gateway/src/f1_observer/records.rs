//! AFO1 journal evidence. Only copy verified local pages, never reread them from HTTP.
use super::*;
#[path = "eviction.rs"]
mod eviction;
#[path = "refinement.rs"]
pub(crate) mod refinement;
#[cfg(any(test, target_os = "espidf"))]
use crate::f1_ap::live as ap;
use crate::{
    afm_store::{catalog::Source, Store},
    media::Flash,
    radio_task::Pending,
    raw_writer::Plan,
};
use atomfast_core::{
    afm::{Page, SLOTS},
    raw::{self, Timestamp},
};
pub(crate) use eviction::{loss, Delta};
use sha2::{Digest, Sha256};

pub(crate) fn time(fallback: u64) -> u64 {
    #[cfg(target_os = "espidf")]
    {
        crate::idf_gatt::observed_time().max(fallback)
    }
    #[cfg(not(target_os = "espidf"))]
    {
        fallback
    }
}
pub(crate) struct Root {
    header: [u8; 64],
    descriptor: [u8; 32],
}
impl Root {
    pub(crate) fn checked(p: &Page) -> Self {
        Self {
            header: p[..64].try_into().unwrap(),
            descriptor: Sha256::digest(&p[64..]).into(),
        }
    }
    fn generation(&self) -> u64 {
        wide(&self.header, 32)
    }
}
pub(crate) struct CopyBack {
    old: Root,
    hash: [u8; 32],
}

fn base(e: &mut [u8; SLOT], g: u64, now: u64, kind: u8, flags: u8, len: u16) {
    e.fill(0);
    put(e, 16, g);
    put(e, 32, now);
    e[104..106].copy_from_slice(&len.to_le_bytes());
    e[112..114].copy_from_slice(&len.to_le_bytes());
    e[114] = kind;
    e[124] = flags | 8;
}
fn key(e: &mut [u8; SLOT], k: &raw::Metadata) {
    put(e, 72, k.seq);
    put(e, 80, k.registration_order);
    put(e, 88, k.boot);
    e[96..100].copy_from_slice(&k.stream.to_le_bytes());
    e[100..104].copy_from_slice(&k.version.to_le_bytes());
}
fn source(e: &mut [u8; SLOT], s: Source, k: &raw::Metadata) {
    source_fields(e, s, k.stream, k.dictionary_index)
}
fn source_fields(e: &mut [u8; SLOT], s: Source, stream: u32, index: u32) {
    put(e, 40, s.device);
    put(e, 64, s.source_id);
    e[96..100].copy_from_slice(&stream.to_le_bytes());
    put(e, 128, s.dictionary_revision);
    put(e, 136, s.config_revision);
    put(e, 168, s.source_id);
    put(e, 176, s.source_revision);
    e[248..252].copy_from_slice(&index.to_le_bytes());
    e[252] = 1;
}

impl Observer<'_> {
    fn new_group(&mut self, g: u64, now: u64, n: usize) -> Option<Ticket> {
        if self.generation.checked_add(1) != Some(g) {
            self.unavailable(n as u64, now);
            return None;
        }
        self.reserve(now.max(self.last_us), n * CHUNK)
    }
    fn publish_group(&mut self, t: Ticket, g: u64) {
        if let Some(i) = self.find(t) {
            self.ranges[i].state = READY;
            self.generation = g;
            self.release()
        }
    }
    fn write_item(&mut self, n: u64, e: &[u8; SLOT]) {
        let dest = &mut self.ring[at(n)..at(n) + SLOT];
        dest.copy_from_slice(e);
        put(dest, 0, n);
        put(dest, 8, n);
    }
    fn input_number(&self, first: u64) -> Option<u64> {
        if first <= self.allocated.saturating_sub(COUNT) || first > self.allocated {
            return None;
        }
        let e = &self.ring[at(first)..at(first) + SLOT];
        (e[114] == 1 && wide(e, 0) == first && wide(e, 8) == first).then(|| wide(e, 24))
    }
}
struct Verified<'a> {
    source: Source,
    account: u8,
    status: u32,
    meta: raw::Metadata,
    pending: Pending,
    slot: &'a [u8; 192],
    generation: u64,
    now: u64,
}
fn dependency(
    e: &mut [u8; SLOT],
    board: [u8; 6],
    s: Source,
    stream: u32,
    index: u32,
    account: u8,
    g: u64,
    now: u64,
) {
    base(e, g, now, 6, 32, 184);
    source_fields(e, s, stream, index);
    e[116] = 1;
    for (i, v) in [
        s.device,
        s.source_id,
        s.config_revision,
        s.dictionary_revision,
        s.source_revision,
    ]
    .into_iter()
    .enumerate()
    {
        put(e, 256 + 8 * i, v)
    }
    e[296] = 1;
    e[297..303].copy_from_slice(&board);
    e[303] = 1;
    e[304..310].copy_from_slice(&s.device.to_be_bytes()[2..]);
    e[310] = account;
    e[311] = u8::from(account != 0);
}
impl Verified<'_> {
    fn dependency(&self, e: &mut [u8; SLOT], board: [u8; 6]) {
        dependency(
            e,
            board,
            self.source,
            self.meta.stream,
            self.meta.dictionary_index,
            self.account,
            self.generation,
            self.now,
        )
    }
    fn record(&self, e: &mut [u8; SLOT], input: u64, first: bool) {
        base(
            e,
            self.generation,
            self.now,
            3,
            71 | if first { 32 } else { 0 },
            320,
        );
        source(e, self.source, &self.meta);
        put(e, 24, input);
        put(e, 48, self.pending.session.selection);
        put(e, 56, self.pending.session.connection);
        key(e, &self.meta);
        e[115] = 1;
        e[120..124].copy_from_slice(&self.status.to_le_bytes());
        e[256..448].copy_from_slice(self.slot);
    }
    fn emit(&self, _page: u16, _index: usize, replacement: Option<eviction::Eviction<'_>>) {
        let mut e = [0; SLOT];
        let id = (self.meta.dictionary_index, self.source.dictionary_revision);
        let now = self.now;
        #[cfg(any(test, target_os = "espidf"))]
        if ap::active() {
            if replacement.is_some() {
                return ap::lost(now);
            }
            let needs = ap::needs_source(id.0, id.1);
            if needs {
                self.dependency(&mut e, ap::board());
                ap::publish(&e);
            }
            self.record(&mut e, self.pending.observed, !needs);
            ap::location(_page, _index);
            ap::publish(&e);
            return;
        }
        let extra = if replacement.is_some() { 10 } else { 0 };
        let _ = live::with(now, 2 + extra, |o| {
            let (Some(board), Some(input)) = (o.board, o.input_number(self.pending.observed))
            else {
                o.unavailable(2, now);
                return;
            };
            let a = at(self.pending.observed);
            if o.instance != self.meta.instance
                || o.boot != self.meta.boot
                || wide(&o.ring[a..], 64) != self.source.source_id
            {
                o.unavailable(2, now);
                return;
            }
            let row = id.0 as usize - 1;
            let dependency = o.source_sent[row] != id.1;
            let Some(t) = o.new_group(
                self.generation,
                now,
                1 + usize::from(dependency) + extra as usize,
            ) else {
                return;
            };
            if dependency {
                self.dependency(&mut e, board);
                o.write_item(t.first, &e);
                o.source_sent[row] = id.1
            }
            let first = t.first + u64::from(dependency);
            if let Some(v) = replacement {
                v.emit(o, first, &mut e, now, !dependency)
            }
            self.record(&mut e, input, !dependency && extra == 0);
            o.write_item(first + u64::from(extra), &e);
            o.publish_group(t, self.generation)
        });
    }
}

/// Called only after the active spare page and descriptor match the write.
/// Reuse the existing 4096-byte page. A failed observation never acknowledges
/// or retries any journal operation.
pub(crate) fn raw<F: Flash>(
    store: &mut Store<'_, F>,
    plan: &Plan<'_>,
    pending: Pending,
    expected: &[u8; 192],
    buf: &mut Page,
    context: (Option<&mut Page>, crate::placement::Reason, u32),
) -> Option<CopyBack> {
    if pending.observed == 0 {
        return None;
    }
    let g = store.generation();
    let m = plan.meta;
    if m.timestamp != Timestamp::Unknown
        || !m.valid
        || m.version != 1
        || !crate::registration::is_raw_stream(m.stream)
    {
        return None;
    }
    if store.active_descriptor(buf).ok()? != plan.descriptor {
        return None;
    }
    let old = Root::checked(buf);
    let replacement = match plan.displaced {
        Some(slot) => Some(eviction::Eviction::read(
            store,
            plan.descriptor,
            buf,
            slot,
            context,
        )?),
        None => None,
    };
    let s = store.source(m.dictionary_index, buf).ok()?;
    if crate::catalog::stream_at(buf, m.dictionary_index) != Some(m.stream) {
        return None;
    }
    let account = u8::try_from(
        store
            .f1_loss_index(m.stream, plan.descriptor, buf)
            .ok()?
            .unwrap_or(0),
    )
    .ok()?;
    if s.source_id != m.source_id
        || s.device != pending.session.device
        || s.config_revision != m.config_revision
    {
        return None;
    }
    let status = store.observed_status(
        plan.descriptor,
        plan.page as usize * SLOTS + plan.index,
        buf,
    )?;
    if status != 41 {
        return None;
    }
    store.read_page(plan.page, buf).ok()?;
    let start = 64 + 192 * plan.index;
    let slot = <&[u8; 192]>::try_from(buf.get(start..start + 192)?).ok()?;
    if slot != expected || raw::decode(slot).ok()?.meta != m {
        return None;
    }
    Verified {
        source: s,
        account,
        status,
        meta: m,
        pending,
        slot,
        generation: g,
        now: time(pending.at_us),
    }
    .emit(plan.page, plan.index, replacement);
    Some(CopyBack {
        old,
        hash: Sha256::digest(&buf[..]).into(),
    })
}
pub(crate) fn copy_back(before: CopyBack, next: Root, page: &Page, at_us: u64) {
    let hash: [u8; 32] = Sha256::digest(&page[..]).into();
    if before.hash != hash
        || before.old.descriptor != next.descriptor
        || before.old.header[5] != 1
        || next.header[5] != 0
    {
        live::lost(time(at_us));
        return;
    }
    transition(before.old, next, 1, 0, Some(hash), time(at_us));
}
pub(crate) fn transition(
    old: Root,
    new: Root,
    code: u8,
    input: u64,
    hash: Option<[u8; 32]>,
    now: u64,
) {
    let g = new.generation();
    if old.generation().checked_add(1) != Some(g) || old.header[8..32] != new.header[8..32] {
        live::lost(now);
        return;
    }
    let mut e = [0; SLOT];
    base(&mut e, g, now, 9, 96, 320);
    e[116] = code;
    e[128..192].copy_from_slice(&old.header);
    e[192..256].copy_from_slice(&new.header);
    e[256..288].copy_from_slice(&old.descriptor);
    e[288..320].copy_from_slice(&new.descriptor);
    if let Some(h) = hash {
        e[320..352].copy_from_slice(&h);
        e[352..384].copy_from_slice(&h);
    }
    #[cfg(any(test, target_os = "espidf"))]
    if ap::active() {
        if code == 2 {
            put(&mut e, 24, input);
            e[124] |= 1
        }
        return ap::publish(&e);
    }
    let _ = live::with(now, 1, |o| {
        if code == 2 {
            let Some(n) = o.input_number(input) else {
                o.unavailable(1, now);
                return;
            };
            put(&mut e, 24, n);
            e[124] |= 1;
        }
        if let Some(t) = o.new_group(g, now, 1) {
            o.write_item(t.first, &e);
            o.publish_group(t, g);
        }
    });
}

pub(crate) fn event(
    g: u64,
    dictionary: u64,
    index: u16,
    b: &[u8; 192],
    added: Option<(Source, u32, u32)>,
) {
    let now = time(wide(b, 32));
    let count = if added.is_some() { 2 } else { 1 };
    let _ = live::with(now, count, |o| {
        if o.boot != wide(b, 24) || (added.is_some() && o.board.is_none()) {
            o.unavailable(count.into(), now);
            return;
        }
        let Some(t) = o.new_group(g, now, count as usize) else {
            return;
        };
        let mut e = [0; SLOT];
        if let (Some((s, stream, idx)), Some(board)) = (added, o.board) {
            dependency(&mut e, board, s, stream, idx, u8::from(stream == 1), g, now);
            o.write_item(t.first, &e);
            o.source_sent[idx as usize - 1] = s.dictionary_revision;
        }
        base(
            &mut e,
            g,
            now,
            3,
            if added.is_some() { 70 } else { 102 },
            320,
        );
        e[72..96].copy_from_slice(&b[8..32]);
        e[96..104].copy_from_slice(&b[..8]);
        e[115] = 5;
        put(&mut e, 128, dictionary);
        put(&mut e, 136, wide(b, 48));
        e[248..250].copy_from_slice(&index.to_le_bytes());
        e[256..448].copy_from_slice(b);
        o.write_item(t.first + u64::from(added.is_some()), &e);
        o.publish_group(t, g)
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cannot_skip_a_root_or_reserve_only_part_of_a_group() {
        let mut ring = std::vec![0;RING_BYTES];
        let mut o = Observer::new(&mut ring, [1; 24], 1, 1).unwrap();
        assert!(o.enable(2));
        assert!(o.new_group(4, 1, 2).is_none());
        assert_eq!((o.missed, o.allocated, o.generation), (2, 0, 2));
        let _ = o.reserve(2, (COUNT as usize - 1) * CHUNK).unwrap();
        assert!(o.new_group(3, 3, 2).is_none());
        assert_eq!((o.missed, o.allocated, o.generation), (4, COUNT - 1, 2));
        o.allocated = u64::MAX;
        assert!(o.new_group(3, 4, 1).is_none());
        assert!(o.overflow);
        assert_eq!(o.generation, 2);
    }
}
