use atomfast_gateway::f1_service::startup::{self, Start};
use atomfast_gateway::{
    f1_service::*,
    live_s1::Pin,
    update::{
        log, otadata,
        upload::{Authenticated, Error, Proposal, Session, Verifier, BLOCK},
        Decision, Image, Journal, Phase, Slot,
    },
};
use core::cell::Cell;
use sha2::{Digest, Sha256};
use std::{vec, vec::Vec};
#[path="storage_tests.rs"]
mod storage_tests;
type Request = Binding<'static>;

#[test]
fn independent_recovery_is_read_only_and_separately_authorized() {
    use atomfast_gateway::f1_service::recovery::*;
    let current = Case {
        board: [3; 6],
        session: 23,
        volume: [4; 24],
        history: [5; 32],
        settings: [6; 32],
        layout: [7; 32],
        loader: [8; 32],
        archived: Image {
            slot: Slot::Zero,
            sha256: [9; 32],
        },
        bytes: 17 * BLOCK,
    };
    let backup = Archive {
        board: current.board,
        volume: current.volume,
        layout: current.layout,
        loader: current.loader,
        image: current.archived,
        bytes: current.bytes,
        saved_data: [10; 32],
        saved_settings: [11; 32],
    };
    let ok = Assessment::ReviewApplicationOnly;
    for issue in [
        Issue::Unverified,
        Issue::WriteUncertain,
        Issue::Ambiguous,
        Issue::Unbootable,
    ] {
        assert_eq!(
            assess(issue, current, None, Some(backup)),
            Assessment::Service
        );
        assert_eq!(
            assess(issue, current, Some(Approval(current)), None),
            Assessment::Service
        );
        let actual = assess(issue, current, Some(Approval(current)), Some(backup));
        assert_eq!(
            actual,
            if issue == Issue::Unbootable {
                ok
            } else {
                Assessment::Service
            }
        );
    }
    let mut changed = current;
    changed.history[31] ^= 1;
    assert_eq!(
        assess(
            Issue::Unbootable,
            changed,
            Some(Approval(current)),
            Some(backup)
        ),
        Assessment::Service
    );
    for n in 0..8 {
        let mut arch = backup;
        match n {
            0 => arch.board[0] ^= 1,
            1 => arch.volume[0] ^= 1,
            2 => arch.layout[0] ^= 1,
            3 => arch.loader[0] ^= 1,
            4 => arch.image.slot = Slot::One,
            5 => arch.image.sha256[0] ^= 1,
            6 => arch.bytes += 65536,
            _ => arch.saved_data = [0; 32],
        }
        assert_eq!(
            assess(
                Issue::Unbootable,
                current,
                Some(Approval(current)),
                Some(arch)
            ),
            Assessment::Service
        );
    }
}
const MASK: [u32; 12] = [1, 1, 1, 0, 1, 1, 2, 1, 0, 1, 0, 0];
fn data(n: usize) -> [u8; BLOCK] {
    let mut b = [n as u8; BLOCK];
    if n == 0 {
        b[0] = 0xe9;
        b[1] = 1;
        b[28..32].copy_from_slice(&512u32.to_le_bytes());
        b[32..36].copy_from_slice(&0xabcd5432u32.to_le_bytes());
        b[80..92].copy_from_slice(b"af-f1-s1-n32");
        b[288..296].copy_from_slice(b"F1CP\x01\0\0\x01");
        b[296..392].fill(7);
        b[392] = 1;
        b[396] = 12;
        for (i, m) in MASK.iter().enumerate() {
            b[400 + 8 * i] = *m as u8;
            b[404 + 8 * i] = *m as u8;
        }
    }
    b
}
fn request(slot: Slot) -> Request {
    let mut h = Sha256::new();
    for n in 0..17 {
        h.update(data(n));
    }
    let other = if slot == Slot::One {
        Slot::Zero
    } else {
        Slot::One
    };
    let proposal = Proposal {
        session: Session {
            boot: 2,
            client: 7,
            operation: 1,
        },
        working: slot,
        candidate: Image {
            slot: other,
            sha256: h.finalize().into(),
        },
        bytes: BLOCK * 17,
    };
    let journal = Journal {
        generation: 1,
        operation: 0,
        working: Image {
            slot,
            sha256: [2; 32],
        },
        phase: Phase::Accepted,
    };
    Binding {
        pin: Pin {
            selection: proposal,
            selected_at: journal,
            working_bytes: BLOCK * 17,
            loader_bytes: 29664,
        },
        origin: Origin {
            board: &[3; 6],
            file: 7,
        },
        epoch: 1,
    }
}
struct Auth(Request);
impl Verifier for Auth {
    fn feed(&mut self, _: usize, _: &[u8; BLOCK]) -> bool {
        true
    }
    fn authenticate(self, _: Session, _: Slot) -> Option<Authenticated> {
        let mut prefix = [0; 544];
        prefix.copy_from_slice(&data(0)[..544]);
        prefix[296] = 3;
        Some(Authenticated {
            pinned_sha256: self.0.pin.selection.candidate.sha256,
            working: self.0.pin.selected_at.working,
            working_bytes: 17 * BLOCK,
            working_prefix: prefix,
            observed: MASK.map(Some),
            database: Some(false),
            service: Some(false),
            modes: Some(true),
            rollback: Some(true),
        })
    }
}
struct SessionState<'a> {
    b: Request,
    grant: Option<Request>,
    power: &'a Cell<Option<Request>>,
    held: bool,
    consumed: Cell<bool>,
    receipts: Evidence,
    allow_consume: bool,
}
impl<'a> SessionState<'a> {
    fn new(b: Request, power: &'a Cell<Option<Request>>) -> Self {
        let images = [
            b.pin.selected_at.working.sha256,
            b.pin.selection.candidate.sha256,
        ];
        Self {
            b,
            grant: Some(b),
            power,
            held: false,
            consumed: Cell::new(false),
            allow_consume: true,
            receipts: Evidence {
                data: [4; 32],
                settings: [5; 32],
                saved_images: images,
                approved_f1er_images: images,
                scans: images.map(|image| Scan {
                    image,
                    data: [4; 32],
                    settings: [5; 32],
                    observed: MASK.map(Some),
                    full_coverage: true,
                    continued_f1er: true,
                }),
            },
        }
    }
}
impl UsbSession for SessionState<'_> {
    fn current(&self) -> Option<Binding<'_>> {
        Some(self.b)
    }
    fn permission(&self) -> Option<Binding<'_>> {
        self.grant.filter(|_| !self.consumed.get())
    }
    fn external_power(&self) -> Option<Binding<'_>> {
        self.power.get().filter(|_| !self.consumed.get())
    }
    fn reserve(&mut self, b: Binding<'_>) -> bool {
        b == self.b && !core::mem::replace(&mut self.held, true)
    }
    fn exclusive(&self, b: Binding<'_>, _: bool) -> bool {
        self.held && b == self.b
    }
    fn evidence(&self, b: Binding<'_>) -> Option<Evidence> {
        (b == self.b).then_some(self.receipts)
    }
    fn consume_pair(&self, b: Binding<'_>) -> bool {
        self.allow_consume
            && self.permission() == Some(b)
            && self.external_power() == Some(b)
            && !self.consumed.replace(true)
    }
}
#[derive(Clone)]
struct Ring(Vec<u8>);
impl log::Pages for Ring {
    fn read(&self, a: u32, b: &mut [u8]) -> bool {
        b.copy_from_slice(&self.0[(a - log::BASE) as usize..][..b.len()]);
        true
    }
    fn erase_sector(&mut self, a: u32) -> bool {
        self.0[(a - log::BASE) as usize..][..BLOCK].fill(255);
        true
    }
    fn program(&mut self, a: u32, b: &[u8]) -> bool {
        self.0[(a - log::BASE) as usize..][..b.len()].copy_from_slice(b);
        true
    }
}
#[derive(Clone)]
struct Flash {
    slot: Slot,
    pair: otadata::Pair,
    blocks: Vec<[u8; BLOCK]>,
    corrupt: bool,
}
impl otadata::Device for Flash {
    fn entries(&self) -> Option<otadata::Pair> {
        Some(self.pair)
    }
    fn verified(&self, i: Image) -> bool {
        i.slot != self.slot || self.blocks.len() == 17
    }
    fn replace(&mut self, i: usize, row: otadata::Entry) -> bool {
        self.pair[i] = row;
        true
    }
}
impl Slots for Flash {
    fn erase_slot(&mut self, s: Slot) -> bool {
        assert_eq!(s, self.slot);
        self.blocks.clear();
        true
    }
    fn write_block(&mut self, s: Slot, n: usize, b: &[u8; BLOCK]) -> bool {
        assert_eq!(s, self.slot);
        assert_eq!(n, self.blocks.len());
        self.blocks.push(*b);
        true
    }
    fn read_block(&mut self, s: Slot, n: usize, b: &mut [u8; BLOCK]) -> bool {
        assert_eq!(s, self.slot);
        *b = self.blocks[n];
        if self.corrupt && n == 16 {
            b[0] ^= 1;
        }
        true
    }
}
struct Stream<'a>(Request, Option<&'a Cell<Option<Request>>>);
impl Transfer for Stream<'_> {
    fn send(
        &mut self,
        accept: &mut dyn FnMut(Binding<'_>, usize, &[u8]) -> Result<(), Error>,
    ) -> Result<(), Error> {
        if let Some(power) = self.1 {
            power.set(None);
        }
        for n in 0..17 {
            accept(self.0, n, &data(n))?;
        }
        Ok(())
    }
}
#[test]
fn independently_bound_actions_and_snapshot_coverage() {
    let b = request(Slot::Zero);
    for n in 0..9 {
        let mut other = b;
        match n {
            0 => other.origin.board = &[4; 6],
            1 => other.epoch += 1,
            2 => other.origin.file += 1,
            3 => other.pin.selection.session.boot += 1,
            4 => other.pin.selection.session.client += 1,
            5 => other.pin.selection.session.operation += 1,
            6 => other.pin.selection.candidate.slot = Slot::Zero,
            7 => other.pin.selection.candidate.sha256[31] ^= 1,
            _ => {}
        }
        let bad = (n != 8).then_some(other);
        let power = Cell::new(bad);
        let mut owner = SessionState::new(b, &power);
        assert!(Return::select(&mut owner, b).is_err());
        power.set(Some(b));
        owner.grant = bad;
        assert!(Return::select(&mut owner, b).is_err());
        assert!(!owner.held);
    }
    for n in 0..8 {
        let power = Cell::new(Some(b));
        let mut owner = SessionState::new(b, &power);
        let r = &mut owner.receipts;
        match n {
            0 => r.scans[1].continued_f1er = false,
            1 => r.scans[0].full_coverage = false,
            2 => r.saved_images[0] = [0; 32],
            3 => r.approved_f1er_images[1][1] ^= 1,
            4 => r.scans[0].observed[5] = None,
            5 => r.data = [0; 32],
            6 => r.scans[1].settings[4] ^= 1,
            _ => r.scans.iter_mut().for_each(|s| s.observed[10] = Some(1)),
        }
        assert!(Return::select(&mut owner, b).is_err());
    }
}
#[test]
fn power_loss_and_consumption_precede_b_and_readback_precedes_new() {
    for slot in [Slot::Zero, Slot::One] {
        let b = request(slot);
        for mode in 0..4 {
            let power = Cell::new(Some(b));
            let mut owner = SessionState::new(b, &power);
            owner.allow_consume = mode != 2;
            let mut ring = Ring(vec![255; 3 * BLOCK]);
            let w = b.pin.selected_at.working;
            assert!(log::initialize(&mut ring, w));
            let pair = [otadata::initial(w), [255; 32]];
            let mut flash = Flash {
                slot: b.pin.selection.candidate.slot,
                pair,
                blocks: Vec::new(),
                corrupt: mode == 3,
            };
            let mut table = [[0; 32]; 17];
            let mut r = Return::select(&mut owner, b).unwrap();
            r.inspect(&mut table, &mut Stream(b, None), Auth(b))
                .unwrap();
            let result = r.apply(
                &mut ring,
                &mut flash,
                &mut Stream(b, (mode == 1).then_some(&power)),
                Auth(b),
                &mut [0; BLOCK],
            );
            let after = log::load(&ring).unwrap();
            if mode == 0 {
                assert_eq!(result, Ok(Status::SelectedForTrial));
                assert_eq!(after.phase, Phase::Ready(b.pin.selection.candidate));
                assert_eq!(
                    otadata::boot(&mut ring, &mut flash),
                    Decision::Trial {
                        image: b.pin.selection.candidate,
                        operation: 1
                    }
                );
                assert_eq!(
                    log::load(&ring).unwrap().phase,
                    Phase::TrialSpent(b.pin.selection.candidate)
                );
                let trial = log::load(&ring).unwrap();
                exercise_trial(&ring, &flash, trial);
                let c = b.pin.selection.candidate;
                let pc = if c.slot == Slot::Zero {
                    0x40024
                } else {
                    0x540024
                };
                assert_eq!(
                    startup::classify(trial, &flash.pair, c, pc),
                    Some(Start::Trial(1))
                );
                assert_eq!(startup::classify(trial, &flash.pair, c, 0x8000), None);
                assert_eq!(startup::classify(trial, &pair, c, pc), None);
                assert_eq!(startup::classify(trial, &flash.pair, w, pc), None);
                assert!(matches!(otadata::boot(&mut ring,&mut flash),
                    Decision::Boot {image, updates_allowed:false} if image==w));
                let refused = log::load(&ring).unwrap();
                let pc = if slot == Slot::Zero {
                    0x40024
                } else {
                    0x540024
                };
                assert_eq!(
                    startup::classify(refused, &flash.pair, w, pc),
                    Some(Start::Restricted)
                );
                assert_eq!(startup::classify(refused, &pair, c, pc), None);
            } else {
                assert!(result.is_err());
                assert_eq!(flash.pair, pair);
                if mode == 3 {
                    assert_eq!(after.phase, Phase::Writing(b.pin.selection.candidate));
                    assert!(
                        matches!(otadata::boot(&mut ring, &mut flash),Decision::Boot{image, updates_allowed:false} if image==w)
                    );
                    assert_eq!(log::load(&ring).unwrap().phase, Phase::Refused);
                } else {
                    assert_eq!(after, b.pin.selected_at);
                    assert!(flash.blocks.is_empty());
                }
            }
            assert_eq!(owner.consumed.get(), matches!(mode, 0 | 3));
            assert!(Return::select(&mut owner, b).is_err());
        }
    }
}

struct Probe {
    flash: Flash,
    expected: startup::State,
    image: Image,
    fault: u8,
    writes: usize,
}
impl otadata::Device for Probe {
    fn entries(&self) -> Option<otadata::Pair> {
        Some(self.flash.pair)
    }
    fn verified(&self, image: Image) -> bool {
        self.fault != 10 && self.flash.verified(image)
    }
    fn replace(&mut self, i: usize, row: otadata::Entry) -> bool {
        self.writes += 1;
        self.flash.replace(i, row)
    }
}
impl otadata::TrialDevice for Probe {
    fn mark_valid(&mut self) -> bool {
        self.writes += 1;
        if self.fault == 11 {
            return false;
        }
        // The SDK updates the state only, preserving the staged label.
        self.flash.pair[1][24..28].copy_from_slice(&2u32.to_le_bytes());
        self.fault != 12
    }
}
impl startup::SelfTest for Probe {
    fn running(&self) -> Option<startup::Running> {
        let base = if self.image.slot == Slot::Zero {
            0x40000
        } else {
            0x540000
        };
        let pc = base + if self.fault == 1 { 65536 } else { 40 };
        Some(startup::Running {
            image: self.image,
            pc,
            signed_bytes: 17 * BLOCK,
        })
    }
    fn approved_state(&self) -> Option<startup::State> {
        (self.fault != 2).then_some(self.expected)
    }
    fn observed_state(&self) -> Option<startup::State> {
        let mut state = self.expected;
        match self.fault {
            3 => state.board[0] ^= 1,
            4 => state.volume[0] ^= 1,
            5 => state.settings[0] ^= 1,
            6 => state.queue[0] ^= 1,
            7 => state.journal.operation += 1,
            8 => return None,
            _ => {}
        }
        Some(state)
    }
    fn functions_and_f1er(&self, _: &startup::State) -> bool {
        self.fault != 9
    }
}
fn exercise_trial(ring: &Ring, flash: &Flash, trial: Journal) {
    let Phase::TrialSpent(c) = trial.phase else {
        panic!("expected T")
    };
    let expected = startup::State {
        board: [3; 6],
        volume: [4; 24],
        settings: [5; 32],
        queue: [6; 32],
        journal: trial,
    };
    for fault in 0..=12 {
        let mut pages = ring.clone();
        let mut probe = Probe {
            flash: flash.clone(),
            expected,
            image: c,
            fault,
            writes: 0,
        };
        let ok = startup::confirm_checked(&mut pages, &mut probe);
        assert_eq!(ok, fault == 0);
        if (1..=10).contains(&fault) {
            assert_eq!(probe.writes, 0);
            assert_eq!(pages.0, ring.0);
            assert_eq!(probe.flash.pair, flash.pair);
            continue;
        }
        if fault == 11 || fault == 12 {
            assert_eq!(log::load(&pages), Some(trial));
            let expected = if fault == 11 { trial.working } else { c };
            assert!(
                matches!(otadata::boot(&mut pages,&mut probe), Decision::Boot{image,updates_allowed:false} if image==expected)
            );
            if fault == 11 {
                continue;
            }
        }
        let a = log::load(&pages).unwrap();
        assert_eq!(a.working, c);
        assert_eq!(a.phase, Phase::Accepted);
        let pc = if c.slot == Slot::Zero {
            0x40028
        } else {
            0x540028
        };
        assert_eq!(
            startup::classify(a, &probe.flash.pair, c, pc),
            Some(Start::Working)
        );
        assert_eq!(
            startup::classify(a, &[[255; 32]; 2], c, pc),
            Some(Start::Restricted)
        );
        assert_eq!(
            startup::classify(a, &probe.flash.pair, trial.working, pc),
            None
        );
        let calls = probe.writes;
        assert!(!startup::confirm_checked(&mut pages, &mut probe));
        assert_eq!(probe.writes, calls);
    }
}
