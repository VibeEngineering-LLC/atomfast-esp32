use atomfast_gateway::update::{log::*, *};
const W: Image = Image {
    slot: Slot::Zero,
    sha256: [3; 32],
};
const C: Image = Image {
    slot: Slot::One,
    sha256: [7; 32],
};
#[derive(Clone)]
struct Memory {
    bytes: Vec<u8>,
    writes: Vec<(u32, usize)>,
    cut: Option<(usize, usize)>,
    bad_read: bool,
}
impl Memory {
    fn empty() -> Self {
        Self {
            bytes: vec![255; 12288],
            writes: vec![],
            cut: None,
            bad_read: false,
        }
    }
    fn init() -> Self {
        let mut m = Self::empty();
        assert!(initialize(&mut m, W));
        m.writes.clear();
        m
    }
    fn change(&mut self, a: u32, data: &[u8], erase: bool) -> bool {
        let i = (a - 0x23000) as usize;
        self.writes.push((a, data.len()));
        let fault = self.cut.filter(|x| x.0 == self.writes.len());
        let n = fault.map_or(data.len(), |x| x.1.min(data.len()));
        for (dst, v) in self.bytes[i..i + n].iter_mut().zip(data) {
            if !erase {
                assert_eq!(*dst, 255)
            }
            *dst = *v;
        }
        fault.is_none()
    }
}
impl Pages for Memory {
    fn read(&self, a: u32, b: &mut [u8]) -> bool {
        let i = (a - 0x23000) as usize;
        b.copy_from_slice(&self.bytes[i..i + b.len()]);
        !self.bad_read
    }
    fn erase_sector(&mut self, a: u32) -> bool {
        assert_eq!(a % 4096, 0);
        self.change(a, &[255; 4096], true)
    }
    fn program(&mut self, a: u32, b: &[u8]) -> bool {
        self.change(a, b, false)
    }
}
fn next(j: Journal, phase: Phase) -> Journal {
    Journal {
        generation: j.generation + 1,
        operation: j.operation + u64::from(matches!(phase, Phase::Writing(_))),
        working: if phase == Phase::Accepted {
            C
        } else {
            j.working
        },
        phase,
    }
}
fn step(m: &mut Memory, phase: Phase) -> Journal {
    let old = load(m).unwrap();
    let n = next(old, phase);
    assert!(commit(m, old, n));
    assert_eq!(load(m), Some(n));
    n
}
#[test]
fn no_creation_on_boot_or_inconsistent_predecessor() {
    let mut m = Memory::empty();
    assert_eq!(load(&m), None);
    assert!(m.writes.is_empty());
    m.bad_read = true;
    assert!(!initialize(&mut m, W));
    assert!(m.writes.is_empty());
    let mut m = Memory::init();
    let a = load(&m).unwrap();
    assert!(!initialize(&mut m, W));
    for phase in [
        Phase::Writing(W),
        Phase::Ready(C),
        Phase::Accepted,
        Phase::TrialSpent(C),
        Phase::Refused,
    ] {
        assert!(!commit(&mut m, a, next(a, phase)))
    }
    assert!(m.writes.is_empty());
    let b = step(&mut m, Phase::Writing(C));
    let other = Image {
        sha256: [8; 32],
        ..C
    };
    assert!(!commit(&mut m, a, b));
    assert!(!commit(&mut m, b, next(b, Phase::Ready(other))));
    assert_eq!(load(&m), Some(b));
}
#[test]
fn rotates_without_erasing_previous_and_never_reuses_operation() {
    let mut m = Memory::init();
    for (i, phase) in [
        Phase::Writing(C),
        Phase::Ready(C),
        Phase::TrialSpent(C),
        Phase::Accepted,
        Phase::Writing(W),
        Phase::Refused,
    ]
    .into_iter()
    .enumerate()
    {
        m.writes.clear();
        step(&mut m, phase);
        let addr = 0x23000 + 4096 * ((i + 1) % 3) as u32;
        assert_eq!(m.writes, [(addr, 4096), (addr, 128), (addr + 128, 16)]);
    }
    let f = load(&m).unwrap();
    let mut b = next(f, Phase::Writing(W));
    b.operation = f.operation;
    assert!(!commit(&mut m, f, b));
    step(&mut m, Phase::Writing(W));
}
#[test]
fn ambiguous_or_damaged_history_stops_boot() {
    let mut m = Memory::init();
    step(&mut m, Phase::Writing(C));
    step(&mut m, Phase::Ready(C));
    for base in [0, 4096, 8192] {
        for i in (0..144).chain([145, 4095]) {
            m.bytes[base + i] ^= 1;
            assert_eq!(load(&m), None, "page {base} byte {i}");
            m.bytes[base + i] ^= 1;
        }
    }
    let mut other = m.clone();
    other.bytes.copy_within(4096..8192, 8192);
    assert_eq!(load(&other), None);
    other = m.clone();
    other.bytes[4096..8192].fill(255);
    assert_eq!(load(&other), None);
    other = m.clone();
    other.bad_read = true;
    assert_eq!(load(&other), None);
}
#[test]
fn power_cut_never_publishes_partial_trial() {
    let mut m = Memory::init();
    step(&mut m, Phase::Writing(C));
    let r = step(&mut m, Phase::Ready(C));
    let t = next(r, Phase::TrialSpent(C));
    for (write, size) in [(1, 4096), (2, 128), (3, 16)] {
        for n in 0..=size {
            let mut copy = m.clone();
            copy.writes.clear();
            copy.cut = Some((write, n));
            assert!(!commit(&mut copy, r, t));
            let found = load(&copy);
            if write == 3 && n == 16 {
                assert_eq!(found, Some(t))
            } else {
                assert!(found.is_none() || found == Some(r));
                if write == 3 {
                    assert_eq!(found, None)
                }
            }
            assert_eq!(&copy.bytes[4096..], &m.bytes[4096..]);
        }
    }
}

#[cfg(not(feature = "f1-local"))]
mod m1 {
use super::*;
struct Device {
    selected: Selection,
    fail: bool,
}
impl Platform for Device {
    fn selection(&self) -> Selection {
        self.selected
    }
    fn verified(&self, i: Image) -> bool {
        i == C || i == W
    }
    fn select(&mut self, s: Selection) -> bool {
        if self.fail {
            return false;
        }
        self.selected = s;
        true
    }
}
#[test]
fn upload_to_boot_spends_trial_before_selection_and_requires_current_valid() {
    for fail in [false, true] {
        let mut m = Memory::init();
        let a = load(&m).unwrap();
        let proposal = upload::Proposal {
            session: upload::Session {
                boot: 5,
                client: 4,
                operation: 31,
            },
            working: W.slot,
            candidate: C,
            bytes: 69632,
        };
        let mut device = Device {
            selected: Selection::Unknown,
            fail: false,
        };
        assert!(start(&mut m, &device, a, &proposal).is_none());
        assert!(m.writes.is_empty());
        device.selected = Selection::Working;
        for mode in 0..4 {
            let mut copy = m.clone();
            let permit = start(&mut copy, &device, a, &proposal).unwrap();
            let mut stale = proposal;
            match mode {
                0 => stale.session.boot += 1,
                1 => stale.session.client += 1,
                2 => stale.bytes += 65536,
                _ => stale.candidate.sha256[0] ^= 1,
            }
            assert!(!ready(&mut copy, &device, permit, &stale));
            assert_eq!(
                boot(&mut copy, &mut device),
                Decision::Boot {
                    image: W,
                    updates_allowed: false
                }
            );
            assert_eq!(load(&copy).unwrap().phase, Phase::Refused);
        }
        let permit = start(&mut m, &device, a, &proposal).unwrap();
        assert!(ready(&mut m, &device, permit, &proposal));
        device.selected = Selection::New(31, C.slot);
        device.fail = fail;
        assert_eq!(
            boot(&mut m, &mut device),
            if fail {
                Decision::Hold
            } else {
                Decision::Trial {
                    image: C,
                    operation: 31,
                }
            }
        );
        assert_eq!(load(&m).unwrap().phase, Phase::TrialSpent(C));
        device.fail = false;
        if !fail {
            let mut accepted = m.clone();
            let mut valid = Device {
                selected: Selection::Valid(31, C.slot),
                fail: false,
            };
            assert_eq!(
                boot(&mut accepted, &mut valid),
                Decision::Boot {
                    image: C,
                    updates_allowed: false
                }
            );
            assert_eq!(load(&accepted).unwrap().working, C);
            assert_eq!(load(&accepted).unwrap().phase, Phase::Accepted);
        }
        assert_eq!(
            boot(&mut m, &mut device),
            Decision::Boot {
                image: W,
                updates_allowed: false
            }
        );
        assert_eq!(load(&m).unwrap().phase, Phase::Refused);
        assert_eq!(device.selected, Selection::Working);
        let refused = load(&m).unwrap();
        assert!(start(&mut m, &device, refused, &proposal).is_none());
    }
}

use atomfast_gateway::update::otadata::{self, Entry, Pair};
#[derive(Clone)]
struct Sdk {
    rows: Pair,
    writes: usize,
    cut: Option<usize>,
    sdk_cut: Option<usize>,
    calls: usize,
}
impl otadata::Device for Sdk {
    fn entries(&self) -> Option<Pair> {
        Some(self.rows)
    }
    fn verified(&self, i: Image) -> bool {
        i == W || i == C
    }
    fn replace(&mut self, index: usize, row: Entry) -> bool {
        self.writes += 1;
        let len = self.cut.unwrap_or(32);
        self.rows[index] = [255; 32];
        self.rows[index][..len].copy_from_slice(&row[..len]);
        self.cut.is_none()
    }
}
impl otadata::TrialDevice for Sdk {
    fn mark_valid(&mut self) -> bool {
        self.calls += 1;
        let active = usize::from(
            u32::from_le_bytes(self.rows[1][..4].try_into().unwrap())
                > u32::from_le_bytes(self.rows[0][..4].try_into().unwrap()),
        );
        let mut b = self.rows[active];
        assert_eq!(b[24], 1);
        b[24] = 2;
        let n = self.sdk_cut.unwrap_or(32);
        self.rows[active] = [255; 32];
        self.rows[active][..n].copy_from_slice(&b[..n]);
        self.sdk_cut.is_none()
    }
}
fn prepared(w: Image, c: Image) -> (Memory, Sdk) {
    let mut m = Memory::empty();
    assert!(initialize(&mut m, w));
    let mut sdk = Sdk {
        rows: [otadata::initial(w), [255; 32]],
        sdk_cut: None,
        calls: 0,
        writes: 0,
        cut: None,
    };
    assert_eq!(
        otadata::boot(&mut m, &mut sdk),
        Decision::Boot {
            image: w,
            updates_allowed: true
        }
    );
    step(&mut m, Phase::Writing(c));
    step(&mut m, Phase::Ready(c));
    assert!(otadata::choose_new(&m, &mut sdk));
    (m, sdk)
}
#[test]
fn sdk_vectors_and_two_resets_after_every_pending_cut() {
    for (w, c) in [(W, C), (C, W)] {
        let (m, sdk) = prepared(w, c);
        let crc = |e: Entry| u32::from_le_bytes(e[28..].try_into().unwrap());
        assert_eq!(
            (crc(sdk.rows[0]), crc(sdk.rows[1])),
            if w == W {
                (0x4743989a, 0x55f63774)
            } else {
                (0x55f63774, 0xed4a5011)
            }
        );
        for cut in 0..=32 {
            let (mut p, mut d) = (m.clone(), sdk.clone());
            d.cut = Some(cut);
            assert_eq!(otadata::boot(&mut p, &mut d), Decision::Hold);
            assert_eq!(load(&p).unwrap().phase, Phase::TrialSpent(c));
            d.cut = None;
            for _ in 0..2 {
                assert!(
                    matches!(otadata::boot(&mut p,&mut d),Decision::Boot{image,..} if image==w)
                );
                assert_eq!(load(&p).unwrap().phase, Phase::Refused);
            }
        }
    }
}
#[test]
fn only_current_pair_can_authorize_trial_and_acceptance() {
    for (w, c) in [(W, C), (C, W)] {
        let (mut m, mut sdk) = prepared(w, c);
        let original = sdk.rows;
        sdk.rows.swap(0, 1);
        assert_eq!(
            otadata::boot(&mut m, &mut sdk),
            Decision::Trial {
                image: c,
                operation: 1
            }
        );
        assert_eq!(sdk.rows[0][24], 1);
        let pending = sdk.clone();
        assert!(!otadata::confirm_trial(&mut m, &mut sdk, w, 1));
        assert!(!otadata::confirm_trial(&mut m, &mut sdk, c, 2));
        assert_eq!(sdk.rows, pending.rows);
        assert!(otadata::confirm_trial(&mut m, &mut sdk, c, 1));
        assert_eq!(sdk.rows[0][24], 2);
        assert_eq!(load(&m).unwrap().working, c);
        assert_eq!(
            otadata::boot(&mut m, &mut sdk),
            Decision::Boot {
                image: c,
                updates_allowed: true
            }
        );
        let old_valid = sdk.rows[0];
        for _ in 0..2 {
            step(&mut m, Phase::Writing(w));
            step(&mut m, Phase::Refused);
        }
        step(&mut m, Phase::Writing(w));
        step(&mut m, Phase::Ready(w));
        assert!(otadata::choose_new(&m, &mut sdk));
        assert!(matches!(
            otadata::boot(&mut m, &mut sdk),
            Decision::Trial { .. }
        ));
        sdk.rows = [old_valid, original[0]];
        for _ in 0..2 {
            assert!(matches!(otadata::boot(&mut m,&mut sdk),Decision::Boot{image,..} if image==c));
        }
    }
}
#[test]
fn damaged_copy_or_tie_never_authorizes_candidate() {
    let (m, sdk) = prepared(W, C);
    for i in 0..2 {
        for bit in 0..256 {
            let (mut p, mut d) = (m.clone(), sdk.clone());
            d.rows[i][bit / 8] ^= 1 << (bit % 8);
            for _ in 0..2 {
                let got = otadata::boot(&mut p, &mut d);
                assert!(
                    got == Decision::Hold || matches!(got,Decision::Boot{image,..} if image==W)
                );
            }
        }
    }
    for rows in [[sdk.rows[1]; 2], [[255; 32]; 2]] {
        let (mut p, mut d) = (m.clone(), sdk.clone());
        d.rows = rows;
        assert_eq!(otadata::boot(&mut p, &mut d), Decision::Hold);
    }
}

#[test]
fn stale_working_marker_cannot_enable_another_update() {
    let (mut m, mut sdk) = prepared(W, C);
    assert!(matches!(
        otadata::boot(&mut m, &mut sdk),
        Decision::Trial { .. }
    ));
    assert!(otadata::confirm_trial(&mut m, &mut sdk, C, 1));
    sdk.rows = [otadata::initial(C), [255; 32]];
    assert_eq!(
        otadata::boot(&mut m, &mut sdk),
        Decision::Boot {
            image: C,
            updates_allowed: false
        }
    );
}
#[test]
fn interrupted_new_and_valid_resolve_from_readback_only() {
    for (w, c) in [(W, C), (C, W)] {
        for cut in 0..=32 {
            let (mut p, mut sdk) = prepared(w, c);
            sdk.rows[1] = [255; 32];
            sdk.cut = Some(cut);
            assert!(!otadata::choose_new(&p, &mut sdk));
            sdk.cut = None;
            let mut count = 0;
            for _ in 0..2 {
                match otadata::boot(&mut p, &mut sdk) {
                    Decision::Trial {
                        image,
                        operation: 1,
                    } => {
                        assert_eq!(image, c);
                        count += 1
                    }
                    Decision::Boot { image, .. } => assert_eq!(image, w),
                    other => panic!("{other:?}"),
                }
            }
            assert_eq!(count, usize::from(cut == 32));
            let (mut p, mut sdk) = prepared(w, c);
            assert!(matches!(
                otadata::boot(&mut p, &mut sdk),
                Decision::Trial { .. }
            ));
            sdk.sdk_cut = Some(cut);
            assert!(!otadata::confirm_trial(&mut p, &mut sdk, c, 1));
            assert_eq!(sdk.calls, 1);
            sdk.sdk_cut = None;
            assert_eq!(load(&p).unwrap().phase, Phase::TrialSpent(c));
            let expected = if cut == 32 { c } else { w };
            for _ in 0..2 {
                assert!(
                    matches!(otadata::boot(&mut p,&mut sdk),Decision::Boot{image,..} if image==expected)
                );
            }
        }
    }
}
#[test]
fn sdk_state_change_alone_is_not_acceptance() {
    let (mut m, mut sdk) = prepared(W, C);
    assert!(matches!(
        otadata::boot(&mut m, &mut sdk),
        Decision::Trial { .. }
    ));
    sdk.rows[1][24] = 2;
    for _ in 0..2 {
        assert!(matches!(otadata::boot(&mut m,&mut sdk),Decision::Boot{image,..} if image==W));
    }
}

#[test]
fn preparation_alone_does_not_confirm_even_after_full_write() {
    for cut in 0..=32 {
        let (mut m, mut sdk) = prepared(W, C);
        assert!(matches!(
            otadata::boot(&mut m, &mut sdk),
            Decision::Trial { .. }
        ));
        sdk.cut = Some(cut);
        assert!(!otadata::confirm_trial(&mut m, &mut sdk, C, 1));
        assert_eq!(sdk.calls, 0);
        sdk.cut = None;
        for _ in 0..2 {
            assert!(matches!(otadata::boot(&mut m,&mut sdk),Decision::Boot{image,..} if image==W));
        }
    }
}

#[test]
fn final_trial_failure_consumes_only_that_trial() {
    for (w, c) in [(W, C), (C, W)] {
        let (mut m, mut sdk) = prepared(w, c);
        assert_eq!(
            otadata::after_trial_failure(&mut m, &mut sdk, c, 1),
            Decision::Hold
        );
        assert_eq!(
            otadata::boot(&mut m, &mut sdk),
            Decision::Trial {
                image: c,
                operation: 1
            }
        );
        for (wrong, id) in [
            (w, 1),
            (c, 2),
            (
                Image {
                    sha256: [18; 32],
                    ..c
                },
                1,
            ),
        ] {
            assert_eq!(
                otadata::after_trial_failure(&mut m, &mut sdk, wrong, id),
                Decision::Hold
            );
            assert_eq!(load(&m).unwrap().phase, Phase::TrialSpent(c));
        }
        for fail in 1..=3 {
            let mut cut = m.clone();
            cut.writes.clear();
            cut.cut = Some((fail, 0));
            let mut d = sdk.clone();
            assert_eq!(
                otadata::after_trial_failure(&mut cut, &mut d, c, 1),
                Decision::Hold
            );
            assert_eq!(d.rows, sdk.rows);
        }
        let mut cut = m.clone();
        let mut d = sdk.clone();
        d.cut = Some(0);
        assert_eq!(
            otadata::after_trial_failure(&mut cut, &mut d, c, 1),
            Decision::Hold
        );
        assert_eq!(load(&cut).unwrap().phase, Phase::Refused);
        d.cut = None;
        for _ in 0..2 {
            assert!(matches!(otadata::boot(&mut cut,&mut d),Decision::Boot{image,..} if image==w));
        }
        assert_eq!(
            otadata::after_trial_failure(&mut m, &mut sdk, c, 1),
            Decision::Boot {
                image: w,
                updates_allowed: false
            }
        );
        assert_eq!(load(&m).unwrap().phase, Phase::Refused);
        assert_eq!(
            otadata::after_trial_failure(&mut m, &mut sdk, c, 1),
            Decision::Hold
        );
    }
}

}
