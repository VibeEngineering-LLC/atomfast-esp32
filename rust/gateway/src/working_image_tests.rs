use super::*;
type Hash = [u8; 32];
use crate::update::{log, upload::*, Image, Journal};
use core::cell::Cell;
use std::{vec, vec::Vec};

const ID: Session = Session {
    boot: 11,
    client: 2,
    operation: 5,
};
const BODY: usize = 65536;
const FILE: usize = BODY + BLOCK;
struct Key;
impl BootPin for Key {
    const DIGEST: Hash = [77; 32];
}
fn fake(pin: &Hash, hash: &Hash, sector: &[u8; BLOCK]) -> Option<Hash> {
    (*pin == Key::DIGEST && sector[..32] == *hash && sector[32] == 42).then_some(*hash)
}
fn image(build: u8) -> Vec<u8> {
    let mut b = vec![0; FILE];
    b[0] = 0xe9;
    b[1] = if cfg!(feature = "f1") { 4 } else { 3 };
    b[2..4].copy_from_slice(&[3, 0x5f]);
    b[4..8].copy_from_slice(&0x40374000u32.to_le_bytes());
    b[8] = 0xee;
    b[17] = 99;
    b[210] = 199;
    b[212] = 16;
    b[12] = 9;
    b[23] = 1;
    b[24..28].copy_from_slice(&0x3c010020u32.to_le_bytes());
    b[28..32].copy_from_slice(&512u32.to_le_bytes());
    b[32..36].copy_from_slice(&0xabcd5432u32.to_le_bytes());
    b[80..92].copy_from_slice(PROFILE.as_bytes());
    b[288..296].copy_from_slice(if cfg!(feature = "f1") {
        b"F1CP\x01\0\0\x01"
    } else {
        b"M1CP\x01\0\0\x01"
    });
    b[296..328].fill(build);
    b[328..360].copy_from_slice(&Sha256::digest([3; 3072]));
    b[360..392].copy_from_slice(&Sha256::digest([4; 4100]));
    b[392] = 1;
    b[396] = 12;
    for i in 0..12 {
        let value = if cfg!(feature = "f1") {
            [1, 1, 1, 0, 1, 1, 2, 1, 0, 1, 0, 0][i]
        } else {
            1
        };
        b[400 + i * 8] = value;
        b[404 + i * 8] = value;
    }
    b[544..548].copy_from_slice(&0x40374000u32.to_le_bytes());
    b[548] = 8;
    b[560..564].copy_from_slice(&0x42000238u32.to_le_bytes());
    b[564] = 8;
    if cfg!(feature = "f1") {
        // secure-pad-v2: zero address, zero payload, 16 checksum bytes and SHA.
        let pad_bytes = BODY - 48 - 584;
        b[580..584].copy_from_slice(&(pad_bytes as u32).to_le_bytes());
    }
    sign(&mut b);
    b
}
fn sign(b: &mut [u8]) {
    let f1 = cfg!(feature = "f1");
    let after = if f1 { BODY - 32 } else { 592 };
    let padding = if f1 { &b[584..BODY - 48] } else { &[][..] };
    b[after - 1] = b[32..544]
        .iter()
        .chain(&b[552..560])
        .chain(&b[568..576])
        .chain(padding)
        .fold(0xef, |a, v| a ^ v);
    let inner = Sha256::digest(&b[..after]);
    b[after..after + 32].copy_from_slice(&inner);
    b[after + 32..BODY].fill(255);
    let signed = Sha256::digest(&b[..BODY]);
    b[BODY..BODY + 32].copy_from_slice(&signed);
    b[BODY + 32] = 42;
}
struct Board {
    raw: Vec<u8>,
    live: Live,
    reads: Cell<usize>,
    chip: Option<Chip>,
    change: bool,
}
impl log::Pages for Board {
    fn read(&self, a: u32, b: &mut [u8]) -> bool {
        let start = a as usize;
        let Some(data) = self.raw.get(start..start + b.len()) else {
            return false;
        };
        if start >= 0x40000 {
            self.reads.set(self.reads.get() + 1);
        }
        b.copy_from_slice(data);
        true
    }
    fn erase_sector(&mut self, a: u32) -> bool {
        self.raw[a as usize..][..BLOCK].fill(255);
        true
    }
    fn program(&mut self, a: u32, b: &[u8]) -> bool {
        self.raw[a as usize..][..b.len()].copy_from_slice(b);
        true
    }
}
impl Hardware for Board {
    fn live(&self) -> Option<Live> {
        let mut live = self.live;
        if self.change && self.reads.get() > 0 {
            live.selection.session.client += 1;
        }
        Some(live)
    }
    fn chip(&self) -> Option<Chip> {
        self.chip
    }
    fn inventory(&self, p: &Proposal, w: Image) -> Option<Inventory> {
        (p == &self.live.selection && w.slot == p.working).then_some(Inventory {
            observed: if cfg!(feature = "f1") {
                [1, 1, 1, 0, 1, 1, 2, 1, 0, 1, 0, 0].map(Some)
            } else {
                [Some(1); 12]
            },
            database: !cfg!(feature = "f1"),
            service: !cfg!(feature = "f1"),
            modes: true,
            rollback: true,
        })
    }
}
fn setup(second: bool, w: Vec<u8>) -> Board {
    setup_slot(second, w, Slot::Zero)
}
fn setup_slot(second: bool, w: Vec<u8>, working: Slot) -> Board {
    let (base, other) = match working {
        Slot::Zero => (0x40000, Slot::One),
        Slot::One => (0x540000, Slot::Zero),
    };
    setup_pair(second, w, working, base, other, &image(2))
}
fn setup_pair(
    second: bool,
    w: Vec<u8>,
    working: Slot,
    base: usize,
    other: Slot,
    file: &[u8],
) -> Board {
    let candidate = Image {
        slot: other,
        sha256: Sha256::digest(file).into(),
    };
    let mut board = Board {
        raw: vec![255; base + FILE],
        live: Live {
            selection: Proposal {
                session: ID,
                working,
                candidate,
                bytes: FILE,
            },
            executing: base as u32,
            working_bytes: FILE,
            loader_bytes: 4100,
            configured: 1 << 25,
            physical: 1 << 25,
            selector: Selection::Working,
            selected_at: Journal {
                generation: 1,
                phase: Phase::Accepted,
                operation: 0,
                working: Image {
                    slot: working,
                    sha256: Sha256::digest(&w).into(),
                },
            },
        },
        reads: Cell::new(0),
        chip: Some(Chip {
            id: 9,
            revision: 1,
            block: 100,
        }),
        change: false,
    };
    board.raw[..4100].fill(4);
    board.raw[0x8000..0x8c00].fill(3);
    board.raw[base..].copy_from_slice(&w);
    assert!(log::initialize(
        &mut board,
        Image {
            slot: working,
            sha256: Sha256::digest(&w).into()
        }
    ));
    if second {
        let old = log::load(&board).unwrap();
        assert!(log::commit(
            &mut board,
            old,
            Journal {
                generation: 2,
                phase: Phase::Writing(candidate),
                operation: ID.operation,
                ..old
            }
        ));
    }
    board
}
fn check(board: &Board, pass: Pass) -> bool {
    check_file(board, pass, image(2))
}
fn check_file(board: &Board, pass: Pass, candidate: Vec<u8>) -> bool {
    check_selected(board, pass, candidate, &image(2))
}
fn check_selected(board: &Board, pass: Pass, candidate: Vec<u8>, file: &[u8]) -> bool {
    let p = Proposal {
        session: ID,
        working: board.live.selection.working,
        candidate: Image {
            slot: board.live.selection.candidate.slot,
            sha256: Sha256::digest(file).into(),
        },
        bytes: FILE,
    };
    let mut scratch = Scratch([0; BLOCK]);
    let mut sdk = RomSdk::<Key, _>::new(Source::<_, Key>::new(board, &mut scratch));
    sdk.test_verify(fake);
    let mut stream = SignedStream::new(FILE, sdk).unwrap();
    for (n, b) in candidate.chunks_exact(BLOCK).enumerate() {
        assert!(stream.feed(n, b.try_into().unwrap()));
    }
    stream.authenticate_upload(&p, pass).is_some()
}
#[test]
fn each_pass_requires_current_journal_and_full_working_file() {
    for (second, pass, wrong) in [
        (false, Pass::First, Pass::Readback),
        (true, Pass::Readback, Pass::First),
    ] {
        let mut b = setup(second, image(1));
        assert!(!check(&b, wrong));
        assert!(check(&b, pass));
        assert_eq!(b.reads.get(), 17);
        b.raw[0x40000 + FILE - 1] ^= 1;
        assert!(!check(&b, pass));
        b.raw[0x40000 + FILE - 1] ^= 1;
        b.raw[0x40000 + 300] ^= 1;
        assert!(!check(&b, pass));
        let mut invalid = image(1);
        invalid[BODY + 32] ^= 1;
        assert!(!check(&setup(second, invalid), pass));
    }
}
#[test]
fn selection_session_addresses_journal_and_installed_bytes_are_mandatory() {
    for (second, pass) in [(false, Pass::First), (true, Pass::Readback)] {
        let mut b = setup(second, image(1));
        let original = b.live;
        for change in 0..10 {
            match change {
                0 => b.live.selection.session.client += 1,
                1 => b.live.selection.session.operation += 1,
                2 => b.live.selection.session.boot += 1,
                3 => b.live.selection.candidate.sha256[0] ^= 1,
                4 => b.live.executing += BLOCK as u32,
                5 => b.live.selector = Selection::Unknown,
                6 => b.live.selected_at.generation += 1,
                7 => b.live.physical /= 2,
                8 => b.live.selection.bytes += 65536,
                _ => b.live.loader_bytes = 32769,
            }
            assert!(!check(&b, pass), "{change}");
            b.live = original;
        }
        for offset in [0x8000 + 3071, 4099, log::BASE as usize + 60] {
            b.raw[offset] ^= 1;
            assert!(!check(&b, pass));
            b.raw[offset] ^= 1;
        }
        let chip = b.chip.take();
        assert!(!check(&b, pass));
        b.chip = chip;
        b.change = true;
        b.reads.set(0);
        assert!(!check(&b, pass));
    }
}
#[test]
fn changing_candidate_in_b_cannot_reach_ready() {
    let mut b = setup(true, image(1));
    let old = log::load(&b).unwrap();
    let mut other = b.live.selection.candidate;
    other.sha256[31] ^= 1;
    assert!(!log::commit(
        &mut b,
        old,
        Journal {
            generation: 3,
            phase: Phase::Ready(other),
            ..old
        }
    ));
    assert_eq!(log::load(&b), Some(old));
    b.live.selection.candidate = other;
    assert!(!check(&b, Pass::Readback));
}

#[test]
fn altered_signature_tail_cannot_be_bound_to_the_selected_file() {
    let mut changed = image(2);
    changed[FILE - 1] ^= 1;
    assert!(!check_file(&setup(true, image(1)), Pass::Readback, changed));
}
#[test]
fn both_slots_reject_another_w_even_with_a_matching_test_signature() {
    for working in [Slot::Zero, Slot::One] {
        for (second, pass) in [(false, Pass::First), (true, Pass::Readback)] {
            let mut b = setup_slot(second, image(1), working);
            assert!(check(&b, pass));
            let start = b.live.executing as usize;
            b.raw[start..].copy_from_slice(&image(3));
            assert!(!check(&b, pass));
            let mut replacement = setup_slot(second, image(3), working);
            assert!(check(&replacement, pass));
            replacement.live.selected_at = b.live.selected_at;
            assert!(!check(&replacement, pass));
        }
    }
}
#[test]
fn refusal_is_not_a_new_permission() {
    let mut b = setup(false, image(1));
    let first = log::load(&b).unwrap();
    let writing = Journal {
        generation: 2,
        operation: ID.operation - 1,
        phase: Phase::Writing(b.live.selection.candidate),
        ..first
    };
    assert!(log::commit(&mut b, first, writing));
    let old = log::load(&b).unwrap();
    let refused = Journal {
        generation: 3,
        phase: Phase::Refused,
        ..old
    };
    assert!(log::commit(&mut b, old, refused));
    b.live.selected_at = refused;
    assert!(!check(&b, Pass::First));
}

#[test]
fn valid_signature_cannot_authorize_a_bad_entry_in_either_slot_or_pass() {
    for working in [Slot::Zero, Slot::One] {
        for (second, pass) in [(false, Pass::First), (true, Pass::Readback)] {
            let mut w = image(1);
            w[4] = 8; // exclusive end of IRAM
            sign(&mut w);
            assert!(!check(&setup_slot(second, w, working), pass));
        }
    }
}

#[test]
fn even_a_pinned_candidate_must_fit_the_target_on_both_passes() {
    for (working, base, other) in [
        (Slot::Zero, 0x40000, Slot::One),
        (Slot::One, 0x540000, Slot::Zero),
    ] {
        for (second, pass) in [(false, Pass::First), (true, Pass::Readback)] {
            for (offset, value) in [
                (2, 2),
                (3, 0x4f),
                (8, 0),
                (15, 2),
                (17, 0),
                (19, 1),
                (111, 1),
                (208, 101),
                (210, 99),
                (212, 15),
                (26, 0),
                (560, 0x3c),
                (4, 8),
            ] {
                let mut c = image(2);
                c[offset] = value;
                sign(&mut c);
                let board = setup_pair(second, image(1), working, base, other, &c);
                assert!(!check_selected(&board, pass, c.clone(), &c), "{offset}");
            }
        }
    }
}
