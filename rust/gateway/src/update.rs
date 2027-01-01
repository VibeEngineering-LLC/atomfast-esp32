//! M1/S1 boot policy model, docs/08.md В§09. No flash or SDK access.
//! The adapter must verify journal integrity and recency before supplying
//! evidence. A historical SDK marker does not qualify as a current selection.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    Zero,
    One,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Image {
    pub slot: Slot,
    pub sha256: [u8; 32],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Accepted,
    Writing(Image),
    Ready(Image),
    TrialSpent(Image),
    Refused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Journal {
    pub generation: u64,
    pub operation: u64,
    pub working: Image,
    pub phase: Phase,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Selection {
    Working,
    New(u64, Slot),
    Pending(u64, Slot),
    Valid(u64, Slot),
    Invalid,
    Aborted,
    Unknown,
}

#[cfg(not(feature = "f1-local"))]
pub trait Store {
    /// Return None for missing, ambiguous or damaged committed state.
    fn verified_journal(&self) -> Option<Journal>;
    fn selection(&self) -> Selection;
    /// Verify address, profile, layout, signature and entire image digest.
    fn verified(&self, image: Image) -> bool;
    /// Compare the predecessor and publish to a different page.
    fn commit(&mut self, previous: Journal, next: Journal) -> bool;
    fn select(&mut self, value: Selection) -> bool;
}

#[cfg(not(feature = "f1-local"))]
#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    Hold,
    Boot { image: Image, updates_allowed: bool },
    Trial { image: Image, operation: u64 },
}

#[cfg(not(feature = "f1-local"))]
fn advance(s: &mut impl Store, old: Journal, working: Image, phase: Phase) -> Option<Journal> {
    let next = Journal {
        generation: old.generation.checked_add(1)?,
        working,
        phase,
        ..old
    };
    (s.commit(old, next) && s.verified_journal() == Some(next)).then_some(next)
}

#[cfg(not(feature = "f1-local"))]
fn fallback(s: &mut impl Store, j: Journal) -> Decision {
    if !s.verified(j.working) {
        return Decision::Hold;
    }
    if j.phase != Phase::Refused && advance(s, j, j.working, Phase::Refused).is_none() {
        return Decision::Hold;
    }
    if s.selection() != Selection::Working
        && (!s.select(Selection::Working) || s.selection() != Selection::Working)
    {
        return Decision::Hold;
    }
    Decision::Boot {
        image: j.working,
        updates_allowed: false,
    }
}

/// A trial decision is valid only in this uninterrupted invocation.
/// The adapter must never persist the decision itself as permission to boot.
#[cfg(not(feature = "f1-local"))]
pub fn decide(s: &mut impl Store) -> Decision {
    use Decision::*;
    use Phase::*;
    let Some(j) = s.verified_journal() else {
        return Hold;
    };
    let w = j.working;
    match j.phase {
        Accepted => {
            if !s.verified(w) {
                return Hold;
            }
            Boot {
                image: w,
                updates_allowed: j.phase == Accepted && s.selection() == Selection::Working,
            }
        }
        Refused | Writing(_) => fallback(s, j),
        Ready(c)
            if c.slot != w.slot
                && s.verified(w)
                && s.verified(c)
                && s.selection() == Selection::New(j.operation, c.slot) =>
        {
            if advance(s, j, w, TrialSpent(c)).is_none() {
                return Hold;
            }
            let pending = Selection::Pending(j.operation, c.slot);
            if !s.select(pending) || s.selection() != pending || !s.verified(c) {
                return Hold;
            }
            Trial {
                image: c,
                operation: j.operation,
            }
        }
        TrialSpent(c)
            if c.slot != w.slot
                && s.verified(c)
                && s.selection() == Selection::Valid(j.operation, c.slot) =>
        {
            if advance(s, j, c, Accepted).is_none() {
                return Hold;
            }
            Boot {
                image: c,
                updates_allowed: false,
            }
        }
        Ready(_) | TrialSpent(_) => fallback(s, j),
    }
}

#[path = "upload.rs"]
pub mod upload;

#[path = "update_log.rs"]
pub mod log;

#[path = "otadata.rs"]
pub mod otadata;
