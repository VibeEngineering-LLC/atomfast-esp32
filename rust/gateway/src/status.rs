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
// 0..80 header, 80..194 physical permutation, 194..208 reserved,
// 208..1384 page generations and CRC32C, protected by the root checksum.
pub const SIZE: usize = 208 + PAGES * 12;
const MAGIC: &[u8; 4] = b"M1ST";
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Binding {
    pub target: [u8; 24],
    pub database_generation: u64,
    pub revision: u64,
    pub medium: [u8; 16],
}
impl Binding {
    fn write(self, d: &mut Descriptor) {
        d[8..32].copy_from_slice(&self.target);
        d[32..40].copy_from_slice(&self.database_generation.to_le_bytes());
        d[40..48].copy_from_slice(&self.revision.to_le_bytes());
        d[48..64].copy_from_slice(&self.medium);
    }
    fn matches(self, d: &Descriptor) -> bool {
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
    fn word(self) -> u32 {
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
fn valid(d: &[u8]) -> bool {
    if &d[..4] != MAGIC
        || d[4] != 1
        || d[5] as usize > PAGES
        || d[6] > 1
        || d[7] != 0
        || d[64..80] != [0; 16]
        || d[194..208] != [0; 14]
    {
        return false;
    }
    let mut used = 0u128;
    for &v in &d[80..80 + POOL] {
        if v as usize >= POOL || used & (1u128 << v) != 0 {
            return false;
        }
        used |= 1u128 << v;
    }
    true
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
    let k = 208 + 12 * id;
    let g = u64::from_le_bytes(d[k..k + 8].try_into().unwrap());
    if g == 0 {
        if d[k + 8..k + 12] != [0; 4] {
            return Err(Error::Dependencies);
        }
        p.fill(0);
        return Ok(());
    }
    media.read(Region::Protected, physical(d[80 + id]) * PAGE as u32, p)?;
    if g > generation
        || &p[..4] != b"M1SW"
        || p[4] != 1
        || p[5] as usize != id
        || p[6..8] != [0; 2]
        || p[8..32] != instance
        || p[32..40] != g.to_le_bytes()
        || p[40..60] != [0; 20]
        || p[60..64] != d[k + 8..k + 12]
        || p[60..64] != afm::page_crc(p).to_le_bytes()
    {
        return Err(Error::Dependencies);
    }
    for i in 0..WORDS {
        let w = word(p, i);
        if Status::parse(w).is_none() || (id * WORDS + i >= SLOTS && w != 0) {
            return Err(Error::Dependencies);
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
        self.stage(Region::Protected, physical(d[spare]), p)?;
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
        if d[5] as usize != PAGES {
            return Err(Error::Conflict);
        }
        if d[SIZE..super::batch::END].iter().any(|v| *v != 0) {
            return Err(Error::Conflict);
        }
        new.write(d);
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
    pub(super) fn check_edits(
        &mut self,
        d: &Descriptor,
        edits: &[super::Edit],
        p: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        let active = self.active_descriptor(p)?;
        if &active[..4] != MAGIC && &d[..4] != MAGIC {
            return Ok(());
        }
        if !valid(active)
            || !valid(d)
            || active[SIZE..super::batch::END] != d[SIZE..super::batch::END]
            || active[8..64] != d[8..64]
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
                    || d[spare] != active[80 + id]
                    || d[k..k + 8] != next.to_le_bytes()
                {
                    return Err(Error::Dependencies);
                }
                changed[n] = id;
                n += 1;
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
        if group >= PAGES || d[5] as usize != PAGES || self.staged() {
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
