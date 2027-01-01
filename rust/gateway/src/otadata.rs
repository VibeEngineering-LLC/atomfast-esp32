//! ESP-IDF 5.5.7, esp_flash_partitions.h and bootloader_common_loader.c.
//! SDK CRC covers only ota_seq. M1 also binds the 20-byte seq_label to
//! the operation, image and state. An SDK-only rewrite preserving an old
//! label is not an M1 confirmation. No target writer is enabled here.
#[cfg(not(feature = "f1-local"))]
use super::{
    log::{self, Pages, Platform},
    Decision,
};
use super::{Image, Journal, Phase, Selection, Slot};
use atomfast_core::batch::crc32c;
pub type Entry = [u8; 32];
pub type Pair = [Entry; 2];
const EMPTY: Entry = [255; 32];
const NEW: u32 = 0;
const PENDING: u32 = 1;
const VALID: u32 = 2;
/// Sole owner of SDK selection sectors. Check S1 and the erased tail
/// when reading. Replace one sector, preserving its peer. EMPTY means
/// erase only. Do not retry on uncertain completion.
#[cfg(not(feature = "f1-local"))]
pub trait Device {
    fn entries(&self) -> Option<Pair>;
    fn verified(&self, image: Image) -> bool;
    fn replace(&mut self, index: usize, entry: Entry) -> bool;
}
fn sdk_crc(seq: u32) -> u32 {
    // esp_rom_crc32_le(UINT32_MAX, &seq, 4), little endian.
    let mut crc = seq;
    for _ in 0..32 {
        crc = (crc >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(crc & 1))
    }
    !crc
}
fn seq(b: &Entry) -> u32 {
    u32::from_le_bytes(b[..4].try_into().unwrap())
}
fn operation(b: &Entry) -> u64 {
    u64::from_le_bytes(b[8..16].try_into().unwrap())
}
fn state(b: &Entry) -> u32 {
    u32::from_le_bytes(b[24..28].try_into().unwrap())
}
fn slot(n: u32) -> Slot {
    if n & 1 == 1 {
        Slot::Zero
    } else {
        Slot::One
    }
}
fn make(n: u32, id: u64, image: Image, status: u32) -> Entry {
    let mut b = [0; 32];
    b[..4].copy_from_slice(&n.to_le_bytes());
    b[4..8].copy_from_slice(b"M1S1");
    b[8..16].copy_from_slice(&id.to_le_bytes());
    b[16..20].copy_from_slice(&crc32c(&image.sha256).to_le_bytes());
    b[24..28].copy_from_slice(&status.to_le_bytes());
    let sum = crc32c(&b[..28]);
    b[20..24].copy_from_slice(&sum.to_le_bytes());
    b[28..].copy_from_slice(&sdk_crc(n).to_le_bytes());
    b
}
/// Trusted initial provisioning only.
pub fn initial(w: Image) -> Entry {
    make(if w.slot == Slot::Zero { 1 } else { 2 }, 0, w, VALID)
}
fn intact(b: &Entry) -> bool {
    let mut check = *b;
    check[20..24].fill(0);
    !matches!(seq(b), 0 | u32::MAX)
        && &b[4..8] == b"M1S1"
        && b[28..] == sdk_crc(seq(b)).to_le_bytes()
        && b[20..24] == crc32c(&check[..28]).to_le_bytes()
}
fn working(j: Journal, pair: &Pair) -> Option<usize> {
    let mut found = None;
    for (i, b) in pair.iter().enumerate() {
        if intact(b)
            && slot(seq(b)) == j.working.slot
            && operation(b) <= j.operation
            && *b == make(seq(b), operation(b), j.working, VALID)
        {
            if found.is_some() {
                return None;
            }
            found = Some(i)
        }
    }
    found
}
/// F1 has no trial, recovery or implicit alternative slot. The caller has
/// already validated the complete journal and erased selector tails.
#[cfg(feature = "f1-local")]
pub fn accepted(j: Journal, pair: &Pair) -> Option<Image> {
    (j.phase == Phase::Accepted
        && j.generation != 0
        && (j.generation == 1) == (j.operation == 0)
        && ![[0; 32], [255; 32]].contains(&j.working.sha256)
        && (j.operation != 0
            || (j.working.slot == Slot::Zero && *pair == [initial(j.working), EMPTY]))
        && inspect(j, pair) == Selection::Working)
        .then_some(j.working)
}
pub(crate) fn inspect(j: Journal, pair: &Pair) -> Selection {
    let Some(i) = working(j, pair) else {
        return Selection::Unknown;
    };
    // In A the working image belongs to this exact completed operation.
    // During an update W is necessarily from an earlier operation.
    if j.phase == Phase::Accepted && operation(&pair[i]) != j.operation {
        return Selection::Unknown;
    }
    let w = &pair[i];
    let c = &pair[1 - i];
    if c == &EMPTY {
        return Selection::Working;
    }
    if !intact(c) || slot(seq(c)) == j.working.slot {
        return Selection::Unknown;
    }
    if seq(c) < seq(w) && state(c) == VALID && operation(c) < operation(w) {
        return Selection::Working;
    }
    let candidate = match j.phase {
        Phase::Ready(v) | Phase::TrialSpent(v) => v,
        _ => return Selection::Unknown,
    };
    if seq(w).checked_add(1) != Some(seq(c))
        || operation(w) >= j.operation
        || slot(seq(c)) != candidate.slot
        || *c != make(seq(c), j.operation, candidate, state(c))
    {
        return Selection::Unknown;
    }
    match state(c) {
        NEW => Selection::New(j.operation, candidate.slot),
        PENDING => Selection::Pending(j.operation, candidate.slot),
        VALID => Selection::Valid(j.operation, candidate.slot),
        3 => Selection::Invalid,
        4 => Selection::Aborted,
        _ => Selection::Unknown,
    }
}
#[cfg(not(feature = "f1-local"))]
fn change(d: &mut impl Device, mut pair: Pair, index: usize, entry: Entry) -> bool {
    pair[index] = entry;
    d.replace(index, entry) && d.entries() == Some(pair)
}
/// Call only after R has been committed and read back.
#[cfg(not(feature = "f1-local"))]
pub fn choose_new(p: &impl Pages, d: &mut impl Device) -> bool {
    let Some(j) = log::load(p) else { return false };
    let Phase::Ready(c) = j.phase else {
        return false;
    };
    let Some(pair) = d.entries() else {
        return false;
    };
    let Some(i) = working(j, &pair) else {
        return false;
    };
    let n = seq(&pair[i]) + 1;
    inspect(j, &pair) == Selection::Working
        && n != u32::MAX
        && slot(n) == c.slot
        && operation(&pair[i]) < j.operation
        && d.verified(j.working)
        && d.verified(c)
        && change(d, pair, 1 - i, make(n, j.operation, c, NEW))
}
#[cfg(not(feature = "f1-local"))]
struct Adapter<'a, D> {
    journal: Journal,
    device: &'a mut D,
}
#[cfg(not(feature = "f1-local"))]
impl<D: Device> Platform for Adapter<'_, D> {
    fn selection(&self) -> Selection {
        self.device
            .entries()
            .map_or(Selection::Unknown, |p| inspect(self.journal, &p))
    }
    fn verified(&self, image: Image) -> bool {
        self.device.verified(image)
    }
    fn select(&mut self, value: Selection) -> bool {
        let j = self.journal;
        let Some(pair) = self.device.entries() else {
            return false;
        };
        let Some(i) = working(j, &pair) else {
            return false;
        };
        let row = match value {
            Selection::Working if self.device.verified(j.working) => EMPTY,
            Selection::Pending(id, s) if inspect(j, &pair) == Selection::New(id, s) => {
                let Phase::Ready(c) = j.phase else {
                    return false;
                };
                make(seq(&pair[1 - i]), id, c, PENDING)
            }
            _ => return false,
        };
        change(self.device, pair, 1 - i, row)
    }
}
#[cfg(not(feature = "f1-local"))]
pub fn boot(p: &mut impl Pages, d: &mut impl Device) -> Decision {
    let Some(journal) = log::load(p) else {
        return Decision::Hold;
    };
    log::boot(p, &mut Adapter { journal, device: d })
}
/// Application only. Use esp_ota_mark_app_valid_cancel_rollback with
/// hardware anti-rollback disabled. No eFuse changes are permitted.
#[cfg(not(feature = "f1-local"))]
pub trait TrialDevice: Device {
    fn mark_valid(&mut self) -> bool;
}
/// Only the trial application after self-test. The trusted adapter must
/// obtain running from the actual executing partition, never a client.
#[cfg(not(feature = "f1-local"))]
pub fn confirm_trial(
    p: &mut impl Pages,
    d: &mut impl TrialDevice,
    running: Image,
    id: u64,
) -> bool {
    let Some(j) = log::load(p) else { return false };
    let Some(generation) = j.generation.checked_add(1) else {
        return false;
    };
    let Some(pair) = d.entries() else {
        return false;
    };
    let Some(i) = working(j, &pair) else {
        return false;
    };
    // ESP-IDF rewrite_ota_seq preserves seq_label. Stage the final label
    // after self-test, keeping the actual SDK state PENDING. This interim
    // combination is NOT valid to M1. A cut before the SDK rewrite falls
    // back to W. The SDK must independently write VALID and we reread both.
    let mut expected = pair;
    expected[1 - i] = make(seq(&pair[1 - i]), id, running, VALID);
    let mut staged = expected[1 - i];
    staged[24..28].copy_from_slice(&PENDING.to_le_bytes());
    j.phase == Phase::TrialSpent(running)
        && j.operation == id
        && inspect(j, &pair) == Selection::Pending(id, running.slot)
        && d.verified(running)
        && change(d, pair, 1 - i, staged)
        && d.mark_valid()
        && d.entries() == Some(expected)
        && log::commit(
            p,
            j,
            Journal {
                generation,
                working: running,
                phase: Phase::Accepted,
                ..j
            },
        )
}

/// A final verification or SDK load failed in this invocation. Never
/// re-enter normal selection here: neither a new trial nor acceptance is
/// permitted after failure. Publish F before restoring the working pointer.
#[cfg(not(feature = "f1-local"))]
pub fn after_trial_failure(
    p: &mut impl Pages,
    d: &mut impl Device,
    failed: Image,
    id: u64,
) -> Decision {
    let Some(j) = log::load(p) else {
        return Decision::Hold;
    };
    if id == 0
        || j.operation != id
        || j.phase != Phase::TrialSpent(failed)
        || j.working.slot == failed.slot
    {
        return Decision::Hold;
    }
    log::refuse(
        p,
        &mut Adapter {
            journal: j,
            device: d,
        },
        j,
    )
}

#[cfg(all(test, feature = "f1-local"))]
#[test]
fn f1_never_substitutes_the_preceding_valid_slot() {
    for slot in [Slot::Zero, Slot::One] {
        let w = Image {
            slot,
            sha256: [9; 32],
        };
        let old = Image {
            slot: if slot == Slot::Zero {
                Slot::One
            } else {
                Slot::Zero
            },
            sha256: [8; 32],
        };
        let n = if slot == Slot::Zero { 3 } else { 2 };
        let j = Journal {
            generation: 5,
            operation: 2,
            working: w,
            phase: Phase::Accepted,
        };
        let pair = [make(n, 2, w, VALID), make(n - 1, 1, old, VALID)];
        assert_eq!(accepted(j, &pair), Some(w));
        for i in 0..64 {
            let mut bad = pair;
            bad[i / 32][i % 32] ^= 1;
            assert_eq!(accepted(j, &bad), None);
        }
        for status in [NEW, PENDING, VALID, 3, 4] {
            assert_eq!(accepted(j, &[pair[0], make(n + 1, 3, old, status)]), None);
        }
        for phase in [
            Phase::Writing(old),
            Phase::Ready(old),
            Phase::TrialSpent(old),
            Phase::Refused,
        ] {
            assert_eq!(accepted(Journal { phase, ..j }, &pair), None);
        }
    }
}
