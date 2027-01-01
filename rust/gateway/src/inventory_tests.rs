use super::*;
use crate::{
    afm_store::{
        batch::{Action, Batch, Held},
        status::{Binding, Patch, Status},
        Edit, DESCRIPTOR,
    },
    catalog,
    media::{Partition, PAGE},
    update::{Image, Slot},
};
use atomfast_core::{
    afm::Change,
    batch::Raw,
    decoder::{Sample, Session},
    exchange::{Attempt, Operation},
    ledger::Reading,
    raw::{RawSlot, Timestamp},
};
use std::collections::BTreeMap;

const V: Volume = Volume {
    board: [2; 6],
    instance: [5; 24],
    accounting_area: Some([6; 24]),
    binding: Binding {
        target: [1; 24],
        database_generation: 3,
        revision: 2,
        medium: [4; 16],
    },
};
const W: Image = Image {
    slot: Slot::Zero,
    sha256: [7; 32],
};
#[derive(Default, Clone)]
struct Chip {
    pages: BTreeMap<u32, Page>,
    stop: Option<u32>,
    writes: usize,
}
impl Flash for &mut Chip {
    type Error = ();
    fn check_s1(&mut self, _: u32, _: Partition) -> Result<(), ()> {
        Ok(())
    }
    fn read(&mut self, p: Partition, o: u32, b: &mut [u8]) -> Result<(), ()> {
        let addr = p.base + o;
        if self.stop == Some(addr) {
            b[0] = 0;
            return Err(());
        }
        let i = addr as usize % PAGE;
        match self.pages.get(&(addr - i as u32)) {
            Some(page) => b.copy_from_slice(&page[i..i + b.len()]),
            None => b.fill(255),
        }
        Ok(())
    }
    fn erase_sector(&mut self, p: Partition, o: u32) -> Result<(), ()> {
        self.writes += 1;
        self.pages.insert(p.base + o, [255; PAGE]);
        Ok(())
    }
    fn program(&mut self, p: Partition, o: u32, b: &[u8]) -> Result<(), ()> {
        self.writes += 1;
        self.pages.insert(p.base + o, b.try_into().unwrap());
        Ok(())
    }
}
struct Log([u8; 12288], usize);
impl log::Pages for Log {
    fn read(&self, a: u32, b: &mut [u8]) -> bool {
        let start = (a - log::BASE) as usize;
        if start + b.len() > self.1 {
            return false;
        }
        b.copy_from_slice(&self.0[start..start + b.len()]);
        true
    }
    fn erase_sector(&mut self, a: u32) -> bool {
        let i = (a - log::BASE) as usize;
        self.0[i..i + PAGE].fill(255);
        true
    }
    fn program(&mut self, a: u32, b: &[u8]) -> bool {
        let i = (a - log::BASE) as usize;
        self.0[i..i + b.len()].copy_from_slice(b);
        true
    }
}
pub(crate) fn installed() -> Report {
    let (mut chip, l) = prepared();
    inspect(&mut chip, &l)
}
fn prepared() -> (Chip, Log) {
    let mut chip = Chip::default();
    V.prepare(
        &mut Media::new(&mut chip).unwrap(),
        &mut [0; DESCRIPTOR],
        &mut [0; PAGE],
    )
    .unwrap();
    let mut l = Log([255; 12288], 12288);
    assert!(log::initialize(&mut l, W));
    (chip, l)
}
fn inspect(chip: &mut Chip, l: &Log) -> Report {
    let n = chip.writes;
    let report = scan(
        &mut Media::new(&mut *chip).unwrap(),
        V.board,
        l,
        Scratch {
            descriptor: &mut [0; DESCRIPTOR],
            page: &mut [0; PAGE],
            pair: &mut [[0; PAGE]; 2],
            patches: &mut [const {
                Patch {
                    slot: 0,
                    expected: Status::EMPTY,
                    next: Status::EMPTY,
                }
            }; 64],
        },
    );
    assert_eq!(chip.writes, n);
    report
}
#[test]
fn exact_coverage_and_no_inference_from_internal_revisions() {
    let (mut chip, mut l) = prepared();
    let r = inspect(&mut chip, &l);
    let local = r.local().unwrap();
    assert_eq!(
        (
            local.identity_revision,
            local.status_revision,
            local.occupied_slots,
            local.attempts
        ),
        (3, 1, 0, 0)
    );
    assert_eq!(
        r.observed(),
        [
            Some(0),
            Some(0),
            Some(1),
            None,
            None,
            None,
            Some(0),
            Some(1),
            None,
            Some(1),
            None,
            None
        ]
    );
    let selected = crate::update_owner::tests::binding(crate::update_owner::tests::SOURCES[0]);
    let offline = crate::contract_evidence::Evidence::new(selected, 5, None, None);
    assert_eq!(
        r.contracts(selected, &offline),
        [crate::contract_evidence::State::Unavailable; 2]
    );
    assert!(r
        .finish(
            selected,
            Checks {
                contracts: crate::contract_evidence::Evidence::fixture(selected, [Some(2); 2]),
                modes: true,
                rollback: true
            }
        )
        .is_none());
    l.1 -= 1;
    assert_eq!(inspect(&mut chip, &l).observed()[9], None);
    l.1 += 1;
    l.0[124] ^= 1;
    assert_eq!(inspect(&mut chip, &l).observed()[9], None);
    for addr in chip.pages.keys().copied().collect::<std::vec::Vec<_>>() {
        chip.stop = Some(addr);
        assert!(inspect(&mut chip, &l).local().is_none());
    }
}
#[test]
fn settings_only_empty_if_both_banks_read() {
    let (mut chip, l) = prepared();
    let mut body = crate::wifi_record::initial();
    assert!(crate::selection_record::encode(
        &mut body,
        crate::config::Selection {
            revision: 0,
            device: None
        },
        None
    ));
    settings::commit(
        &mut Media::new(&mut chip).unwrap(),
        0,
        &body,
        &mut [0; PAGE],
    )
    .unwrap();
    assert_eq!(&inspect(&mut chip, &l).observed()[..2], &[Some(1); 2]);
    for magic in [b"M1CS", b"M1CF"] {
        let a = *chip.pages.iter().find(|(_, p)| &p[..4] == magic).unwrap().0;
        chip.stop = Some(a);
        assert_eq!(&inspect(&mut chip, &l).observed()[..2], &[None; 2]);
    }
}
fn claim(chip: &mut Chip) {
    let mut m = Media::new(chip).unwrap();
    let p = &mut [0; PAGE];
    let d = &mut [0; DESCRIPTOR];
    let mut s = Store::mount(&mut m, FORMAT, V.instance, p, |_| true).unwrap();
    let boot = registration::Boot::begin(&mut s, 1, d, p).unwrap();
    let g = s.generation();
    let patch = Patch {
        slot: 0,
        expected: Status::EMPTY,
        next: Status {
            state: State::Ready,
            internal: true,
            card: false,
            correction: true,
        },
    };
    s.prepare_status(g, V.binding, &[patch], d, p).unwrap();
    let base = *s.active_descriptor(p).unwrap();
    let mut next = base;
    let id = s
        .stage_source(
            g,
            catalog::Source {
                device: 5,
                source_id: 17,
                source_revision: 7,
                config_revision: 3,
                dictionary_revision: 5,
            },
            &mut next,
            p,
        )
        .unwrap();
    for i in 0..DESCRIPTOR {
        if next[i] != base[i] {
            d[i] = next[i]
        }
    }
    let session = Session {
        device: 5,
        selection: 6,
        connection: 7,
    };
    let meta = boot
        .raw(
            d,
            session,
            registration::Raw {
                dictionary_revision: 5,
                source_revision: 7,
                source_id: 17,
                config_revision: 3,
                timestamp: Timestamp::Unknown,
                interval_us: 0,
                sample_flags: 0,
                valid: true,
            },
            id,
        )
        .unwrap();
    let reading = Reading {
        session,
        at_us: 2_000_000,
        value: Sample {
            raw: [0, 0, 0, 128, 63, 0, 0, 0, 63, 8, 0, 80, 254],
            flags: 0,
            dose_msv: 1.0,
            rate_usvh: 0.5,
            pulses_2s: 8,
            cps: 4.0,
            battery_pct: Some(80),
            temp_c: -2,
        },
    };
    let original = RawSlot::from_reading(meta, &reading)
        .encode(&reading)
        .unwrap();
    s.commit(
        g,
        &[Edit {
            page: 0,
            index: 0,
            change: Change::Insert,
            slot: &original,
        }],
        d,
        |_| true,
        p,
    )
    .unwrap();
    s.restore(p).unwrap();
    let a = Attempt {
        target: V.binding.target,
        session: [2; 24],
        grant: [3; 24],
        attempt: [8; 24],
        database_generation: 3,
        binding_revision: 2,
        batch_generation: 7,
        worker: 1,
    };
    let b = Batch {
        binding: V.binding,
        attempt: &a,
        positions: &[Raw::local(&original, 5, 7, Operation::Insert)
            .unwrap()
            .position],
        held: &[Held::local_raw(0, &original, 7).unwrap()],
    };
    s.batch_step(
        s.generation(),
        &b,
        Action::Claim,
        Some(&a),
        || true,
        Scratch {
            descriptor: d,
            page: p,
            pair: &mut [[0; PAGE]; 2],
            patches: &mut [const {
                Patch {
                    slot: 0,
                    expected: Status::EMPTY,
                    next: Status::EMPTY,
                }
            }; 64],
        },
    )
    .unwrap();
}
#[test]
fn interrupted_attempt_links_both_parts_status_source_and_body() {
    let (mut chip, l) = prepared();
    claim(&mut chip);
    let r = inspect(&mut chip, &l);
    assert_eq!(r.local().unwrap().occupied_slots, 1);
    assert_eq!(&r.observed()[5..8], &[None, Some(2), Some(1)]);
    for magic in [b"AFM1", b"M1SW", b"M1SC", b"M1BT"] {
        let addresses: std::vec::Vec<_> = chip
            .pages
            .iter()
            .filter(|(_, p)| &p[..4] == magic)
            .map(|(a, _)| *a)
            .collect();
        assert!(!addresses.is_empty());
        let mut failed = 0;
        for a in addresses {
            chip.stop = Some(a);
            failed += usize::from(inspect(&mut chip, &l).local().is_none())
        }
        assert_eq!(failed, if magic == b"M1BT" { 2 } else { 1 }, "{magic:?}");
    }
}

fn reseal(page: &mut Page) {
    let crc = atomfast_core::afm::page_crc(page);
    page[60..64].copy_from_slice(&crc.to_le_bytes());
}
fn root(chip: &mut Chip) -> &mut Page {
    chip.pages
        .values_mut()
        .filter(|p| &p[..4] == b"M1RT")
        .max_by_key(|p| u64::from_le_bytes(p[32..40].try_into().unwrap()))
        .unwrap()
}
#[test]
fn internal_v3_is_not_a_contract_mask_and_unknown_root_extensions_fail() {
    let (mut chip, l) = prepared();
    let p = root(&mut chip);
    p[68] = 3;
    p[64 + 40..64 + 48].copy_from_slice(&3u64.to_le_bytes());
    reseal(p);
    let r = inspect(&mut chip, &l);
    assert_eq!(r.local().unwrap().status_revision, 3);
    assert_eq!(r.observed()[7], None);
    let p = root(&mut chip);
    p[4095] = 1;
    reseal(p);
    assert!(inspect(&mut chip, &l).local().is_none());
}
#[test]
fn consistent_checksums_do_not_prove_a_batch_matches_the_original() {
    let (mut chip, l) = prepared();
    claim(&mut chip);
    let part = chip
        .pages
        .values_mut()
        .find(|p| &p[..4] == b"M1BT" && p[7] == 0)
        .unwrap();
    part[256 + 80] ^= 1;
    reseal(part);
    let crc: [u8; 4] = part[60..64].try_into().unwrap();
    let p = root(&mut chip);
    let k = 64 + status::SIZE + 24 + 16;
    p[k..k + 4].copy_from_slice(&crc);
    reseal(p);
    assert!(inspect(&mut chip, &l).local().is_none());
}

#[test]
fn orphan_settings_pages_are_not_an_empty_or_complete_pair() {
    let (mut chip, l) = prepared();
    let mut body = crate::wifi_record::initial();
    assert!(crate::selection_record::encode(
        &mut body,
        crate::config::Selection {
            revision: 0,
            device: None
        },
        None
    ));
    for generation in 0..3 {
        settings::commit(
            &mut Media::new(&mut chip).unwrap(),
            generation,
            &body,
            &mut [0; PAGE],
        )
        .unwrap();
        assert_eq!(&inspect(&mut chip, &l).observed()[..2], &[Some(1); 2]);
        if generation == 0 {
            let mut torn = chip.clone();
            torn.pages.retain(|_, p| &p[..4] != b"M1CS");
            assert_eq!(&inspect(&mut torn, &l).observed()[..2], &[None; 2]);
        }
    }
    let page = chip
        .pages
        .values_mut()
        .find(|p| &p[..4] == b"M1CF" && p[8] == 2)
        .unwrap();
    page[65] ^= 1;
    assert_eq!(&inspect(&mut chip, &l).observed()[..2], &[None; 2]);
}
