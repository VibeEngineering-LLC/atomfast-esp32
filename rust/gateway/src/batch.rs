//! Two-part M1 profile 2 batches, ordinary AFM1 rows (kinds 1..3).
//! Immutable input is supplied by the protected original owner. The grant
//! field is its public identifier only. No transport credentials are stored.
use super::{
    status::{self, Binding, Patch, State, Status},
    Descriptor, Error, Flash, Page, Region, Store, PAGE,
};
use crate::delivery;
use atomfast_core::{
    afm::{page_crc, Slot},
    exchange::{Attempt, Operation, Position, MAX_ROWS},
};

pub type Pair = [Page; 2];
pub const END: usize = status::SIZE + 2 * 24;
const ROW: usize = 112;
const START: usize = 256;

/// Held bytes, checksum and SHA-256 are from the same verified immutable
/// source including the original operation and dictionary mapping.
pub struct Held<'a> {
    pub slot: usize,
    pub original: &'a Slot,
    pub reference: u64,
    pub checksum: u32,
    pub digest: [u8; 32],
    pub source_revision: u64,
}

pub struct Batch<'a> {
    pub binding: Binding,
    pub attempt: &'a Attempt,
    pub positions: &'a [Position],
    pub held: &'a [Held<'a>],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub phase: u8,
    pub applied: u64,
    pub step: u64,
}
fn wide(b: &[u8]) -> u64 {
    u64::from_le_bytes(b[..8].try_into().unwrap())
}
fn mask(count: usize) -> u64 {
    u64::MAX >> (64 - count)
}
fn offset(worker: u8) -> usize {
    status::SIZE + 24 * worker as usize
}
fn physical(worker: u8, bank: u8, part: usize) -> u32 {
    status::BASE + status::PAGES as u32 + 4 * worker as u32 + 2 * bank as u32 + part as u32
}
fn row(pair: &mut Pair, i: usize) -> &mut [u8] {
    let k = START + (i % 32) * ROW;
    &mut pair[i / 32][k..k + ROW]
}
fn matches_slot(h: &Held<'_>, pos: &Position) -> bool {
    let b = h.original;
    b[..24] == pos.instance
        && b[24] == pos.kind as u8
        && b[32..36] == pos.stream.to_le_bytes()
        && b[36..40] == pos.version.to_le_bytes()
        && b[40..48] == pos.seq.to_le_bytes()
        && pos.source_revision == h.source_revision
        && h.slot < status::SLOTS
        && pos.version != 0
}
fn write_row(r: &mut [u8], h: &Held<'_>, pos: &Position) {
    r.fill(0);
    r[..40].copy_from_slice(&pos.identity()[..40]);
    r[40] = pos.operation as u8;
    r[41] = State::Sending as u8;
    r[44..52].copy_from_slice(&h.reference.to_le_bytes());
    r[52..60].copy_from_slice(&pos.source_revision.to_le_bytes());
    r[60..64].copy_from_slice(&h.checksum.to_le_bytes());
    r[64] = pos.kind as u8;
    r[80..112].copy_from_slice(&h.digest);
}
fn set_progress(pair: &mut Pair, progress: Progress) {
    for p in pair {
        let d = &mut p[64..256];
        d[126] = progress.phase;
        d[128..136].copy_from_slice(&progress.applied.to_le_bytes());
        d[136..144].copy_from_slice(&progress.step.to_le_bytes());
    }
}
fn progress(p: &Page) -> Progress {
    Progress {
        phase: p[190],
        applied: wide(&p[192..]),
        step: wide(&p[200..]),
    }
}
fn next_state(code: u8, op: Operation) -> State {
    match code {
        1 => State::Stored,
        2 => State::Witnessed,
        4 | 7 => State::Conflict,
        3 | 5 if op != Operation::Verify => State::Ready,
        8 if op == Operation::Verify => State::Ready,
        _ => State::Unknown,
    }
}
impl Batch<'_> {
    fn check<E>(&self) -> Result<[u8; 128], Error<E>> {
        let a = self.attempt;
        let header = a
            .response_header(self.positions.len())
            .ok_or(Error::InvalidEdit)?;
        if !self.binding.accepts(a) || self.held.len() != self.positions.len() {
            return Err(Error::Dependencies);
        }
        for (i, (h, pos)) in self.held.iter().zip(self.positions).enumerate() {
            if !matches_slot(h, pos)
                || self.held[..i].iter().any(|v| v.slot == h.slot)
                || self.positions[..i]
                    .iter()
                    .any(|v| v.identity()[..36] == pos.identity()[..36])
            {
                return Err(Error::Conflict);
            }
        }
        Ok(header)
    }
    fn init<E>(&self, pair: &mut Pair) -> Result<(), Error<E>> {
        let header = self.check()?;
        let count = self.positions.len();
        init_pair(pair, &header, count, self.attempt.worker);
        for (i, (h, pos)) in self.held.iter().zip(self.positions).enumerate() {
            write_row(row(pair, i), h, pos);
        }
        Ok(())
    }
    fn compare<E>(&self, pair: &mut Pair) -> Result<Progress, Error<E>> {
        let header = self.check()?;
        let n = self.positions.len();
        let prog = pair_progress(pair, &header, n, self.attempt.worker)?;
        for (i, (h, pos)) in self.held.iter().zip(self.positions).enumerate() {
            compare_row(row(pair, i), h, pos, prog, i)?;
        }
        Ok(prog)
    }
}

#[path = "manifest_store.rs"]
mod manifest_store;
fn init_pair(pair: &mut Pair, header: &[u8; 128], count: usize, worker: u8) {
    for (i, p) in pair.iter_mut().enumerate() {
        p.fill(0);
        let d = &mut p[64..256];
        d[..120].copy_from_slice(&header[..120]);
        d[120] = count as u8;
        d[122] = i as u8;
        d[124] = 1;
        d[125] = worker;
        d[127] = count as u8;
        d[144] = 2;
    }
}
fn pair_progress<E>(
    pair: &Pair,
    header: &[u8; 128],
    n: usize,
    worker: u8,
) -> Result<Progress, Error<E>> {
    let prog = progress(&pair[0]);
    let all = mask(n);
    let mode = pair[0][188];
    if !matches!(mode, 1 | 2) {
        return Err(Error::Dependencies);
    }
    if prog.applied & !all != 0
        || !match prog.phase {
            0 | 1 => prog.applied == 0 && prog.step == 0,
            2 => prog.applied != 0 && prog.applied != all && prog.step > 0,
            3 => prog.applied == all && prog.step > 0,
            _ => false,
        }
        || prog.step > u64::from(prog.applied.count_ones())
    {
        return Err(Error::Dependencies);
    }
    for (i, p) in pair.iter().enumerate() {
        let d = &p[64..256];
        if d[..120] != header[..120]
            || d[120..128] != [n as u8, 0, i as u8, 0, mode, worker, prog.phase, n as u8]
            || progress(p) != prog
            || d[144] != 2
            || d[145..] != [0; 47]
            || p[START + ROW * n.saturating_sub(i * 32).min(32)..]
                .iter()
                .any(|v| *v != 0)
        {
            return Err(Error::Dependencies);
        }
    }

    Ok(prog)
}
fn compare_row<E>(
    r: &[u8],
    h: &Held<'_>,
    pos: &Position,
    prog: Progress,
    i: usize,
) -> Result<(), Error<E>> {
    let mut expected = [0; ROW];
    write_row(&mut expected, h, pos);

    if !matches!(r[42], 0..=5 | 7 | 8)
        || r[42] == 8 && pos.operation != Operation::Verify
        || prog.phase == 0 && r[42] != 0
    {
        return Err(Error::Dependencies);
    }
    expected[42] = r[42];
    if prog.applied & (1 << i) != 0 {
        expected[41] = next_state(r[42], pos.operation) as u8;
    }
    if r != expected {
        return Err(Error::Conflict);
    }

    Ok(())
}

#[path = "interruption.rs"]
mod interruption;
#[path = "batch_recovery.rs"]
mod recovery;
pub(crate) use interruption::Interruption;
pub use recovery::BootBuffers;

/// Workspace is provided by the writer, not allocated on the callback stack.
pub struct Scratch<'a> {
    pub pair: &'a mut Pair,
    pub descriptor: &'a mut Descriptor,
    pub page: &'a mut Page,
    pub patches: &'a mut [Patch; MAX_ROWS],
}
pub enum Action<'a> {
    /// Called only after exclusive key reservation and durable original hold.
    Reserve,
    /// Publish local raw holds and Sending in one root (up to eight status pages).
    Claim,
    Reply(&'a [u8]),
    Apply,
    /// Mandatory after reboot, loss of continuity, transport error or revocation.
    /// Never consume old successes for rows not already in the applied mask.
    Abandon,
}

fn read_part<F: Flash>(
    m: &mut super::Media<F>,
    d: &[u8],
    worker: u8,
    part: usize,
    root: u64,
    p: &mut Page,
) -> Result<(), Error<F::Error>> {
    let k = offset(worker);
    let bank = d[k];
    let generation = wide(&d[k + 8..]);
    if bank > 1 || generation == 0 || generation > root || d[k + 1..k + 8] != [0; 7] {
        return Err(Error::Dependencies);
    }
    m.read(
        Region::Protected,
        physical(worker, bank, part) * PAGE as u32,
        p,
    )?;
    let crc = k + 16 + 4 * part;
    if &p[..4] != b"M1BT"
        || p[4..8] != [2, worker, bank, part as u8]
        || wide(&p[8..]) != generation
        || p[16..60] != [0; 44]
        || p[60..64] != d[crc..crc + 4]
        || p[60..64] != page_crc(p).to_le_bytes()
    {
        return Err(Error::Dependencies);
    }
    Ok(())
}
pub(super) fn verify_links<F: Flash>(
    m: &mut super::Media<F>,
    generation: u64,
    d: &[u8],
    p: &mut Page,
) -> Result<(), Error<F::Error>> {
    for worker in 0..2 {
        let k = offset(worker);
        if d[k..k + 24] == [0; 24] {
            continue;
        }
        let mut head = [0; 192];
        for i in 0..2 {
            read_part(m, d, worker, i, generation, p)?;
            if p[186..188] != [i as u8, 0] || p[189] != worker || p[208] != 2 {
                return Err(Error::Dependencies);
            }
            if i == 0 {
                head.copy_from_slice(&p[64..256]);
                head[122] = 1;
            } else if head != p[64..256] {
                return Err(Error::Dependencies);
            }
        }
    }
    Ok(())
}
impl<F: Flash> Store<'_, F> {
    fn stage_pair(
        &mut self,
        worker: u8,
        bank: u8,
        d: &mut Descriptor,
        pair: &mut Pair,
    ) -> Result<(), Error<F::Error>> {
        let k = offset(worker);
        let generation = self.root.successor()?.generation;
        d[k] = bank;
        d[k + 8..k + 16].copy_from_slice(&generation.to_le_bytes());
        for (i, part) in pair.iter_mut().enumerate() {
            part[..4].copy_from_slice(b"M1BT");
            part[4..8].copy_from_slice(&[2, worker, bank, i as u8]);
            part[8..16].copy_from_slice(&generation.to_le_bytes());
            let crc = page_crc(part).to_le_bytes();
            part[60..64].copy_from_slice(&crc);
            let pos = k + 16 + 4 * i;
            d[pos..pos + 4].copy_from_slice(&crc);
            self.stage(Region::Protected, physical(worker, bank, i), part)?;
        }
        Ok(())
    }
    fn check_original(&mut self, h: &Held<'_>, p: &mut Page) -> Result<(), Error<F::Error>> {
        self.read_page((h.slot / 21) as u16, p)?;
        let start = 64 + 192 * (h.slot % 21);
        if p[start..start + 192] != h.original[..] {
            return Err(Error::Conflict);
        }
        self.verify_source(h.original, h.source_revision, p)
    }
    /// active is sampled from the authenticated live connection. The owner
    /// rechecks continuity and original holds at the publication boundary.
    pub fn batch_step(
        &mut self,
        expected: u64,
        b: &Batch<'_>,
        action: Action<'_>,
        active: Option<&Attempt>,
        mut authorized: impl FnMut() -> bool,
        work: Scratch<'_>,
    ) -> Result<Progress, Error<F::Error>> {
        if expected != self.generation() || self.staged() {
            return Err(Error::Conflict);
        }
        let Scratch {
            descriptor: d,
            page: p,
            pair,
            patches,
        } = work;
        b.check()?;
        let worker = b.attempt.worker;
        let k = offset(worker);
        let abandon = matches!(action, Action::Abandon);
        if !abandon && active != Some(b.attempt) {
            return Err(Error::Dependencies);
        }
        if !authorized() {
            self.live_batches[worker as usize] = None;
            return Err(Error::Dependencies);
        }
        self.status_root(b.binding, d, p)?;
        if d[5] as usize != status::PAGES {
            return Err(Error::Conflict);
        }
        if !abandon
            && !matches!(action, Action::Reserve | Action::Claim)
            && self.live_batches[worker as usize] != Some(b.attempt.batch_generation)
        {
            return Err(Error::Conflict);
        }
        let mut bank = 0;
        if matches!(action, Action::Reserve | Action::Claim) {
            if d[k..k + 24] != [0; 24] {
                return Err(Error::Conflict);
            }
            let other = worker ^ 1;
            let link = offset(other);
            if d[link..link + 24] != [0; 24] {
                for part in 0..2 {
                    read_part(self.media, d, other, part, expected, p)?;
                    let count = p[184] as usize;
                    if !(1..=64).contains(&count) {
                        return Err(Error::Dependencies);
                    }
                    for i in 0..count.saturating_sub(32 * part).min(32) {
                        let start = START + i * ROW;
                        if b.positions
                            .iter()
                            .any(|pos| pos.identity()[..36] == p[start..start + 36])
                        {
                            return Err(Error::Conflict);
                        }
                    }
                }
            }
            b.init(pair)?;
            if matches!(action, Action::Claim) {
                self.claim_local(b, patches, d, p)?;
            } else {
                for h in b.held {
                    self.check_original(h, p)?;
                    if self.status(b.binding, h.slot, true, d, p)?.state != State::Sending {
                        return Err(Error::Conflict);
                    }
                }
            }
        } else {
            for (i, part) in pair.iter_mut().enumerate() {
                read_part(self.media, d, worker, i, expected, part)?;
            }
            bank = d[k] ^ 1;
            let mut prog = b.compare(pair)?;
            if prog.phase == 3 || pair[0][188] == 2 && !abandon {
                return Err(Error::Conflict);
            }
            match action {
                Action::Reply(bytes) => {
                    if prog.phase != 0 {
                        return Err(Error::Conflict);
                    }
                    let result = delivery::match_reply(active, b.attempt, b.positions, bytes)
                        .map_err(|_| Error::Dependencies)?;
                    for (i, h) in b.held.iter().enumerate() {
                        self.check_original(h, p)?;
                        row(pair, i)[42] = result[i].map_or(0, |v| v as u8);
                    }
                    prog.phase = 1;
                }
                Action::Apply | Action::Abandon => {
                    if !abandon && prog.phase == 0 {
                        return Err(Error::Conflict);
                    }
                    if abandon {
                        for part in pair.iter_mut() {
                            part[188] = 2;
                        }
                    }
                    let mut order = [0u8; MAX_ROWS];
                    let mut count = 0;
                    for i in 0..b.held.len() {
                        if prog.applied & (1 << i) == 0 {
                            order[count] = i as u8;
                            count += 1;
                        }
                    }
                    order[..count].sort_unstable_by_key(|&i| b.held[i as usize].slot);
                    let (mut pages, mut previous, mut n) = (0, None, 0);
                    for &index in &order[..count] {
                        let i = index as usize;
                        let h = &b.held[i];
                        let page = h.slot / status::WORDS;
                        if previous != Some(page) {
                            if pages == 8 {
                                break;
                            }
                            pages += 1;
                            previous = Some(page);
                        }
                        self.check_original(h, p)?;
                        let old = self.status(b.binding, h.slot, true, d, p)?;
                        if old.state != State::Sending {
                            return Err(Error::Conflict);
                        }
                        let r = row(pair, i);
                        if abandon {
                            r[42] = 0;
                        }
                        let state = next_state(r[42], b.positions[i].operation);
                        patches[n] = Patch {
                            slot: h.slot,
                            expected: old,
                            next: Status { state, ..old },
                        };
                        r[41] = state as u8;
                        n += 1;
                        prog.applied |= 1 << i;
                    }
                    self.prepare_status(expected, b.binding, &patches[..n], d, p)?;
                    prog.step += 1;
                    prog.phase = if prog.applied == mask(b.positions.len()) {
                        3
                    } else {
                        2
                    };
                }
                Action::Reserve | Action::Claim => return Err(Error::Conflict),
            }
            set_progress(pair, prog);
        }
        let result = b.compare(pair)?;
        self.stage_pair(worker, bank, d, pair)?;
        if !authorized() {
            self.live_batches[worker as usize] = None;
            return Err(Error::Dependencies);
        }
        self.publish_status(d, p)?;
        self.live_batches[worker as usize] = if abandon || result.phase == 3 {
            None
        } else {
            Some(b.attempt.batch_generation)
        };
        Ok(result)
    }
}
impl<F: Flash> Store<'_, F> {
    /// Release only when every remaining debt has an independent durable
    /// basis. Reclaiming the inactive pages is deferred to the next reserve.
    pub fn release_batch(
        &mut self,
        expected: u64,
        b: &Batch<'_>,
        work: Scratch<'_>,
        accounted: impl FnOnce(&Pair) -> bool,
    ) -> Result<(), Error<F::Error>> {
        if expected != self.generation() || self.staged() {
            return Err(Error::Conflict);
        }
        b.check()?;
        let Scratch {
            descriptor: d,
            page: p,
            pair,
            ..
        } = work;
        let worker = b.attempt.worker;
        self.status_root(b.binding, d, p)?;
        for (i, part) in pair.iter_mut().enumerate() {
            read_part(self.media, d, worker, i, expected, part)?;
        }
        if b.compare(pair)?.phase != 3 || !accounted(pair) {
            return Err(Error::Dependencies);
        }
        let k = offset(worker);
        d[k..k + 24].fill(0);
        self.publish_status(d, p)
    }
}

impl<F: Flash> Store<'_, F> {
    // Retain keys until release of their batch. A forced eviction first
    // requires a separate, durable transfer of the reconciliation debt.
    pub(super) fn guard_held(
        &mut self,
        d: &Descriptor,
        edits: &[super::Edit],
        p: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        for worker in 0..2 {
            let k = offset(worker);
            if d[k..k + 24] == [0; 24] {
                continue;
            }
            for e in edits {
                let key = |bytes: &[u8]| {
                    let mut v = [0; 36];
                    v[..24].copy_from_slice(&bytes[..24]);
                    v[24..28].copy_from_slice(&bytes[32..36]);
                    v[28..36].copy_from_slice(&bytes[40..48]);
                    v
                };
                let incoming = key(e.slot);
                let old = if e.change == super::afm::Change::Replace {
                    self.read_page(e.page, p)?;
                    Some(key(&p[64 + 192 * e.index..]))
                } else {
                    None
                };
                for part in 0..2 {
                    read_part(self.media, d, worker, part, self.root.generation, p)?;
                    let n = p[184] as usize;
                    if !(1..=64).contains(&n) {
                        return Err(Error::Dependencies);
                    }
                    for i in 0..n.saturating_sub(32 * part).min(32) {
                        let start = START + i * ROW;
                        let held = &p[start..start + 36];
                        if held == incoming || old.is_some_and(|v| held == v) {
                            return Err(Error::Conflict);
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
