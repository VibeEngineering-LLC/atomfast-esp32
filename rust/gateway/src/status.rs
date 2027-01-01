//! AFM1 statuses, storage.md and af08-capacity.md §01. Logical pages
//! follow physical AFM1 slots, never stream quotas. Only the single writer
//! may prepare a shadow, and must publish or discard it before the next step.
use super::{afm, Descriptor, Error, Flash, Page, Region, Store, PAGE};
use atomfast_core::exchange::Attempt;

pub const SLOTS: usize = 97965;
pub(super) const WORDS: usize = 1008;
pub(super) const PAGES: usize = SLOTS.div_ceil(WORDS);
pub(super) const BASE: u32 = 2 + 2 + 64 + 64;
const POOL: usize = PAGES + 16;
// 0..80 header, 80..194 physical permutation, 194..198 measurement permutation (XOR default), 198..208 local correction log link,
// 208..1384 page generations and CRC32C, protected by the root checksum.
pub const SIZE: usize = 208 + PAGES * 12;
// M1ST v3 only. The high bit marks an inherited page, verified against
// its original CRC before projecting every receipt to Unknown. A shadow
// publication materializes that projection and clears the bit atomically.
const INHERITED: u8 = 0x80;
const _: () = assert!(POOL + 4 <= INHERITED as usize);
const MAGIC: &[u8; 4] = b"M1ST";
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Binding {
    pub target: [u8; 24],
    pub database_generation: u64,
    pub revision: u64,
    pub medium: [u8; 16],
}
impl Binding {
    pub(super) fn write(self, d: &mut Descriptor) {
        d[8..32].copy_from_slice(&self.target);
        d[32..40].copy_from_slice(&self.database_generation.to_le_bytes());
        d[40..48].copy_from_slice(&self.revision.to_le_bytes());
        d[48..64].copy_from_slice(&self.medium);
    }
    pub(crate) fn matches(self, d: &Descriptor) -> bool {
        d[8..32] == self.target
            && d[32..40] == self.database_generation.to_le_bytes()
            && d[40..48] == self.revision.to_le_bytes()
            && d[48..64] == self.medium
    }
    pub fn accepts(self, a: &Attempt) -> bool {
        a.target == self.target
            && a.database_generation == self.database_generation
            && a.binding_revision == self.revision
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum State {
    Empty,
    Ready,
    Sending,
    Unknown,
    Stored,
    Witnessed,
    Conflict,
    Exempt,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status {
    pub state: State,
    pub internal: bool,
    pub card: bool,
    pub correction: bool,
}
impl Status {
    pub const EMPTY: Self = Self {
        state: State::Empty,
        internal: false,
        card: false,
        correction: false,
    };
    pub(crate) fn word(self) -> u32 {
        self.state as u32
            | (self.internal as u32) << 3
            | (self.card as u32) << 4
            | (self.correction as u32) << 5
    }
    fn parse(v: u32) -> Option<Self> {
        use State::*;
        if v >= 64 || (v & 7 == 0 && v != 0) {
            return None;
        }
        let state = [
            Empty, Ready, Sending, Unknown, Stored, Witnessed, Conflict, Exempt,
        ][(v & 7) as usize];
        Some(Self {
            state,
            internal: v & 8 != 0,
            card: v & 16 != 0,
            correction: v & 32 != 0,
        })
    }
}
pub struct Patch {
    pub slot: usize,
    pub expected: Status,
    pub next: Status,
}
pub fn initialize(d: &mut Descriptor, b: Binding) -> bool {
    if d[..SIZE].iter().any(|&v| v != 0) {
        return false;
    }
    d[..4].copy_from_slice(MAGIC);
    d[4] = 1;
    d[5] = PAGES as u8;
    b.write(d);
    for i in 0..POOL {
        d[80 + i] = i as u8;
    }
    true
}
pub(crate) fn valid(d: &[u8]) -> bool {
    if &d[..4] != MAGIC
        || !matches!(d[4], 1..=3)
        || (d[4] >= 2
            && (d[5] as usize != PAGES
                || d[8..32] == [0; 24]
                || d[32..40] == [0; 8]
                || d[40..48] == [0; 8]))
        || d[5] as usize > PAGES
        || d[6] > 1
        || d[7] != 0
        || d[64..80] != [0; 16]
        || !crate::wall_page::valid_link(&d[198..208])
    {
        return false;
    }
    let mut used = 0u128;
    for (id, mut v) in d[80..80 + POOL]
        .iter()
        .copied()
        .chain((0..4).map(|i| measure_id(d, i)))
        .enumerate()
    {
        if v & INHERITED != 0 {
            if d[4] != 3 || id >= PAGES || d[208 + id * 12..216 + id * 12] == [0; 8] {
                return false;
            }
            v &= !INHERITED;
        }
        if v as usize >= POOL + 4 || used & (1u128 << v) != 0 {
            return false;
        }
        used |= 1u128 << v;
    }
    true
}
pub(super) fn measure_id(d: &[u8], i: usize) -> u8 {
    d[194 + i] ^ ((POOL + i) as u8)
}
pub(super) fn location(v: u8) -> (Region, u32) {
    if usize::from(v) >= POOL {
        return (Region::MeasurementStatus, u32::from(v) - POOL as u32);
    }
    (Region::Protected, physical(v))
}
pub(super) fn swap_measure(d: &mut Descriptor, id: usize, n: usize) -> (Region, u32) {
    let k = 80 + PAGES + 8 * d[6] as usize + n;
    let spare = d[k];
    d[k] = measure_id(d, id);
    d[194 + id] = spare ^ ((POOL + id) as u8);
    location(spare)
}
fn physical(v: u8) -> u32 {
    // Skip the two batches of four pages and the two descriptor pages.
    BASE + u32::from(v) + if v as usize >= PAGES { 10 } else { 0 }
}
fn word(p: &Page, i: usize) -> u32 {
    let k = 64 + 4 * i;
    u32::from_le_bytes(p[k..k + 4].try_into().unwrap())
}
fn put(p: &mut Page, i: usize, v: u32) {
    let k = 64 + 4 * i;
    p[k..k + 4].copy_from_slice(&v.to_le_bytes());
}
fn load<F: Flash>(
    media: &mut super::Media<F>,
    instance: [u8; 24],
    generation: u64,
    d: &[u8],
    id: usize,
    p: &mut Page,
) -> Result<(), Error<F::Error>> {
    load_link(media, instance, generation, PageLink::from_map(d, id), p)
}

// Keep the reference, not a second copy of the root, while reusing the page buffer.
struct PageLink {
    id: usize,
    physical: u8,
    generation: u64,
    crc: [u8; 4],
}
impl PageLink {
    fn from_map(d: &[u8], id: usize) -> Self {
        let k = 208 + 12 * id;
        Self {
            id,
            physical: d[80 + id],
            generation: u64::from_le_bytes(d[k..k + 8].try_into().unwrap()),
            crc: d[k + 8..k + 12].try_into().unwrap(),
        }
    }
}
fn load_link<F: Flash>(
    media: &mut super::Media<F>,
    instance: [u8; 24],
    generation: u64,
    link: PageLink,
    p: &mut Page,
) -> Result<(), Error<F::Error>> {
    let PageLink {
        id,
        physical,
        generation: g,
        crc,
    } = link;
    if g == 0 {
        if crc != [0; 4] {
            return Err(Error::Dependencies);
        }
        p.fill(0);
        return Ok(());
    }
    let (region, sector) = location(physical & !INHERITED);
    media.read(region, sector * PAGE as u32, p)?;
    if g > generation
        || &p[..4] != b"M1SW"
        || p[4] != 1
        || p[5] as usize != id
        || p[6..8] != [0; 2]
        || p[8..32] != instance
        || p[32..40] != g.to_le_bytes()
        || p[40..60] != [0; 20]
        || p[60..64] != crc
        || p[60..64] != afm::page_crc(p).to_le_bytes()
    {
        return Err(Error::Dependencies);
    }
    for i in 0..WORDS {
        let w = word(p, i);
        if Status::parse(w).is_none() || (id * WORDS + i >= SLOTS && w != 0) {
            return Err(Error::Dependencies);
        }
        if physical & INHERITED != 0 && w != 0 {
            if w & !32 != (State::Witnessed as u32 | 8) {
                return Err(Error::Dependencies);
            }
            put(p, i, (w & !7) | State::Unknown as u32);
        }
    }
    Ok(())
}
pub(super) fn validate<F: Flash>(
    m: &mut super::Media<F>,
    instance: [u8; 24],
    generation: u64,
    p: &mut Page,
) -> Result<(), Error<F::Error>> {
    if &p[64..68] != MAGIC {
        return Ok(());
    }
    let mut map = [0; super::batch::END];
    map.copy_from_slice(&p[64..64 + super::batch::END]);
    super::batch::verify_links(m, generation, &map, p)?;
    if !valid(&map) {
        return Err(Error::Dependencies);
    }
    for id in 0..PAGES {
        load(m, instance, generation, &map, id, p)?;
    }
    Ok(())
}

impl<F: Flash> Store<'_, F> {
    pub(super) fn status_root(
        &mut self,
        b: Binding,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        if self.uncertain() {
            return Err(Error::Uncertain);
        }
        d.copy_from_slice(self.active_descriptor(p)?);
        if !valid(d) || !b.matches(d) {
            return Err(Error::Dependencies);
        }
        Ok(())
    }
    #[cfg(feature = "f1")]
    pub(crate) fn observed_status(
        &mut self,
        d: &Descriptor,
        slot: usize,
        p: &mut Page,
    ) -> Option<u32> {
        if self.uncertain()
            || slot >= SLOTS
            || !valid(d)
            || d[5] as usize != PAGES
            || self.active_descriptor(p).ok()? != d
        {
            return None;
        }
        load(
            self.media,
            self.root.instance,
            self.root.generation,
            d,
            slot / WORDS,
            p,
        )
        .ok()?;
        Status::parse(word(p, slot % WORDS)).map(Status::word)
    }
    pub fn status(
        &mut self,
        b: Binding,
        slot: usize,
        card_verified: bool,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<Status, Error<F::Error>> {
        self.status_root(b, d, p)?;
        if slot >= SLOTS || d[5] as usize != PAGES {
            return Err(Error::InvalidEdit);
        }
        load(
            self.media,
            self.root.instance,
            self.root.generation,
            d,
            slot / WORDS,
            p,
        )?;
        let mut s = Status::parse(word(p, slot % WORDS)).ok_or(Error::Dependencies)?;
        s.card &= card_verified;
        Ok(s)
    }
    fn shadow(
        &mut self,
        d: &mut Descriptor,
        id: usize,
        n: usize,
        p: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        let g = self.root.successor()?.generation;
        let spare = 80 + PAGES + 8 * d[6] as usize + n;
        p[..64].fill(0);
        p[..4].copy_from_slice(b"M1SW");
        p[4] = 1;
        p[5] = id as u8;
        p[8..32].copy_from_slice(&self.root.instance);
        p[32..40].copy_from_slice(&g.to_le_bytes());
        let crc = afm::page_crc(p).to_le_bytes();
        p[60..64].copy_from_slice(&crc);
        let (region, sector) = location(d[spare]);
        self.stage(region, sector, p)?;
        d[80 + id] &= !INHERITED;
        d.swap(80 + id, spare);
        let k = 208 + 12 * id;
        d[k..k + 8].copy_from_slice(&g.to_le_bytes());
        d[k + 8..k + 12].copy_from_slice(&crc);
        Ok(())
    }
    /// Sorted, distinct slots from a verified allocation or matched reply.
    /// On success pass d into the same AFM1 commit as the associated edits.
    /// On error discard d. No publication takes place in this method.
    pub fn prepare_status(
        &mut self,
        expected: u64,
        b: Binding,
        patches: &[Patch],
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        if self.staged() || expected != self.generation() {
            return Err(Error::Conflict);
        }
        self.status_root(b, d, p)?;
        if d[5] as usize != PAGES
            || patches.is_empty()
            || patches.windows(2).any(|v| v[0].slot >= v[1].slot)
            || patches
                .iter()
                .any(|q| q.slot >= SLOTS || Status::parse(q.next.word()) != Some(q.next))
        {
            return Err(Error::InvalidEdit);
        }
        let mut n = 0;
        for group in patches.chunk_by(|a, b| a.slot / WORDS == b.slot / WORDS) {
            if n >= 8 {
                return Err(Error::InvalidEdit);
            }
            let id = group[0].slot / WORDS;
            load(self.media, self.root.instance, expected, d, id, p)?;
            for q in group {
                if word(p, q.slot % WORDS) != q.expected.word() {
                    return Err(Error::Conflict);
                }
                put(p, q.slot % WORDS, q.next.word());
            }
            self.shadow(d, id, n, p)?;
            n += 1;
        }
        d[6] ^= 1;
        Ok(())
    }
    pub(super) fn publish_status(
        &mut self,
        d: &Descriptor,
        p: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        let next = self.root.successor()?;
        p[64..].copy_from_slice(d);
        self.publish(next, p)
    }
    /// M1ST v2 records the transition from an unassigned M1ID v2.
    /// No permission, batch, receipt or medium change crosses this boundary.
    #[cfg(not(feature = "f1-local"))]
    pub(crate) fn assign_primary(
        &mut self,
        old: Binding,
        grant: atomfast_core::pg::grant::Grant,
        live: impl FnOnce() -> Option<u64>,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<Binding, Error<F::Error>> {
        if !self.settled() || old.target != [0; 24] || old.database_generation != 0 {
            return Err(Error::Conflict);
        }
        self.status_root(old, d, p)?;
        if d[4] != 1
            || d[5] as usize != PAGES
            || d[SIZE..super::batch::END].iter().any(|&v| v != 0)
            || d[super::ingress_log::END..].iter().any(|&v| v != 0)
        {
            return Err(Error::Conflict);
        }
        for id in 0..PAGES {
            let k = 208 + 12 * id;
            if d[k..k + 12] == [0; 12] {
                continue;
            }
            load(
                self.media,
                self.root.instance,
                self.root.generation,
                d,
                id,
                p,
            )?;
            for i in 0..WORDS {
                let v = word(p, i);
                if v != 0 && v & !32 != (State::Ready as u32 | 8) {
                    return Err(Error::Conflict);
                }
            }
        }
        let scope = live()
            .and_then(|now| grant.live_scope(now))
            .ok_or(Error::Conflict)?;
        if scope.worker != 0
            || scope.instance != self.instance()
            || scope.target == [0; 24]
            || scope.generation == 0
            || scope.revision < old.revision
        {
            return Err(Error::Conflict);
        }
        let new = Binding {
            target: scope.target,
            database_generation: scope.generation,
            revision: scope.revision,
            medium: old.medium,
        };
        d[4] = 2;
        self.allow_loss_binding(new, d, p)?;
        self.bind_events(new, d, p)?;
        self.publish_status(d, p)?;
        Ok(new)
    }
    #[cfg(not(feature = "f1-local"))]
    pub(crate) fn change_recipient(
        &mut self,
        old: Binding,
        next: atomfast_core::pg::grant::Scope,
        grant: atomfast_core::pg::grant::Grant,
        live: impl FnOnce() -> Option<u64>,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<Binding, Error<F::Error>> {
        if !self.settled()
            || old.target == [0; 24]
            || old.database_generation == 0
            || next.instance != self.instance()
            || next.worker != 0
            || next.target == [0; 24]
            || next.generation == 0
            || next.revision <= old.revision
        {
            return Err(Error::Conflict);
        }
        self.status_root(old, d, p)?;
        if d[5] as usize != PAGES
            || d[SIZE..super::batch::END].iter().any(|&v| v != 0)
            || d[super::ingress_log::END..].iter().any(|&v| v != 0)
        {
            return Err(Error::Conflict);
        }
        for id in 0..PAGES {
            let k = 208 + 12 * id;
            if d[k..k + 12] == [0; 12] {
                continue;
            }
            load(
                self.media,
                self.root.instance,
                self.root.generation,
                d,
                id,
                p,
            )?;
            for i in 0..WORDS {
                let v = word(p, i);
                if v != 0 && v & !32 != (State::Witnessed as u32 | 8) {
                    return Err(Error::Conflict);
                }
            }
            d[80 + id] |= INHERITED;
        }
        if live().and_then(|t| grant.live_scope(t)) != Some(next) {
            return Err(Error::Conflict);
        }
        let binding = Binding {
            target: next.target,
            database_generation: next.generation,
            revision: next.revision,
            medium: old.medium,
        };
        d[4] = 3;
        self.allow_loss_binding(binding, d, p)?;
        self.bind_events(binding, d, p)?;
        self.publish_status(d, p)?;
        Ok(binding)
    }
    /// Disable use of the entire old map before touching its first page.
    pub fn begin_rebind(
        &mut self,
        expected: u64,
        old: Binding,
        new: Binding,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        if self.staged() || self.generation() != expected || new.revision <= old.revision {
            return Err(Error::Conflict);
        }
        self.status_root(old, d, p)?;
        if d[4] != 1 || d[5] as usize != PAGES {
            return Err(Error::Conflict);
        }
        if d[SIZE..super::batch::END].iter().any(|v| *v != 0) {
            return Err(Error::Conflict);
        }
        if d[super::ingress_log::END..].iter().any(|&b| b != 0) {
            return Err(Error::Conflict);
        }
        self.allow_loss_binding(new, d, p)?;
        // A standalone status map can precede initialization of M1NO.
        // Only the entirely empty extension has no event binding to validate.
        if d[SIZE..].iter().all(|&v| v == 0) {
            new.write(d);
        } else {
            self.bind_events(new, d, p)?;
        }
        d[5] = 0;
        self.publish_status(d, p)
    }
    /// Process at most one allocated page; blank runs require no flash copy.
    /// Caller must reconcile old debts before switching targets.
    pub fn resume_rebind(
        &mut self,
        b: Binding,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<bool, Error<F::Error>> {
        if self.staged() {
            return Err(Error::Conflict);
        }
        self.status_root(b, d, p)?;
        let mut id = d[5] as usize;
        if id == PAGES {
            return Ok(true);
        }
        while id < PAGES && d[208 + 12 * id..216 + 12 * id] == [0; 8] {
            id += 1;
        }
        if id < PAGES {
            load(
                self.media,
                self.root.instance,
                self.root.generation,
                d,
                id,
                p,
            )?;
            for i in 0..WORDS {
                let mut s = Status::parse(word(p, i)).ok_or(Error::Dependencies)?;
                if s.state != State::Empty {
                    if s.state != State::Exempt {
                        s.state = State::Unknown;
                    }
                    s.card = false;
                    put(p, i, s.word());
                }
            }
            self.shadow(d, id, 0, p)?;
            d[6] ^= 1;
            id += 1;
        }
        d[5] = id as u8;
        self.publish_status(d, p)?;
        Ok(id == PAGES)
    }
}

impl<F: Flash> Store<'_, F> {
    /// Status-only transaction. The caller checks the live key and version,
    /// reply identity, active grant and evidence before this step.
    pub fn apply_status(
        &mut self,
        expected: u64,
        b: Binding,
        patches: &[Patch],
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        if patches.iter().any(|q| {
            q.expected.state == State::Empty
                || q.next.state == State::Empty
                || q.slot / 21 >= self.count() as usize
        }) {
            return Err(Error::InvalidEdit);
        }
        self.prepare_status(expected, b, patches, d, p)?;
        self.publish_status(d, p)
    }
    // Use the published status of the exact victim. The shadow already
    // describes the incoming reading and cannot prove a prior receipt.
    pub(super) fn victim_status(
        &mut self,
        slot: usize,
        p: &mut Page,
    ) -> Result<Status, Error<F::Error>> {
        let active = self.active_descriptor(p)?;
        if slot >= SLOTS || !valid(active) || active[5] as usize != PAGES {
            return Err(Error::Dependencies);
        }
        let bound =
            active[8..32] != [0; 24] && active[32..40] != [0; 8] && active[40..48] != [0; 8];
        let link = PageLink::from_map(active, slot / WORDS);
        load_link(
            self.media,
            self.root.instance,
            self.root.generation,
            link,
            p,
        )?;
        let prior = Status::parse(word(p, slot % WORDS)).ok_or(Error::Dependencies)?;
        if !prior.internal
            || prior.card
            || (matches!(
                prior.state,
                State::Witnessed | State::Stored | State::Unknown
            ) && !bound)
        {
            return Err(Error::Conflict);
        }
        Ok(prior)
    }
    pub(super) fn check_edits(
        &mut self,
        d: &Descriptor,
        edits: &[super::Edit],
        p: &mut Page,
        link: Option<[u8; 6]>,
        interruption: Option<&super::batch::Interruption>,
    ) -> Result<(), Error<F::Error>> {
        let active = self.active_descriptor(p)?;
        if &active[..4] != MAGIC && &d[..4] != MAGIC {
            return Ok(());
        }
        if !valid(active)
            || !valid(d)
            || match interruption {
                Some(v) => !v.permits(active, d, edits, self.generation()),
                None => active[SIZE..super::batch::END] != d[SIZE..super::batch::END],
            }
            || active[4] != d[4]
            || active[8..64] != d[8..64]
            || active[198..208] != d[198..208]
            || (link.is_none() && active[194..198] != d[194..198])
            || active[super::measure_store::END..] != d[super::measure_store::END..]
            || {
                let range = super::ingress_log::END..super::measure_store::END;
                match link {
                    None => active[range.clone()] != d[range],
                    Some(v) => {
                        edits.len() != 1
                            || v[0] != 1
                            || v[1] != active[range.start + 1] ^ 1
                            || d[range] != v
                    }
                }
            }
            || active[5] as usize != PAGES
            || d[5] != active[5]
            || d[6] != active[6] ^ 1
        {
            return Err(Error::Dependencies);
        }
        let next = self.root.successor()?.generation;
        let mut changed = [0usize; 8];
        let mut n = 0;
        for id in 0..PAGES {
            let k = 208 + 12 * id;
            if active[80 + id] != d[80 + id] || active[k..k + 12] != d[k..k + 12] {
                let spare = 80 + PAGES + 8 * active[6] as usize + n;
                if n >= 8
                    || d[80 + id] != active[spare]
                    || d[spare] != (active[80 + id] & !INHERITED)
                    || d[k..k + 8] != next.to_le_bytes()
                {
                    return Err(Error::Dependencies);
                }
                changed[n] = id;
                n += 1;
            }
        }
        if link.is_some() {
            if n != 1 {
                return Err(Error::Dependencies);
            }
            let mut used = n;
            for id in 0..4 {
                if measure_id(active, id) != measure_id(d, id) {
                    let spare = 80 + PAGES + 8 * active[6] as usize + used;
                    if measure_id(d, id) != active[spare] || d[spare] != measure_id(active, id) {
                        return Err(Error::Dependencies);
                    }
                    used += 1;
                }
            }
        }
        for &id in &changed[..n] {
            load(self.media, self.root.instance, next, d, id, p)?;
        }
        for e in edits {
            if e.index >= 21 {
                return Err(Error::InvalidEdit);
            }
            let slot = e.page as usize * 21 + e.index;
            let id = slot / WORDS;
            if !changed[..n].contains(&id) {
                return Err(Error::Dependencies);
            }
            load(self.media, self.root.instance, next, d, id, p)?;
            let s = Status::parse(word(p, slot % WORDS)).ok_or(Error::Dependencies)?;
            if !s.internal || !matches!(s.state, State::Ready | State::Exempt) {
                return Err(Error::Dependencies);
            }
        }
        if let Some(v) = interruption {
            let mut group = None;
            for slot in v.others() {
                let id = slot / WORDS;
                if !changed[..n].contains(&id) {
                    return Err(Error::Dependencies);
                }
                if group != Some(id) {
                    load(self.media, self.root.instance, next, d, id, p)?;
                    group = Some(id);
                }
                let s = Status::parse(word(p, slot % WORDS)).ok_or(Error::Dependencies)?;
                if !s.internal || s.card || s.state != State::Unknown {
                    return Err(Error::Conflict);
                }
            }
        }
        self.guard_held(d, edits, p)?;
        Ok(())
    }
}

// A status page covers 48 entire data pages. Read it once per group while
// rebuilding the volatile placement index. Keep the physical copy bit intact
// for compare-and-swap. It never proves that a card is currently accessible.
pub(crate) const GROUP: usize = WORDS / afm::SLOTS;
const _: () = assert!(GROUP * afm::SLOTS == WORDS);
impl<F: Flash> Store<'_, F> {
    pub(crate) fn placement_group(
        &mut self,
        b: Binding,
        group: usize,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        self.status_root(b, d, p)?;
        if group >= PAGES || d[5] as usize != PAGES {
            return Err(Error::Conflict);
        }
        load(
            self.media,
            self.root.instance,
            self.root.generation,
            d,
            group,
            p,
        )
    }
}
pub(crate) fn placement_status(p: &Page, page: usize, index: usize) -> Option<Status> {
    Status::parse(word(p, page % GROUP * afm::SLOTS + index))
}
