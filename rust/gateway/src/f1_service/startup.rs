//! F07, after signature, S1 and image length checks. Never infer the
//! executing slot from the boot selector or from a USB command.
use crate::{
    s1,
    update::{
        log, otadata,
        upload::{BLOCK, MAX_BLOCKS},
        Image, Journal, Phase, Selection, Slot,
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Start {
    Working,
    /// No update permission. A caller unable to enforce this must stop.
    Restricted,
    /// No acquisition, promotion or normal start before full self-test.
    Trial(u64),
}

fn slot_base(slot: Slot) -> Option<u32> {
    let index = if slot == Slot::Zero { 0 } else { 1 };
    let part = s1::expected(10 + index)?;
    (part.kind == 0 && part.subtype == 16 + index as u32 && part.bytes == 0x500000)
        .then_some(part.base)
}

/// The caller authenticates running and checks the actual signed body range
/// and both erased selector tails. This check also rejects cross-slot PCs.
pub fn classify(j: Journal, pair: &otadata::Pair, running: Image, address: u32) -> Option<Start> {
    if address.checked_sub(slot_base(running.slot)?)? >= ((MAX_BLOCKS - 1) * BLOCK) as u32
        || j.generation == 0
        || (j.generation == 1) != (j.operation == 0)
        || [running.sha256, j.working.sha256]
            .iter()
            .any(|h| *h == [0; 32] || *h == [255; 32])
    {
        return None;
    }
    let state = otadata::inspect(j, pair);
    match j.phase {
        Phase::Accepted if j.working == running => {
            if j.operation == 0
                && (j.working.slot != Slot::Zero || *pair != [otadata::initial(running), [255; 32]])
            {
                return None;
            }
            Some(if state == Selection::Working {
                Start::Working
            } else {
                Start::Restricted
            })
        }
        Phase::Refused
            if j.operation != 0 && j.working == running && state == Selection::Working =>
        {
            Some(Start::Restricted)
        }
        Phase::TrialSpent(c)
            if j.operation != 0
                && c == running
                && c.slot != j.working.slot
                && c.sha256 != j.working.sha256
                && state == Selection::Pending(j.operation, c.slot) =>
        {
            Some(Start::Trial(j.operation))
        }
        _ => None,
    }
}

/// Canonical fingerprints from the approved frozen snapshot and independently
/// from the candidate's own decoders, before resuming acquisition.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct State {
    pub board: [u8; 6],
    pub volume: [u8; 24],
    pub settings: [u8; 32],
    pub queue: [u8; 32],
    pub journal: Journal,
}
pub struct Running {
    pub image: Image,
    pub pc: u32,
    pub signed_bytes: usize,
}
/// Trusted trial adapter. No default success path. A complete check includes
/// all required functions and F1ER read/continuation under the signed manifest.
pub trait SelfTest: otadata::TrialDevice {
    fn running(&self) -> Option<Running>;
    fn approved_state(&self) -> Option<State>;
    fn observed_state(&self) -> Option<State>;
    fn functions_and_f1er(&self, expected: &State) -> bool;
}

/// Invoke only in the uninterrupted trial. No automatic retry on failure.
/// The storage adapter must serialize self-test, selector and journal writes.
pub fn confirm_checked(p: &mut impl log::Pages, d: &mut impl SelfTest) -> bool {
    let Some(j) = log::load(p) else { return false };
    let Some(pair) = d.entries() else {
        return false;
    };
    let Some(run) = d.running() else { return false };
    let Some(expected) = d.approved_state() else {
        return false;
    };
    let Some(base) = slot_base(run.image.slot) else {
        return false;
    };
    if !(65536 + BLOCK..=MAX_BLOCKS * BLOCK).contains(&run.signed_bytes)
        || run.signed_bytes % 65536 != BLOCK
        || !run
            .pc
            .checked_sub(base)
            .is_some_and(|n| (n as usize) < run.signed_bytes - BLOCK)
        || classify(j, &pair, run.image, run.pc) != Some(Start::Trial(j.operation))
        || j.generation == u64::MAX
        || expected.journal != j
        || [[0; 6], [255; 6]].contains(&expected.board)
        || [[0; 24], [255; 24]].contains(&expected.volume)
        || [expected.settings, expected.queue]
            .iter()
            .any(|h| *h == [0; 32] || *h == [255; 32])
        || !d.verified(j.working)
        || !d.verified(run.image)
        || d.observed_state() != Some(expected)
        || !d.functions_and_f1er(&expected)
        || log::load(p) != Some(j)
        || d.entries() != Some(pair)
        || d.observed_state() != Some(expected)
    {
        return false;
    }
    otadata::confirm_trial(p, d, run.image, j.operation)
}
