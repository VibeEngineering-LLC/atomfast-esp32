//! Local AFM1-R1 source references for raw and environmental streams. The first page
//! of each 32-page dictionary generation belongs to this table. The root
//! binds an exact sealed image; an unreferenced shadow grants no rights.
use super::{registration, Descriptor, Error, Flash, Page, Region, Store, PAGE};
use atomfast_core::afm::{page_crc, Slot};
#[path = "environment_catalog.rs"]
pub mod environment;
use environment::Environment;
const FIRST: u32 = 2 + 2 + 64;
const BASE: usize = registration::END;
pub(crate) const END: usize = BASE + 24;
pub(crate) const MAX: usize = 64;
pub(crate) fn source_count(d: &Descriptor) -> u32 {
    u32::from(d[BASE + 6])
}
#[cfg(feature = "f1-local")]
pub(super) fn source_change(d: &Descriptor, g: u64) -> Option<[u8; 24]> {
    let link = &d[BASE..END];
    (link[0..4] == *b"M1SC" && wide(link, 8) == g).then(|| link.try_into().unwrap())
}
#[cfg(feature = "f1-local")]
pub(super) fn apply_source(d: &mut Descriptor, link: &[u8; 24]) {
    d[BASE..END].copy_from_slice(link)
}
const WIDTH: usize = 48;
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub struct Source {
    pub device: u64,
    pub source_id: u64,
    pub config_revision: u64,
    pub dictionary_revision: u64,
    pub source_revision: u64,
}
impl Source {
    fn valid(self) -> bool {
        self.device <= 0xffff_ffff_ffff
            && self.source_id != 0
            && self.config_revision != 0
            && self.dictionary_revision != 0
            && self.source_revision != 0
    }
    fn compatible(self, b: Self) -> bool {
        (self.device == b.device) == (self.source_id == b.source_id)
            && (self.dictionary_revision != b.dictionary_revision || self == b)
    }
}
fn wide(b: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(b[i..i + 8].try_into().unwrap())
}
fn revision(p: &Page, i: usize) -> u64 {
    wide(p, 128 + i * WIDTH + 32)
}
fn row(p: &Page, i: usize) -> Option<Source> {
    let k = 128 + i * WIDTH;
    if p[k + 4..k + 8] != [1, 0, 0, 0] {
        return None;
    }
    Some(Source {
        device: wide(p, k + 8),
        source_id: wide(p, k + 16),
        config_revision: wide(p, k + 24),
        dictionary_revision: wide(p, k + 32),
        source_revision: wide(p, k + 40),
    })
}
fn stream_for(ids: impl Iterator<Item = Option<u64>>, source_id: u64) -> Option<u32> {
    let mut first = true;
    for (i, id) in ids.enumerate() {
        if let Some(id) = id {
            if id == source_id {
                return Some(if first || !cfg!(feature = "f1-local") {
                    1
                } else {
                    0x8000_0000 | (i as u32 + 1)
                });
            }
            first = false;
        }
    }
    None
}
// The caller has already verified the catalog link, CRC and row lineage.
pub(crate) fn stream_at(p: &Page, index: u32) -> Option<u32> {
    if !(1..=MAX as u32).contains(&index) {
        return None;
    }
    let s = row(p, index as usize - 1)?;
    stream_for(
        (0..index as usize).map(|i| row(p, i).map(|v| v.source_id)),
        s.source_id,
    )
}
fn physical(bank: u8) -> u32 {
    FIRST + u32::from(bank) * 32
}
pub fn initialize(d: &mut Descriptor) -> bool {
    if d[BASE..END].iter().any(|&v| v != 0) {
        return false;
    }
    d[BASE..BASE + 4].copy_from_slice(b"M1SC");
    d[BASE + 4] = 1;
    true
}
pub(crate) struct Sources {
    ids: [(u64, u64); MAX],
    instance: [u8; 24],
}
impl Sources {
    pub(crate) fn accepts(&self, b: &Slot, index: u32) -> bool {
        if b[24] != 1 || b[..24] != self.instance {
            return true;
        }
        let index = index as usize;
        let Some(&(id, cfg)) = self.ids.get(index.wrapping_sub(1)) else {
            return false;
        };
        id != 0
            && id == wide(b, 120)
            && cfg == wide(b, 80)
            && (!cfg!(feature = "f1-local")
                || stream_for(self.ids.iter().map(|&(v, _)| (v != 0).then_some(v)), id)
                    == Some(u32::from_le_bytes(b[32..36].try_into().unwrap())))
    }
}
impl<F: Flash> Store<'_, F> {
    fn source_page(
        &mut self,
        d: &Descriptor,
        p: &mut Page,
        staged: bool,
    ) -> Result<usize, Error<F::Error>> {
        self.read_link(&d[BASE..END], p, staged)
    }
    fn read_link(
        &mut self,
        m: &[u8],
        p: &mut Page,
        staged: bool,
    ) -> Result<usize, Error<F::Error>> {
        let n = m[6] as usize;
        if &m[..4] != b"M1SC" || m[4] != 1 || m[5] > 1 || n > MAX || m[7] != 0 || m[20..] != [0; 4]
        {
            return Err(Error::Dependencies);
        }
        if n == 0 {
            if m[5..].iter().any(|&v| v != 0) {
                return Err(Error::Dependencies);
            }
            p.fill(0);
            return Ok(0);
        }
        let generation = wide(m, 8);
        if generation == 0 || generation > self.generation().saturating_add(u64::from(staged)) {
            return Err(Error::Dependencies);
        }
        self.media
            .read(Region::Protected, physical(m[5]) * PAGE as u32, p)?;
        if p[..8] != m[..8]
            || p[8..32] != self.instance()
            || wide(p, 32) != generation
            || p[40..60] != [0; 20]
            || p[60..64] != m[16..20]
            || p[60..64] != page_crc(p).to_le_bytes()
            || p[64..128]
                .iter()
                .chain(&p[128 + n * WIDTH..])
                .any(|&v| v != 0)
        {
            return Err(Error::Dependencies);
        }
        for i in 0..n {
            let k = 128 + i * WIDTH;
            let raw = row(p, i);
            let env = Environment::read(p, i);
            if (!raw.is_some_and(Source::valid) && env.is_none())
                || p[k..k + 4] != ((i + 1) as u32).to_le_bytes()
                || (0..i).any(|j| {
                    revision(p, i) == revision(p, j)
                        || raw.zip(row(p, j)).is_some_and(|(a, b)| !a.compatible(b))
                        || env
                            .zip(Environment::read(p, j))
                            .is_some_and(|(a, b)| !a.compatible(b))
                })
            {
                return Err(Error::Dependencies);
            }
        }
        #[cfg(feature = "f1-local")]
        for i in 0..n {
            if let Some(e) = Environment::read(p, i) {
                if registration::is_raw_stream(e.stream) {
                    return Err(Error::Conflict);
                }
            }
        }
        Ok(n)
    }
    pub(crate) fn sources(
        &mut self,
        d: &Descriptor,
        p: &mut Page,
    ) -> Result<Sources, Error<F::Error>> {
        let n = self.source_page(d, p, false)?;
        let mut ids = [(0, 0); MAX];
        for (i, v) in ids[..n].iter_mut().enumerate() {
            if let Some(s) = row(p, i) {
                *v = (s.source_id, s.config_revision);
            }
        }
        Ok(Sources {
            ids,
            instance: self.instance(),
        })
    }
    pub fn staged_source(
        &mut self,
        d: &Descriptor,
        index: u32,
        p: &mut Page,
    ) -> Result<Source, Error<F::Error>> {
        let n = self.source_page(d, p, true)?;
        if index == 0 || index as usize > n {
            return Err(Error::Dependencies);
        }
        row(p, index as usize - 1).ok_or(Error::Dependencies)
    }
    pub fn source(&mut self, index: u32, p: &mut Page) -> Result<Source, Error<F::Error>> {
        let mut link = [0; 24];
        link.copy_from_slice(&self.active_descriptor(p)?[BASE..END]);
        let n = self.read_link(&link, p, false)?;
        if index == 0 || index as usize > n {
            return Err(Error::Dependencies);
        }
        row(p, index as usize - 1).ok_or(Error::Dependencies)
    }
    /// Resolve only a committed local sensor. Reuse the caller's page for
    /// the root and then the catalog, keeping only the link between reads.
    pub fn active_environment(
        &mut self,
        index: u32,
        p: &mut Page,
    ) -> Result<crate::poll::record::Context<'static, 'static>, Error<F::Error>> {
        if self.uncertain() {
            return Err(Error::Uncertain);
        }
        let instance = self.instance();
        let active = self.active_descriptor(p)?;
        registration::read(active, instance).ok_or(Error::Dependencies)?;
        let mut link = [0; 24];
        link.copy_from_slice(&active[BASE..END]);
        let n = self.read_link(&link, p, false)?;
        if !(1..=n as u32).contains(&index) {
            return Err(Error::Dependencies);
        }
        let env = Environment::read(p, index as usize - 1).ok_or(Error::Dependencies)?;
        Ok(env.context(instance, index))
    }
    pub(crate) fn device_stream(
        &mut self,
        d: &mut Descriptor,
        device: u64,
        config: u64,
        event: u64,
        p: &mut Page,
    ) -> Result<u32, Error<F::Error>> {
        if !cfg!(feature = "f1-local") {
            return Ok(1);
        }
        if config == 0 || event == 0 || device == 0 {
            return Err(Error::Dependencies);
        }
        let n = self.source_page(d, p, false)?;
        if let Some(idx) = (0..n).find(|&i| row(p, i).is_some_and(|s| s.device == device)) {
            return stream_at(p, idx as u32 + 1).ok_or(Error::Dependencies);
        }
        // An overflow may precede the first sample. Seal an unregistered
        // detector's identity under the opening event, without advancing RAW.
        let (source_id, source_revision) = self.instrument(device, config, p)?;
        let mut s = Source {
            device,
            source_id,
            source_revision,
            config_revision: config,
            dictionary_revision: 1,
        };
        s.dictionary_revision = self.local_revision(s, event, d, p)?;
        let index = self.add_source(s, d, p)?;
        stream_at(p, index).ok_or(Error::Dependencies)
    }
    pub fn first_raw_source(&mut self, p: &mut Page) -> Result<(u32, Source), Error<F::Error>> {
        let mut link = [0; 24];
        link.copy_from_slice(&self.active_descriptor(p)?[BASE..END]);
        let n = self.read_link(&link, p, false)?;
        (0..n)
            .find_map(|i| row(p, i).map(|v| ((i + 1) as u32, v)))
            .ok_or(Error::Dependencies)
    }
    pub(super) fn check_source_revision(
        &mut self,
        d: &Descriptor,
        key: u64,
        p: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        let n = self.source_page(d, p, false)?;
        if (0..n).any(|i| revision(p, i) == key) {
            return Err(Error::Conflict);
        }
        Ok(())
    }
    fn check_clock_revision(
        &mut self,
        d: &Descriptor,
        key: u64,
        p: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        let n = self.clocks(d, p)?;
        if (0..n).any(|i| super::clock_store::revision(p, i) == key) {
            return Err(Error::Conflict);
        }
        Ok(())
    }
    pub fn stage_source(
        &mut self,
        expected: u64,
        source: Source,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<u32, Error<F::Error>> {
        if expected != self.generation() || self.staged() || self.uncertain() {
            return Err(Error::Conflict);
        }
        d.copy_from_slice(self.active_descriptor(p)?);
        self.add_source(source, d, p)
    }
    pub(crate) fn add_source(
        &mut self,
        source: Source,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<u32, Error<F::Error>> {
        if !source.valid() {
            return Err(Error::Dependencies);
        }
        self.check_clock_revision(d, source.dictionary_revision, p)?;
        let n = self.source_page(d, p, false)?;
        for i in 0..n {
            let Some(existing) = row(p, i) else {
                if revision(p, i) == source.dictionary_revision {
                    return Err(Error::Conflict);
                }
                continue;
            };
            if existing == source {
                return Ok((i + 1) as u32);
            }
            if !existing.compatible(source) {
                return Err(Error::Conflict);
            }
        }
        if n == MAX {
            return Err(Error::Exhausted);
        }
        let index = (n + 1) as u32;
        let k = 128 + n * WIDTH;
        p[k + 4] = 1;
        for (i, v) in [
            source.device,
            source.source_id,
            source.config_revision,
            source.dictionary_revision,
            source.source_revision,
        ]
        .into_iter()
        .enumerate()
        {
            p[k + 8 + i * 8..k + 16 + i * 8].copy_from_slice(&v.to_le_bytes())
        }
        self.stage_row(n, d, p)?;
        if self.staged_source(d, index, p)? != source {
            return Err(Error::Dependencies);
        }
        Ok(index)
    }
    fn stage_row(
        &mut self,
        n: usize,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        let index = (n + 1) as u32;
        let generation = self.generation().checked_add(1).ok_or(Error::Exhausted)?;
        let m = &mut d[BASE..END];
        m[5] ^= 1;
        m[6] = index as u8;
        m[8..16].copy_from_slice(&generation.to_le_bytes());
        p[..8].copy_from_slice(&m[..8]);
        p[8..32].copy_from_slice(&self.instance());
        p[32..40].copy_from_slice(&m[8..16]);
        let k = 128 + n * WIDTH;
        p[k..k + 4].copy_from_slice(&index.to_le_bytes());
        let crc = page_crc(p).to_le_bytes();
        p[60..64].copy_from_slice(&crc);
        m[16..20].copy_from_slice(&crc);
        self.stage(Region::Protected, physical(m[5]), p)?;
        Ok(())
    }
}

impl<F: Flash> Store<'_, F> {
    pub(super) fn check_sources(
        &mut self,
        d: &Descriptor,
        edits: &[super::Edit<'_>],
        p: &mut Page,
        attempt: u64,
    ) -> Result<(), Error<F::Error>> {
        let instance = self.instance();
        let active = self.active_descriptor(p)?;
        if &active[BASE..BASE + 4] != b"M1SC" && &d[BASE..BASE + 4] != b"M1SC" {
            if edits
                .iter()
                .any(|e| e.slot[24] == 3 && e.slot[..24] == instance)
            {
                return Err(Error::Dependencies);
            }
            return Ok(());
        }
        if active[END..super::clock_store::END] != d[END..super::clock_store::END]
            || active[super::loss_store::END..super::ingress_log::END]
                != d[super::loss_store::END..super::ingress_log::END]
        {
            return Err(Error::Dependencies);
        }
        let mut old = [0; 24];
        old.copy_from_slice(&active[BASE..END]);
        self.check_loss_change(d, edits, p, attempt)?;
        let new = &d[BASE..END];
        if old != new
            && (new[5] != old[5] ^ 1
                || Some(new[6]) != old[6].checked_add(1)
                || Some(wide(new, 8)) != self.generation().checked_add(1))
        {
            return Err(Error::Dependencies);
        }
        let mut indices = [0; 2];
        for (i, e) in edits.iter().enumerate() {
            if e.slot[24] == 1 && e.slot[..24] == self.instance() {
                let raw = atomfast_core::raw::decode(e.slot).map_err(|_| Error::Dependencies)?;
                indices[i] = self.raw_source_index(&raw, p)?;
            }
        }
        let count = self.source_page(d, p, true)?;
        // The public commit path may append only raw. Environment rows
        // are registered by save_environment against the active descriptor.
        if old != new && (count == 0 || row(p, count - 1).is_none()) {
            return Err(Error::Dependencies);
        }
        for (i, e) in edits.iter().enumerate() {
            let b = e.slot;
            if b[..24] != self.instance() {
                continue;
            }
            if b[24] == 3 {
                let index = u32::from_le_bytes(b[28..32].try_into().unwrap());
                if !(1..=count as u32).contains(&index) {
                    return Err(Error::Dependencies);
                }
                let mut c = Environment::read(p, index as usize - 1)
                    .ok_or(Error::Dependencies)?
                    .context(self.instance(), index);
                c.seq = wide(b, 40);
                c.registration_order = wide(b, 48);
                c.boot = wide(b, 56);
                c.read_us = wide(b, 64);
                if c.read_us == 0 {
                    return Err(Error::Dependencies);
                }
                crate::poll::record::decode(b, &c).map_err(|_| Error::Dependencies)?;
                continue;
            }
            if b[24] != 1 {
                continue;
            }
            let r = atomfast_core::raw::decode(b).map_err(|_| Error::Dependencies)?;
            let idx = indices[i] as usize;
            if idx == 0 || idx > count {
                return Err(Error::Dependencies);
            }
            let src = row(p, idx - 1).ok_or(Error::Dependencies)?;
            if src.source_id != r.meta.source_id
                || src.config_revision != r.meta.config_revision
                || (cfg!(feature = "f1-local") && stream_at(p, idx as u32) != Some(r.meta.stream))
            {
                return Err(Error::Dependencies);
            }
        }
        if old != new {
            let key = revision(p, count - 1);
            self.check_clock_revision(d, key, p)?;
            let n = self.read_link(&old, p, false)?;
            // Compare all bytes, including the row kind. No table-sized stack copy.
            let mut next = [0; WIDTH];
            for i in 0..n {
                let k = 128 + i * WIDTH;
                self.media.read(
                    Region::Protected,
                    physical(new[5]) * PAGE as u32 + k as u32,
                    &mut next,
                )?;
                if p[k..k + WIDTH] != next {
                    return Err(Error::Dependencies);
                }
            }
        }
        Ok(())
    }
}

impl<F: Flash> Store<'_, F> {
    fn raw_source_index(
        &mut self,
        raw: &atomfast_core::raw::RawSlot,
        p: &mut Page,
    ) -> Result<u32, Error<F::Error>> {
        match raw.meta.timestamp {
            atomfast_core::raw::Timestamp::Derived(_) => self
                .active_clock(raw.meta.dictionary_index, p)?
                .derived_source(raw)
                .ok_or(Error::Dependencies),
            _ if raw.meta.version == 1 => Ok(raw.meta.dictionary_index),
            _ => Err(Error::Dependencies),
        }
    }
    pub(super) fn verify_source(
        &mut self,
        b: &Slot,
        revision: u64,
        p: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        if b[24] != 1 || b[..24] != self.instance() {
            return Ok(());
        }
        if &self.active_descriptor(p)?[BASE..BASE + 4] != b"M1SC" {
            return Ok(());
        }
        let raw = atomfast_core::raw::decode(b).map_err(|_| Error::Dependencies)?;
        let index = self.raw_source_index(&raw, p)?;
        let s = self.source(index, p)?;
        if s.source_id != raw.meta.source_id
            || s.config_revision != raw.meta.config_revision
            || s.source_revision != revision
            || (cfg!(feature = "f1-local") && stream_at(p, index) != Some(raw.meta.stream))
        {
            return Err(Error::Dependencies);
        }
        Ok(())
    }
}

/// Resolve against the published root only. A caller supplies the first
/// revision for an empty local dictionary, never a replacement for an
/// existing binding. A new configuration receives a fresh u64 revision.
impl<F: Flash> Store<'_, F> {
    pub fn local_revision(
        &mut self,
        request: Source,
        event_revision: u64,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<u64, Error<F::Error>> {
        if self.staged() || self.uncertain() {
            return Err(Error::Conflict);
        }
        if !request.valid() || event_revision == 0 {
            return Err(Error::Dependencies);
        }
        d.copy_from_slice(self.active_descriptor(p)?);
        let n = self.source_page(d, p, false)?;
        let mut last = request.dictionary_revision - 1;
        let mut found = None;
        for i in 0..n {
            last = last.max(revision(p, i));
            let Some(existing) = row(p, i) else {
                continue;
            };
            if (existing.device == request.device) != (existing.source_id == request.source_id) {
                return Err(Error::Conflict);
            }
            if existing.source_id == request.source_id
                && existing.config_revision == request.config_revision
            {
                if existing.source_revision != request.source_revision || found.is_some() {
                    return Err(Error::Conflict);
                }
                found = Some(existing.dictionary_revision);
            }
        }
        let clocks = self.clocks(d, p)?;
        for i in 0..clocks {
            let revision = super::clock_store::revision(p, i);
            if found == Some(revision) {
                return Err(Error::Conflict);
            }
            last = last.max(revision);
        }
        if let Some(revision) = found {
            if revision == event_revision {
                return Err(Error::Conflict);
            }
            return Ok(revision);
        }
        if n == MAX {
            return Err(Error::Exhausted);
        }
        let mut next = last.checked_add(1).ok_or(Error::Exhausted)?;
        if next == event_revision {
            next = next.checked_add(1).ok_or(Error::Exhausted)?;
        }
        Ok(next)
    }
}

impl<F: Flash> Store<'_, F> {
    /// Only for a locally confirmed instrument. Reuse its catalog identity
    /// across settings changes. Never derive the exported ID from its MAC.
    pub(crate) fn instrument(
        &mut self,
        device: u64,
        config: u64,
        p: &mut Page,
    ) -> Result<(u64, u64), Error<F::Error>> {
        if self.staged() || self.uncertain() {
            return Err(Error::Conflict);
        }
        let mut link = [0; 24];
        link.copy_from_slice(&self.active_descriptor(p)?[BASE..END]);
        let n = self.read_link(&link, p, false)?;
        let mut highest = 0;
        let mut known = None;
        for i in 0..n {
            let Some(s) = row(p, i) else {
                continue;
            };
            highest = highest.max(s.source_id);
            if s.config_revision > config {
                return Err(Error::Conflict);
            }
            if s.config_revision == config && s.device != device {
                return Err(Error::Conflict);
            }
            if s.device == device {
                known = Some((s.source_id, s.source_revision))
            }
        }
        match known {
            Some(identity) => Ok(identity),
            None => Ok((highest.checked_add(1).ok_or(Error::Exhausted)?, 1)),
        }
    }
}

#[cfg(all(test, feature = "f1-local"))]
mod f1_stream_tests {
    use super::*;
    #[test]
    fn raw_stream_uses_the_first_detector_row_not_the_low_source_bits() {
        let mut p = [0; 4096];
        let mut ids = [(0, 0); MAX];
        for (i, id) in [
            (1usize, 1u64),
            (2, 0x1_0000_0001),
            (3, 1),
            (4, 0x1_0000_0001),
            (63, u64::MAX),
        ] {
            let start = 128 + i * WIDTH;
            p[start + 4] = 1;
            p[start + 16..start + 24].copy_from_slice(&id.to_le_bytes());
            ids[i] = (id, 1);
        }
        assert_eq!(stream_at(&p, 1), None);
        assert_eq!(stream_at(&p, 2), Some(1));
        assert_eq!(stream_at(&p, 3), Some(0x8000_0003));
        assert_eq!(stream_at(&p, 4), Some(1));
        assert_eq!(stream_at(&p, 5), Some(0x8000_0003));
        assert_eq!(stream_at(&p, 64), Some(0x8000_0040));
        let sources = Sources {
            ids,
            instance: [3; 24],
        };
        let mut b = [0u8; 192];
        b[..24].fill(3);
        b[24] = 1;
        b[32] = 1;
        b[80] = 1;
        b[120..128].copy_from_slice(&0x1_0000_0001u64.to_le_bytes());
        assert!(!sources.accepts(&b, 3));
        b[32..36].copy_from_slice(&0x8000_0003u32.to_le_bytes());
        assert!(sources.accepts(&b, 3));
        assert!(!sources.accepts(&b, 2));
    }
}
