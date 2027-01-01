//! Immutable local time evidence. Second page of each dictionary bank.
//! 32 * 124 + 128 bytes. Local indices 65..96 are distinct from sources.
//! The root binds the table; a staged page alone is never evidence.
use super::{catalog, registration, Descriptor, Error, Flash, Page, Region, Store, PAGE};
use crate::clock::{self, Binding, Boundary, Origin, Quality, Reason, Reference};
use atomfast_core::time::{Anchor, Mark, Segment};
const BASE: usize = catalog::END;
pub(crate) const END: usize = BASE + 24;
const _: () = assert!(END <= super::DESCRIPTOR);
const MAX: usize = 32;
const FIRST: u32 = 65;
const WIDTH: usize = 124;
fn physical(bank: u8) -> u32 {
    69 + 32 * u32::from(bank)
}
fn reference(b: Binding) -> Reference {
    Reference {
        dictionary_revision: b.dictionary_revision,
        clock_id: b.anchor.id,
        clock_revision: b.anchor.revision,
    }
}
fn get(data: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(data[i..i + 8].try_into().unwrap())
}
fn small(data: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(data[i..i + 4].try_into().unwrap())
}
fn record(p: &Page, i: usize) -> &[u8] {
    &p[128 + i * WIDTH..128 + (i + 1) * WIDTH]
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Evidence {
    pub source_index: u32,
    pub binding: Binding,
}
impl Evidence {
    fn encode(self) -> Option<[u8; WIDTH]> {
        let b = self.binding;
        let a = b.anchor;
        let s = a.segment?;
        let mut r = [0; WIDTH];
        for (i, v) in [
            b.dictionary_revision,
            a.id,
            a.revision,
            a.at.boot,
            a.at.mono_us,
            a.utc_us as u64,
            a.valid_from_us,
            a.valid_to_us,
            s.start_us,
            s.end_us,
            a.anchor_error_us?,
        ]
        .iter()
        .enumerate()
        {
            r[i * 8..i * 8 + 8].copy_from_slice(&v.to_le_bytes());
        }
        r[88..92].copy_from_slice(&a.drift_ppm?.to_le_bytes());
        r[92..96].copy_from_slice(&a.at.jump_epoch.to_le_bytes());
        r[96..100].copy_from_slice(&self.source_index.to_le_bytes());
        r[100] = b.origin as u8;
        r[101] = b.boundary.reason as u8;
        Some(r)
    }
    fn decode(instance: [u8; 24], r: &[u8]) -> Option<Self> {
        if r[102..].iter().any(|&x| x != 0) {
            return None;
        }
        let (origin, quality) = match r[100] {
            1 => (Origin::Rtc, Quality::Rtc),
            2 => (Origin::Ntp, Quality::Ntp),
            3 => (Origin::Browser, Quality::Browser),
            _ => return None,
        };
        let reason = match r[101] {
            1 => Reason::Boot,
            2 => Reason::Step,
            3 => Reason::Discontinuity,
            _ => return None,
        };
        let at = Mark {
            instance,
            boot: get(r, 24),
            mono_us: get(r, 32),
            jump_epoch: small(r, 92),
        };
        let s = Segment {
            start_us: get(r, 64),
            end_us: get(r, 72),
            jump_epoch: at.jump_epoch,
        };
        let boundary = Boundary {
            first: Mark {
                mono_us: s.start_us,
                ..at
            },
            previous_epoch: at.jump_epoch.checked_sub(1),
            reason,
        };
        let anchor = Anchor {
            id: get(r, 8),
            revision: get(r, 16),
            at,
            utc_us: get(r, 40) as i64,
            valid_from_us: get(r, 48),
            valid_to_us: get(r, 56),
            segment: Some(s),
            anchor_error_us: Some(get(r, 80)),
            drift_ppm: Some(small(r, 88)),
        };
        let binding = Binding {
            dictionary_revision: get(r, 0),
            anchor,
            origin,
            quality,
            boundary,
            confirmed: true,
        };
        Some(Self {
            source_index: small(r, 96),
            binding,
        })
    }
    pub(crate) fn valid(self, boot: u64) -> bool {
        let b = self.binding;
        let Some(s) = b.anchor.segment else {
            return false;
        };
        b.confirmed
            && b.dictionary_revision != 0
            && b.anchor.id != 0
            && b.anchor.revision != 0
            && (1..=boot).contains(&b.anchor.at.boot)
            && clock::resolve(
                b.anchor.at,
                reference(b),
                Some((b.boundary, s.end_us)),
                &[b],
            )
            .is_ok()
    }
    fn compatible(self, other: Self) -> bool {
        let a = self.binding;
        let b = other.binding;
        if a.dictionary_revision == b.dictionary_revision {
            return false;
        }
        if a.anchor.at.boot != b.anchor.at.boot {
            return true;
        }
        let Some(s) = a.anchor.segment else {
            return false;
        };
        clock::resolve(
            a.anchor.at,
            reference(a),
            Some((a.boundary, s.end_us)),
            &[a, b],
        )
        .is_ok()
    }
}
impl<F: Flash> Store<'_, F> {
    pub(crate) fn clocks(
        &mut self,
        d: &Descriptor,
        p: &mut Page,
    ) -> Result<usize, Error<F::Error>> {
        let boot = registration::read(d, self.instance())
            .ok_or(Error::Dependencies)?
            .boot;
        self.read_clocks(&d[BASE..END], boot, catalog::source_count(d), p)
    }
    fn read_clocks(
        &mut self,
        m: &[u8],
        boot: u64,
        sources: u32,
        p: &mut Page,
    ) -> Result<usize, Error<F::Error>> {
        if m == [0; 24] {
            p.fill(0);
            return Ok(0);
        }
        let n = m[6] as usize;
        if &m[..4] != b"M1CT"
            || m[4] != 1
            || m[5] > 1
            || !(1..=MAX).contains(&n)
            || m[7] != 0
            || m[20..] != [0; 4]
            || !(1..=self.generation()).contains(&get(m, 8))
        {
            return Err(Error::Dependencies);
        }
        self.media
            .read(Region::Protected, physical(m[5]) * PAGE as u32, p)?;
        if p[..8] != m[..8]
            || p[8..32] != self.instance()
            || p[32..40] != m[8..16]
            || p[40..60] != [0; 20]
            || p[60..64] != m[16..20]
            || small(p, 60) != atomfast_core::afm::page_crc(p)
            || p[64..128]
                .iter()
                .chain(&p[128 + n * WIDTH..])
                .any(|&v| v != 0)
        {
            return Err(Error::Dependencies);
        }
        for i in 0..n {
            let e = Evidence::decode(self.instance(), record(p, i)).ok_or(Error::Dependencies)?;
            if !(1..=sources).contains(&e.source_index) || !e.valid(boot) {
                return Err(Error::Dependencies);
            }
            for j in 0..i {
                if !e.compatible(
                    Evidence::decode(self.instance(), record(p, j)).ok_or(Error::Dependencies)?,
                ) {
                    return Err(Error::Conflict);
                }
            }
        }
        Ok(n)
    }
    // A persisted snapshot is the proof, not the current software wall clock.
    pub(crate) fn unique_clock(
        &mut self,
        raw: &atomfast_core::raw::RawSlot,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<Option<u32>, Error<F::Error>> {
        d.copy_from_slice(self.active_descriptor(p)?);
        let count = self.clocks(d, p)?;
        let mut selected = None;
        for i in 0..count {
            let e = Evidence::decode(self.instance(), record(p, i)).ok_or(Error::Dependencies)?;
            let b = e.binding;
            let a = b.anchor;
            let seg = a.segment.ok_or(Error::Dependencies)?;
            if e.source_index != raw.meta.dictionary_index
                || a.at.boot != raw.meta.boot
                || !(a.valid_from_us..a.valid_to_us).contains(&raw.mono_us)
                || !(seg.start_us..seg.end_us).contains(&raw.mono_us)
            {
                continue;
            }
            let mark = Mark {
                mono_us: raw.mono_us,
                ..a.at
            };
            if selected.is_some()
                || clock::resolve(mark, reference(b), Some((b.boundary, seg.end_us)), &[b]).is_err()
            {
                return Ok(None);
            }
            selected = Some(FIRST + i as u32);
        }
        Ok(selected)
    }
    pub(crate) fn active_clock(
        &mut self,
        index: u32,
        p: &mut Page,
    ) -> Result<Evidence, Error<F::Error>> {
        let instance = self.instance();
        let d = self.active_descriptor(p)?;
        let boot = registration::read(d, instance)
            .ok_or(Error::Dependencies)?
            .boot;
        let sources = catalog::source_count(d);
        let mut link = [0; 24];
        link.copy_from_slice(&d[BASE..END]);
        let n = self.read_clocks(&link, boot, sources, p)?;
        let i = index.wrapping_sub(FIRST) as usize;
        if i >= n {
            return Err(Error::Dependencies);
        }
        Evidence::decode(instance, record(p, i)).ok_or(Error::Dependencies)
    }
    pub fn clock_evidence(
        &mut self,
        index: u32,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<Evidence, Error<F::Error>> {
        d.copy_from_slice(self.active_descriptor(p)?);
        let n = self.clocks(d, p)?;
        let i = index.wrapping_sub(FIRST) as usize;
        if i >= n {
            return Err(Error::Dependencies);
        }
        let e = Evidence::decode(self.instance(), record(p, i)).ok_or(Error::Dependencies)?;
        self.source(e.source_index, p)?;
        Ok(e)
    }
    pub fn save_clock(
        &mut self,
        expected: u64,
        e: Evidence,
        proven: (Boundary, u64),
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<u32, Error<F::Error>> {
        if expected != self.generation() || self.staged() || self.uncertain() {
            return Err(Error::Conflict);
        }
        d.copy_from_slice(self.active_descriptor(p)?);
        let boot = registration::read(d, self.instance())
            .ok_or(Error::Dependencies)?
            .boot;
        let b = e.binding;
        let bytes = e.encode().ok_or(Error::Dependencies)?;
        if !e.valid(boot)
            || Evidence::decode(self.instance(), &bytes) != Some(e)
            || clock::resolve(b.anchor.at, reference(b), Some(proven), &[b]).is_err()
        {
            return Err(Error::Dependencies);
        }
        self.source(e.source_index, p)?;
        self.check_source_revision(d, b.dictionary_revision, p)?;
        let n = self.clocks(d, p)?;
        for i in 0..n {
            let old = Evidence::decode(self.instance(), record(p, i)).ok_or(Error::Dependencies)?;
            if old == e {
                return Ok(FIRST + i as u32);
            }
            if !e.compatible(old) {
                return Err(Error::Conflict);
            }
        }
        if n == MAX {
            return Err(Error::Exhausted);
        }
        let m = &mut d[BASE..END];
        m[..5].copy_from_slice(b"M1CT\x01");
        m[5] ^= 1;
        m[6] = (n + 1) as u8;
        m[8..16].copy_from_slice(
            &expected
                .checked_add(1)
                .ok_or(Error::Exhausted)?
                .to_le_bytes(),
        );
        p[..8].copy_from_slice(&m[..8]);
        p[8..32].copy_from_slice(&self.instance());
        p[32..40].copy_from_slice(&m[8..16]);
        p[128 + n * WIDTH..128 + (n + 1) * WIDTH].copy_from_slice(&bytes);
        let crc = atomfast_core::afm::page_crc(p).to_le_bytes();
        p[60..64].copy_from_slice(&crc);
        m[16..20].copy_from_slice(&crc);
        self.stage(Region::Protected, physical(m[5]), p)?;
        self.publish_status(d, p)?;
        let index = FIRST + n as u32;
        if self.clock_evidence(index, d, p)? != e {
            return Err(Error::Dependencies);
        }
        Ok(index)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Projection {
    pub utc_us: i64,
    pub lower_us: i64,
    pub upper_us: i64,
    pub reference: Reference,
}
impl<F: Flash> Store<'_, F> {
    /// Recompute from an original slot, never from the current wall clock.
    /// A projection is not a registered replacement for the original.
    pub fn project_time(
        &mut self,
        index: u32,
        body: &atomfast_core::afm::Slot,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<Projection, Error<F::Error>> {
        let raw = atomfast_core::raw::decode(body).map_err(|_| Error::Dependencies)?;
        let e = self.clock_evidence(index, d, p)?;
        let b = e.binding;
        let meta = raw.meta;
        let source = self.source(e.source_index, p)?;
        if meta.instance != self.instance()
            || meta.boot != b.anchor.at.boot
            || meta.dictionary_index != e.source_index
            || meta.config_revision != source.config_revision
            || meta.source_id != source.source_id
            || meta.timestamp != atomfast_core::raw::Timestamp::Unknown
            || meta.version != 1
            || !registration::is_raw_stream(meta.stream)
            || (cfg!(feature = "f1-local")
                && catalog::stream_at(p, e.source_index) != Some(meta.stream))
        {
            return Err(Error::Dependencies);
        }
        let mark = Mark {
            instance: meta.instance,
            boot: meta.boot,
            jump_epoch: b.anchor.at.jump_epoch,
            mono_us: raw.mono_us,
        };
        let reference = reference(b);
        let segment = b.anchor.segment.ok_or(Error::Dependencies)?;
        let entries = [b];
        let derived = clock::resolve(
            mark,
            reference,
            Some((b.boundary, segment.end_us)),
            &entries,
        )
        .map_err(|_| Error::Dependencies)?
        .time;
        Ok(Projection {
            utc_us: derived.utc_us,
            lower_us: derived.lower_us,
            upper_us: derived.upper_us,
            reference,
        })
    }
}

impl Evidence {
    pub(crate) fn derived_source(self, r: &atomfast_core::raw::RawSlot) -> Option<u32> {
        let b = self.binding;
        let m = r.meta;
        let atomfast_core::raw::Timestamp::Derived(utc) = m.timestamp else {
            return None;
        };
        if m.version != 2
            || !registration::is_raw_stream(m.stream)
            || m.instance != b.anchor.at.instance
            || m.boot != b.anchor.at.boot
        {
            return None;
        }
        let mark = Mark {
            mono_us: r.mono_us,
            ..b.anchor.at
        };
        let entries = [b];
        let t = clock::resolve(
            mark,
            reference(b),
            Some((b.boundary, b.anchor.segment?.end_us)),
            &entries,
        )
        .ok()?
        .time;
        (utc == t.utc_us).then_some(self.source_index)
    }
}

// Read only after validation by Store::clocks.
pub(super) fn revision(p: &Page, i: usize) -> u64 {
    get(record(p, i), 0)
}

pub(crate) fn present(d: &Descriptor) -> bool {
    d[BASE + 6] != 0
}
