//! S1 sectors [35,38), shared on-disk contract for G/update and boot.
//! A damaged record (including an unproven tail) requires service. Never
//! rebuild a journal from the partition selector or the currently running app.
use super::{upload::PROFILE, Image, Journal, Phase, Slot};
use atomfast_core::batch::crc32c;

pub const BASE: u32 = 35 * 4096;
pub const END: u32 = 38 * 4096;
const SEAL: [u8; 16] = *b"M1UPDATE-COMMIT!";
const ERASED: [u8; 128] = [255; 128];
/// Exclusive access to the three raw sectors after verifying the S1 layout.
/// Read must fill the whole buffer or return false, including corrected errors
/// whose integrity the driver cannot establish.
pub trait Pages {
    fn read(&self, address: u32, data: &mut [u8]) -> bool;
    fn erase_sector(&mut self, address: u32) -> bool;
    fn program(&mut self, address: u32, data: &[u8]) -> bool;
}
fn address(g: u64) -> u32 {
    BASE + (((g - 1) % 3) as u32) * 4096
}
fn slot(b: u8) -> Option<Slot> {
    match b {
        0 => Some(Slot::Zero),
        1 => Some(Slot::One),
        _ => None,
    }
}
fn code(s: Slot) -> u8 {
    match s {
        Slot::Zero => 0,
        Slot::One => 1,
    }
}
fn encode(j: Journal) -> Option<[u8; 128]> {
    use Phase::*;
    if j.generation == 0
        || (j.generation == 1 && (j.operation != 0 || j.phase != Accepted))
        || (j.generation > 1 && j.operation == 0)
    {
        return None;
    }
    let (state, c) = match j.phase {
        Accepted => (b'A', None),
        Writing(c) => (b'B', Some(c)),
        Ready(c) => (b'R', Some(c)),
        TrialSpent(c) => (b'T', Some(c)),
        Refused => (b'F', None),
    };
    let mut b = [0; 128];
    b[..8].copy_from_slice(b"M1UJ01S1");
    b[8..8 + PROFILE.len()].copy_from_slice(PROFILE.as_bytes());
    b[40..48].copy_from_slice(&j.generation.to_le_bytes());
    b[48..56].copy_from_slice(&j.operation.to_le_bytes());
    b[56] = state;
    b[57] = code(j.working.slot);
    b[58] = 255;
    b[60..92].copy_from_slice(&j.working.sha256);
    if let Some(c) = c {
        if c.slot == j.working.slot {
            return None;
        }
        b[58] = code(c.slot);
        b[92..124].copy_from_slice(&c.sha256);
    }
    let crc = crc32c(&b[..124]);
    b[124..].copy_from_slice(&crc.to_le_bytes());
    Some(b)
}
fn decode(b: &[u8; 128]) -> Option<Journal> {
    use Phase::*;
    let c = || {
        Some(Image {
            slot: slot(b[58])?,
            sha256: b[92..124].try_into().ok()?,
        })
    };
    let j = Journal {
        generation: u64::from_le_bytes(b[40..48].try_into().ok()?),
        operation: u64::from_le_bytes(b[48..56].try_into().ok()?),
        working: Image {
            slot: slot(b[57])?,
            sha256: b[60..92].try_into().ok()?,
        },
        phase: match b[56] {
            b'A' => Accepted,
            b'B' => Writing(c()?),
            b'R' => Ready(c()?),
            b'T' => TrialSpent(c()?),
            b'F' => Refused,
            _ => return None,
        },
    };
    (encode(j)? == *b).then_some(j)
}
#[cfg(all(test, feature = "f1"))]
#[test]
fn f1_only_accepts_the_exact_working_profile() {
    let record = encode(Journal {
        generation: 1,
        operation: 0,
        phase: Phase::Accepted,
        working: Image {
            slot: Slot::Zero,
            sha256: [1; 32],
        },
    })
    .unwrap();
    assert_eq!(&record[8..20], b"af-f1-s1-n32");
    assert_eq!(record[20..40], [0; 20]);
    assert!(decode(&record).is_some());
    for foreign in [
        "af-m1-s1-n32",
        "af-f1-install",
        "af-f1-fixture",
        "af-f1-s1-n32\0x",
    ] {
        let mut bad = record;
        bad[8..8 + foreign.len()].copy_from_slice(foreign.as_bytes());
        let crc = crc32c(&bad[..124]);
        bad[124..].copy_from_slice(&crc.to_le_bytes());
        assert!(decode(&bad).is_none());
    }
}

fn follows(old: Journal, new: Journal) -> bool {
    use Phase::*;
    if old.generation.checked_add(1) != Some(new.generation) {
        return false;
    }
    let same = old.working == new.working;
    if matches!((old.phase, new.phase), (Accepted | Refused, Writing(_))) {
        return same && new.operation > old.operation;
    }
    old.operation == new.operation
        && match (old.phase, new.phase) {
            (Writing(a), Ready(b)) | (Ready(a), TrialSpent(b)) => same && a == b,
            (Writing(_) | Ready(_) | TrialSpent(_), Refused) => same,
            (TrialSpent(c), Accepted) => new.working == c,
            _ => false,
        }
}
fn blank_tail(p: &impl Pages, a: u32, seal: &[u8; 16]) -> bool {
    let mut buf = [0; 128];
    for offset in (128..4096).step_by(128) {
        if !p.read(a + offset, &mut buf) {
            return false;
        }
        if offset == 128 {
            if buf[..16] != *seal {
                return false;
            }
            buf[..16].fill(255);
        }
        if buf != ERASED {
            return false;
        }
    }
    true
}
pub(crate) fn scan(p: &impl Pages) -> Option<Option<Journal>> {
    let mut rows = [None; 3];
    let mut max = 0;
    for (i, row) in rows.iter_mut().enumerate() {
        let a = BASE + i as u32 * 4096;
        let mut b = [0; 128];
        if !p.read(a, &mut b) {
            return None;
        }
        if b == ERASED {
            if !blank_tail(p, a, &[255; 16]) {
                return None;
            }
            continue;
        }
        let j = decode(&b)?;
        if a != address(j.generation) || !blank_tail(p, a, &SEAL) {
            return None;
        }
        max = max.max(j.generation);
        *row = Some(j);
    }
    if max == 0 {
        return Some(None);
    }
    let at = |g: u64| rows[((g - 1) % 3) as usize];
    let latest = at(max)?;
    if max > 1 {
        let prev = at(max - 1)?;
        if !follows(prev, latest) {
            return None;
        }
        // The oldest sector may be erased in preparation for the next record.
        if max > 2 {
            if let Some(first) = at(max - 2) {
                if !follows(first, prev) {
                    return None;
                }
            }
        }
    }
    Some(Some(latest))
}
pub fn load(p: &impl Pages) -> Option<Journal> {
    scan(p).flatten()
}
#[cfg(any(
    not(feature = "f1"),
    not(any(target_os = "espidf", target_os = "none"))
))]
fn publish(p: &mut impl Pages, j: Journal) -> bool {
    let Some(b) = encode(j) else { return false };
    let a = address(j.generation);
    let mut check = [0; 128];
    p.erase_sector(a)
        && p.read(a, &mut check)
        && check == ERASED
        && blank_tail(p, a, &[255; 16])
        && p.program(a, &b)
        && p.read(a, &mut check)
        && check == b
        && blank_tail(p, a, &[255; 16])
        && p.program(a + 128, &SEAL)
        && load(p) == Some(j)
}
/// Trusted initial installation only, after independent verification of W.
/// Not invoked from recovery or normal boot.
#[cfg(any(
    not(feature = "f1"),
    not(any(target_os = "espidf", target_os = "none"))
))]
pub fn initialize(p: &mut impl Pages, working: Image) -> bool {
    scan(p) == Some(None)
        && publish(
            p,
            Journal {
                generation: 1,
                operation: 0,
                working,
                phase: Phase::Accepted,
            },
        )
}
#[cfg(any(
    not(feature = "f1-local"),
    not(any(target_os = "espidf", target_os = "none"))
))]
pub fn commit(p: &mut impl Pages, old: Journal, new: Journal) -> bool {
    follows(old, new) && load(p) == Some(old) && publish(p, new)
}

#[cfg(not(feature = "f1-local"))]
use super::{upload::Proposal, Decision, Selection, Store};
/// Adapter supplies the unique current SDK selection and a full image
/// verification, never just a historical VALID marker or a digest match.
#[cfg(not(feature = "f1-local"))]
pub trait Platform {
    fn selection(&self) -> Selection;
    fn verified(&self, image: Image) -> bool;
    fn select(&mut self, value: Selection) -> bool;
}
#[cfg(not(feature = "f1-local"))]
struct Bound<'a, P, D>(&'a mut P, &'a mut D);
#[cfg(not(feature = "f1-local"))]
impl<P: Pages, D: Platform> Store for Bound<'_, P, D> {
    fn verified_journal(&self) -> Option<Journal> {
        load(self.0)
    }
    fn selection(&self) -> Selection {
        self.1.selection()
    }
    fn verified(&self, i: Image) -> bool {
        self.1.verified(i)
    }
    fn commit(&mut self, previous: Journal, next: Journal) -> bool {
        commit(self.0, previous, next)
    }
    fn select(&mut self, value: Selection) -> bool {
        self.1.select(value)
    }
}
/// This decision belongs to this boot invocation only.
#[cfg(not(feature = "f1-local"))]
pub fn boot(p: &mut impl Pages, d: &mut impl Platform) -> Decision {
    super::decide(&mut Bound(p, d))
}
/// Called by publish_started after one-shot consent. Bind the proposed
/// candidate to the confirmed working generation before erasing anything.
#[cfg(not(feature = "f1-local"))]
pub fn start(
    p: &mut impl Pages,
    d: &impl Platform,
    old: Journal,
    proposal: &Proposal,
) -> Option<Started> {
    let written = Journal {
        generation: old.generation.checked_add(1)?,
        operation: proposal.session.operation,
        working: old.working,
        phase: Phase::Writing(proposal.candidate),
    };
    (old.working.slot == proposal.working
        && d.selection() == Selection::Working
        && d.verified(old.working)
        && commit(p, old, written))
    .then_some(Started {
        written,
        proposal: *proposal,
    })
}
/// Volatile and non-cloneable. No reconstruction from the journal on boot.
#[cfg(not(feature = "f1-local"))]
#[must_use]
pub struct Started {
    written: Journal,
    proposal: Proposal,
}
/// Called by publish_ready only after the complete second pass and readback.
#[cfg(not(feature = "f1-local"))]
pub fn ready(p: &mut impl Pages, d: &impl Platform, started: Started, proposal: &Proposal) -> bool {
    if started.proposal != *proposal {
        return false;
    }
    let old = started.written;
    let Some(generation) = old.generation.checked_add(1) else {
        return false;
    };
    old.operation == proposal.session.operation
        && old.working.slot == proposal.working
        && old.phase == Phase::Writing(proposal.candidate)
        && d.selection() == Selection::Working
        && d.verified(old.working)
        && d.verified(proposal.candidate)
        && commit(
            p,
            old,
            Journal {
                generation,
                phase: Phase::Ready(proposal.candidate),
                ..old
            },
        )
}

#[cfg(not(feature = "f1-local"))]
pub(super) fn refuse(p: &mut impl Pages, d: &mut impl Platform, j: Journal) -> Decision {
    super::fallback(&mut Bound(p, d), j)
}
