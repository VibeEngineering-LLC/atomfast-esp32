//! Fresh evidence for a single M1 pass under exclusive update ownership.
//! This adapter reads flash only. The board supplies live facts, not a verdict.
use crate::{
    rom_verify::{BootPin, Candidate, Evidence, RomSdk},
    s1,
    signed_stream::SignedStream,
    target_s3::{self, Chip},
    update::{
        log,
        upload::{descriptor, Authenticated, Pass, Proposal, Verifier, BLOCK},
        Image, Journal, Phase, Selection, Slot,
    },
};
use core::marker::PhantomData;
use sha2::{Digest, Sha256};

/// Owner-provided internal DRAM, held exclusively until the pass finishes.
#[repr(align(4))]
pub struct Scratch(pub [u8; BLOCK]);

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Live {
    /// Independently pinned file and authenticated session from the live
    /// selection owner. Recheck identity and access on each call (§11).
    pub selection: Proposal,
    /// Journal A fixed at selection time, also during readback.
    pub selected_at: Journal,
    pub selector: Selection,
    pub executing: u32,
    pub working_bytes: usize,
    /// Exact installed binary length from trusted installation metadata.
    pub loader_bytes: usize,
    pub configured: u32,
    pub physical: u32,
}

pub struct Inventory {
    pub observed: [Option<u32>; 12],
    pub database: bool,
    pub service: bool,
    pub modes: bool,
    pub rollback: bool,
}

/// Same physical read view for journal, loader, S1 and both slots. The
/// board must validate installed S1 entries against s1::expected before
/// returning live facts, and reject missing, ambiguous or stale evidence.
pub trait Hardware: log::Pages {
    fn live(&self) -> Option<Live>;
    /// Model input only. ESP-IDF reads both revisions from eFuse directly.
    #[cfg(not(target_os = "espidf"))]
    fn chip(&self) -> Option<Chip>;
    /// Inventory for this precise pair, including pending operations, both
    /// server contracts, supported modes and reversible migration (§16).
    fn inventory(&self, p: &Proposal, w: Image) -> Option<Inventory>;
}

pub struct Source<'a, H, P> {
    hw: &'a H,
    scratch: &'a mut Scratch,
    key: PhantomData<P>,
}
impl<'a, H: Hardware, P: BootPin> Source<'a, H, P> {
    pub fn new(hw: &'a H, scratch: &'a mut Scratch) -> Self {
        Self {
            hw,
            scratch,
            key: PhantomData,
        }
    }
}

// The inner stream only supplies verified parts. It cannot mint evidence
// or ask for another W verification.
struct Leaf;
impl Evidence for Leaf {
    fn collect(self, _: Candidate<'_>) -> Option<Authenticated> {
        None
    }
}

fn installed(
    hw: &impl Hardware,
    buf: &mut Scratch,
    mut addr: u32,
    mut len: usize,
) -> Option<[u8; 32]> {
    let mut state = Sha256::new();
    while len > 0 {
        let n = len.min(BLOCK);
        let data = &mut buf.0[..n];
        if !hw.read(addr, data) {
            return None;
        }
        state.update(data);
        addr = addr.checked_add(n as u32)?;
        len -= n;
    }
    Some(state.finalize().into())
}

impl<H: Hardware, P: BootPin> Evidence for Source<'_, H, P> {
    fn collect(self, c: Candidate<'_>) -> Option<Authenticated> {
        let (p, pass) = c.binding?;
        let hw = self.hw;
        let live = hw.live()?;
        let (index, other) = match c.working {
            Slot::Zero => (10, Slot::One),
            Slot::One => (11, Slot::Zero),
        };
        let slot = s1::expected(index)?;
        if *c.key_digest != P::DIGEST
            || p != live.selection
            || p.session != c.session
            || p.working != c.working
            || p.bytes != c.bytes
            || p.candidate.slot != other
            || [c.session.boot, c.session.operation, c.session.client].contains(&0)
            || live.selector != Selection::Working
            || live.executing != slot.base
            || live.working_bytes > slot.bytes as usize
            || !(1..=0x8000).contains(&live.loader_bytes)
            || !s1::validate(live.configured, live.physical)
        {
            return None;
        }
        let j = log::load(hw)?;
        // The selection owner retains A across the operation. F alone
        // never supplies a new authorization (update::decide).
        let old = live.selected_at;
        if old.phase != Phase::Accepted
            || old.working.slot != p.working
            || old.operation >= p.session.operation
            || old.generation == 0
        {
            return None;
        }
        let expected = match pass {
            Pass::First => old,
            Pass::Readback => Journal {
                generation: old.generation.checked_add(1)?,
                operation: p.session.operation,
                working: old.working,
                phase: Phase::Writing(p.candidate),
            },
        };
        if j != expected {
            return None;
        }
        // M1CP hashes the exact binary files, excluding unused sector tails.
        let layout = installed(hw, self.scratch, 0x8000, 0xc00)?;
        let loader = installed(hw, self.scratch, 0, live.loader_bytes)?;
        let matches = |prefix: &[u8; 544]| prefix[328..360] == layout && prefix[360..392] == loader;
        #[cfg(target_os = "espidf")]
        let chip = Chip::read();
        #[cfg(not(target_os = "espidf"))]
        let chip = hw.chip()?;
        target_s3::check(chip, other, c.bytes, c.prefix, c.segments)?;
        if !matches(c.prefix) {
            return None;
        }
        let sdk = RomSdk::<P, _>::new(Leaf);
        #[cfg(test)]
        let sdk = {
            let mut sdk = sdk;
            sdk.test_verify(c.verify);
            sdk
        };
        let mut stream = SignedStream::new(live.working_bytes, sdk)?;

        for i in 0..live.working_bytes / BLOCK {
            let addr = slot.base.checked_add((i * BLOCK) as u32)?;
            if !hw.read(addr, &mut self.scratch.0) || !stream.feed(i, &self.scratch.0) {
                return None;
            }
        }
        if stream.verified_hash()? != j.working.sha256 {
            return None;
        }
        let (prefix, segments) = stream.verified_parts()?;
        target_s3::check(chip, c.working, live.working_bytes, prefix, segments)?;
        if !matches(prefix) {
            return None;
        }
        let w = descriptor(prefix, live.working_bytes).ok()?;
        let candidate = descriptor(c.prefix, p.bytes).ok()?;
        let facts = hw.inventory(&p, j.working)?;
        w.check_pair(&candidate, &facts.observed).ok()?;
        if [facts.database, facts.service] != [!cfg!(feature = "f1"); 2]
            || !facts.modes
            || !facts.rollback
            || hw.live()? != live
            || log::load(hw)? != j
        {
            return None;
        }
        Some(Authenticated {
            pinned_sha256: live.selection.candidate.sha256,
            working: j.working,
            working_bytes: live.working_bytes,
            working_prefix: *prefix,
            observed: facts.observed,
            database: Some(facts.database),
            service: Some(facts.service),
            modes: Some(facts.modes),
            rollback: Some(facts.rollback),
        })
    }
}

#[cfg(test)]
#[path = "working_image_tests.rs"]
mod tests;
