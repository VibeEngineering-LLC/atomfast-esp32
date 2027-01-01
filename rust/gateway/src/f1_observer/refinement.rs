use super::*;
use crate::afm_store::{clock_store::Evidence, Descriptor};
fn bit(index: u32) -> Option<u32> {
    1u32.checked_shl(index.checked_sub(65)?)
}
fn reference(e: &mut [u8; SLOT], index: u32, clock: Evidence) {
    let b = clock.binding;
    put(e, 128, b.dictionary_revision);
    put(e, 200, b.anchor.id);
    put(e, 208, b.anchor.revision);
    e[248..252].copy_from_slice(&index.to_le_bytes());
    e[252] |= 4;
}

pub(crate) fn clock<F: Flash>(
    store: &mut Store<'_, F>,
    index: u32,
    clock: Evidence,
    p: &mut Page,
) -> Option<()> {
    let b = clock.binding;
    let a = b.anchor;
    let now = time(a.at.mono_us);
    #[cfg(any(test, target_os = "espidf"))]
    if ap::active() {
        return None;
    }
    let mask = bit(index)?;
    store.source(clock.source_index, p).ok()?;
    let stream = crate::catalog::stream_at(p, clock.source_index)?;
    let mut e = [0; SLOT];
    let g = store.generation();
    base(&mut e, g, now, 6, 96, 256);
    e[116] = 3;
    e[96..100].copy_from_slice(&stream.to_le_bytes());
    reference(&mut e, index, clock);
    for (i, v) in [
        a.id,
        a.revision,
        a.at.boot,
        a.at.mono_us,
        a.utc_us as u64,
        a.valid_from_us,
        a.valid_to_us,
        a.anchor_error_us?,
    ]
    .into_iter()
    .enumerate()
    {
        put(&mut e, 256 + i * 8, v);
    }
    e[320..324].copy_from_slice(&a.drift_ppm?.to_le_bytes());
    e[324..328].copy_from_slice(&a.at.jump_epoch.to_le_bytes());
    e[328..331].copy_from_slice(&[b.quality as u8, b.origin as u8, 1]);
    put(&mut e, 331, b.dictionary_revision);
    e[339..363].copy_from_slice(&a.at.instance);
    live::with(now, 1, |o| {
        if o.instance != a.at.instance || o.clock_sent & mask != 0 {
            return None;
        }
        let ticket = o.new_group(g, now, 1)?;
        put(&mut e, 32, o.last_us);
        o.write_item(ticket.first, &e);
        o.clock_sent |= mask;
        o.publish_group(ticket, g);
        Some(())
    })?
}

pub(crate) fn corrected<F: Flash>(
    store: &mut Store<'_, F>,
    d: &Descriptor,
    p: &mut Page,
    position: usize,
    original: &[u8; 192],
    prior: u32,
    target: usize,
    expected: &[u8; 192],
) -> Option<CopyBack> {
    #[cfg(any(test, target_os = "espidf"))]
    if ap::active() {
        return None;
    }
    let g = store.generation();
    if store.active_descriptor(p).ok()? != d {
        return None;
    }
    let old = Root::checked(p);
    let m = raw::decode(original).ok()?.meta;
    if store.observed_status(d, position, p)? != prior & !32
        || store.observed_status(d, target, p)? != 9
    {
        return None;
    }
    store.read_page((position / SLOTS) as u16, p).ok()?;
    let begin = 64 + 192 * (position % SLOTS);
    if p[begin..begin + 192] != *original {
        return None;
    }
    let index = u32::from_le_bytes(expected[28..32].try_into().ok()?);
    let mask = bit(index)?;
    let clock = store.active_clock(index, p).ok()?;
    let s = store.source(clock.source_index, p).ok()?;
    if s.source_id != m.source_id
        || s.config_revision != m.config_revision
        || m.dictionary_index != clock.source_index
        || crate::catalog::stream_at(p, clock.source_index) != Some(m.stream)
    {
        return None;
    }
    store.read_page((target / SLOTS) as u16, p).ok()?;
    let begin = 64 + 192 * (target % SLOTS);
    let body = &p[begin..begin + 192];
    let decoded = raw::decode(body).ok()?;
    let k = decoded.meta;
    if body != expected
        || clock.derived_source(&decoded)? != clock.source_index
        || k.stream != m.stream
        || k.seq != m.seq
        || k.registration_order != m.registration_order
        || k.instance != m.instance
    {
        return None;
    }
    let now = time(decoded.mono_us);
    let mut e = [0; SLOT];
    base(&mut e, g, now, 4, 102, 320);
    source(&mut e, s, &k);
    reference(&mut e, index, clock);
    key(&mut e, &k);
    e[115] = 1;
    e[120] = 9;
    e[256..448].copy_from_slice(body);
    live::with(now, 1, |o| {
        if o.instance != k.instance
            || o.clock_sent & mask == 0
            || o.source_sent
                .get(clock.source_index.checked_sub(1)? as usize)
                != Some(&s.dictionary_revision)
        {
            return None;
        }
        let ticket = o.new_group(g, now, 1)?;
        put(&mut e, 32, o.last_us);
        o.write_item(ticket.first, &e);
        o.publish_group(ticket, g);
        Some(())
    })??;
    Some(CopyBack {
        old,
        hash: Sha256::digest(&p[..]).into(),
    })
}

pub(crate) fn restored<F: Flash>(
    store: &mut Store<'_, F>,
    p: &mut Page,
    before: CopyBack,
    page: u16,
    now: u64,
) -> Option<()> {
    store.active_descriptor(p).ok()?;
    let root = Root::checked(p);
    store.read_page(page, p).ok()?;
    copy_back(before, root, p, now);
    Some(())
}
