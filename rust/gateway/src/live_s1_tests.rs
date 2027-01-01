use super::*;
use crate::{media::CHIP_BYTES, update::upload::Session};
use core::cell::Cell;
use std::{vec, vec::Vec};

struct Model {
    bytes: Vec<u8>,
    geometry: Cell<Option<(u32, u32, u32)>>,
    fault: Cell<Option<u32>>,
    reads: Cell<usize>,
}
impl Device for Model {
    fn inspect(&self) -> Option<(u32, u32, u32)> {
        self.geometry.get()
    }
    fn fetch(&self, at: u32, dst: &mut [u8]) -> bool {
        self.reads.set(self.reads.get() + 1);
        if self
            .fault
            .get()
            .is_some_and(|x| x >= at && x - at < dst.len() as u32)
        {
            return false;
        }
        dst.copy_from_slice(&self.bytes[at as usize..][..dst.len()]);
        true
    }
}
impl Pages for Model {
    fn read(&self, at: u32, dst: &mut [u8]) -> bool {
        self.fetch(at, dst)
    }
    fn program(&mut self, at: u32, src: &[u8]) -> bool {
        self.bytes[at as usize..][..src.len()].copy_from_slice(src);
        true
    }
    fn erase_sector(&mut self, at: u32) -> bool {
        self.bytes[at as usize..][..BLOCK].fill(255);
        true
    }
}
struct SessionOwner(Option<Pin>, bool);
impl Owner for SessionOwner {
    fn current(&self) -> Option<Pin> {
        self.0
    }
    fn inventory(&self, p: &Proposal, w: Image) -> Option<Inventory> {
        let pin = self.0?;
        (self.1 && p == &pin.selection && w == pin.selected_at.working).then_some(Inventory {
            observed: [Some(1); 12],
            database: true,
            service: true,
            modes: true,
            rollback: true,
        })
    }
}
fn fixture(slot: Slot) -> (Model, SessionOwner) {
    let (at, other) = match slot {
        Slot::Zero => (0x40000, Slot::One),
        Slot::One => (0x540000, Slot::Zero),
    };
    let mut m = Model {
        bytes: vec![255; at + 17 * BLOCK],
        geometry: Cell::new(Some((CHIP_BYTES, CHIP_BYTES, at as u32))),
        fault: Cell::new(None),
        reads: Cell::new(0),
    };
    let w = Image {
        slot,
        sha256: [7; 32],
    };
    assert!(log::initialize(&mut m, w));
    m.bytes[0x10000..0x10020].copy_from_slice(&otadata::initial(w));
    let pin = Pin {
        selection: Proposal {
            session: Session {
                boot: 4,
                operation: 8,
                client: 2,
            },
            candidate: Image {
                slot: other,
                sha256: [8; 32],
            },
            working: slot,
            bytes: 17 * BLOCK,
        },
        selected_at: log::load(&m).unwrap(),
        loader_bytes: 4100,
        working_bytes: 17 * BLOCK,
    };
    (m, SessionOwner(Some(pin), true))
}

#[test]
fn only_pinned_ranges_both_directions_and_no_writes() {
    for slot in [Slot::Zero, Slot::One] {
        let (m, mut o) = fixture(slot);
        let at = m.geometry.get().unwrap().2;
        let mut r = Reader::bind(&mut o, &m).unwrap();
        assert_eq!(r.live().unwrap().executing, at);
        for (start, end) in [
            (0, 4100),
            (0x8000, 0x8c00),
            (log::BASE, log::END),
            (at, at + 17 * 4096),
        ] {
            assert!(r.read(start, &mut [0]));
            assert!(r.read(end - 1, &mut [0]));
            let before = m.reads.get();
            assert!(!r.read(start, &mut []));
            assert!(!r.read(end - 1, &mut [0; 2]));
            assert!(!r.read(end, &mut [0]));
            assert_eq!(before, m.reads.get());
        }
        for bad in [
            0x9000,
            0x10000,
            0x12000,
            log::BASE - 1,
            0x26000,
            if at == 0x40000 { 0x540000 } else { 0x40000 },
            u32::MAX,
        ] {
            assert!(!r.read(bad, &mut [0; 2]));
        }
        assert!(!r.erase_sector(log::BASE));
        assert!(!r.program(log::BASE, &[1]));
        m.fault.set(Some(at));
        assert!(!r.read(at, &mut [0; 32]));
    }
}
#[test]
fn reject_geometry_running_slot_and_read_faults_on_recheck() {
    let (m, mut o) = fixture(Slot::Zero);
    let r = Reader::bind(&mut o, &m).unwrap();
    for bad in [
        None,
        Some((0, CHIP_BYTES, 0x40000)),
        Some((CHIP_BYTES, 0, 0x40000)),
        Some((CHIP_BYTES, CHIP_BYTES, 0x540000)),
        Some((CHIP_BYTES, CHIP_BYTES, 0x51000)),
        Some((CHIP_BYTES, CHIP_BYTES, u32::MAX)),
    ] {
        m.geometry.set(bad);
        assert!(r.live().is_none());
    }
    m.geometry.set(Some((CHIP_BYTES, CHIP_BYTES, 0x40000)));
    for at in [log::BASE, log::END - 1, 0x10000, 0x10fff, 0x11000, 0x11fff] {
        m.fault.set(Some(at));
        assert!(r.live().is_none());
    }
}
#[test]
fn selector_damage_or_nonempty_sector_tail_blocks_open() {
    let (mut m, mut o) = fixture(Slot::One);
    for i in [
        0x10000,
        0x10020,
        0x10fff,
        0x11000,
        0x11020,
        0x11fff,
        log::END as usize - 1,
    ] {
        m.bytes[i] ^= 1;
        assert!(Reader::bind(&mut o, &m).is_none());
        m.bytes[i] ^= 1;
    }
}
#[test]
fn owner_must_supply_fresh_complete_binding_and_inventory() {
    let (m, mut o) = fixture(Slot::Zero);
    let pin = o.0.unwrap();
    for bad in [
        None,
        Some(Pin {
            loader_bytes: 0,
            ..pin
        }),
        Some(Pin {
            loader_bytes: 32769,
            ..pin
        }),
        Some(Pin {
            working_bytes: 0,
            ..pin
        }),
        Some(Pin {
            working_bytes: usize::MAX,
            ..pin
        }),
        Some(Pin {
            working_bytes: 17 * BLOCK + 1,
            ..pin
        }),
    ] {
        o.0 = bad;
        assert!(Reader::bind(&mut o, &m).is_none());
    }
    o.0 = Some(pin);
    o.1 = false;
    assert!(Reader::bind(&mut o, &m)
        .unwrap()
        .inventory(&pin.selection, pin.selected_at.working)
        .is_none());
    o.1 = true;
    let r = Reader::bind(&mut o, &m).unwrap();
    assert!(r
        .inventory(&pin.selection, pin.selected_at.working)
        .is_some());
    assert!(r
        .inventory(&pin.selection, pin.selection.candidate)
        .is_none());
}
#[test]
fn readback_checks_operation_against_a_even_when_b_allows_old_marker() {
    let (mut m, mut o) = fixture(Slot::Zero);
    let pin = o.0.unwrap();
    let c = pin.selection.candidate;
    let first = Journal {
        generation: 2,
        operation: 8,
        phase: Phase::Writing(c),
        ..pin.selected_at
    };
    assert!(log::commit(&mut m, pin.selected_at, first));
    assert!(Reader::bind(&mut o, &m).is_some());
    let mut j = first;
    for phase in [Phase::Ready(c), Phase::TrialSpent(c), Phase::Accepted] {
        let next = Journal {
            generation: j.generation + 1,
            phase,
            working: if phase == Phase::Accepted {
                c
            } else {
                j.working
            },
            ..j
        };
        assert!(log::commit(&mut m, j, next));
        j = next;
    }
    let p = o.0.as_mut().unwrap();
    p.selected_at = j;
    p.selection.session.operation = 9;
    p.selection.working = c.slot;
    p.selection.candidate = pin.selected_at.working;
    let b = Journal {
        generation: 6,
        operation: 9,
        phase: Phase::Writing(p.selection.candidate),
        ..j
    };
    assert!(log::commit(&mut m, j, b));
    m.bytes[0x10000..0x10020].copy_from_slice(&otadata::initial(c));
    m.geometry.set(Some((CHIP_BYTES, CHIP_BYTES, 0x540000)));
    assert!(Reader::bind(&mut o, &m).is_none());
}

#[test]
fn expired_owner_cannot_continue_reading_or_supply_inventory() {
    struct Revocable<'a>(SessionOwner, &'a Cell<bool>);
    impl Owner for Revocable<'_> {
        fn current(&self) -> Option<Pin> {
            if self.1.get() {
                None
            } else {
                self.0.current()
            }
        }
        fn inventory(&self, p: &Proposal, w: Image) -> Option<Inventory> {
            self.0.inventory(p, w)
        }
    }
    let (m, o) = fixture(Slot::Zero);
    let pin = o.current().unwrap();
    let revoked = Cell::new(false);
    let mut owner = Revocable(o, &revoked);
    let r = Reader::bind(&mut owner, &m).unwrap();
    revoked.set(true);
    let before = m.reads.get();
    assert!(r.live().is_none());
    assert!(r
        .inventory(&pin.selection, pin.selected_at.working)
        .is_none());
    assert!(!r.read(0x40000, &mut [0; 32]));
    assert_eq!(before, m.reads.get());
}
