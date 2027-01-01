#[path = "support/flash.rs"]
mod flash;

use atomfast_core::afm::SLOTS;
use atomfast_gateway::{
    afm_store::{
        status::{self, Binding},
        Store, DESCRIPTOR,
    },
    cold::Journal,
    media::{Media, PAGE},
    placement::PageSummary,
    registration,
};
use flash::{Chip, FMT, ID};

const PAGES: usize = status::SLOTS / SLOTS;
const BOARD: [u8; 6] = [2; 6];
const OTHER_BOARD: [u8; 6] = [4; 6];
const BINDING: Binding = Binding {
    target: [1; 24],
    database_generation: 3,
    revision: 2,
    medium: [4; 16],
};

fn fresh() -> Chip {
    let mut chip = Chip::default();
    let mut media = Media::new(&mut chip).unwrap();
    let mut d = [0; DESCRIPTOR];
    assert!(status::initialize(&mut d, BINDING));
    assert!(registration::initialize(&mut d, ID));
    assert!(atomfast_gateway::catalog::initialize(&mut d));
    Store::provision(&mut media, FMT, ID, &d, &mut [0; PAGE]).unwrap();
    chip
}

// Mount without issuing a new boot number. Check the persisted root, not a
// scratch descriptor left behind by the last open attempt.
fn persisted(chip: &mut Chip) -> (u64, u64) {
    let mut media = Media::new(chip).unwrap();
    let mut buf = [0; PAGE];
    let mut store = Store::mount(&mut media, FMT, ID, &mut buf, |_| true).unwrap();
    assert!(!store.uncertain());
    let head = registration::read(store.active_descriptor(&mut buf).unwrap(), ID).unwrap();
    assert_eq!((head.order, head.session), (0, 0));
    (head.boot, store.generation())
}

fn open(chip: &mut Chip, binding: Binding, count: usize, verified: bool) -> Option<(u64, u64)> {
    let mut media = Media::new(chip).unwrap();
    let mut pages = vec![PageSummary::default(); count];
    let mut d = [0; DESCRIPTOR];
    let mut statuses = [0; PAGE];
    let mut buf = [0; PAGE];
    let journal = Journal::open(
        &mut media,
        FMT,
        ID,
        binding,
        &mut pages,
        &mut d,
        &mut statuses,
        &mut buf,
        |candidate| verified && registration::read(candidate, ID).is_some(),
        |_| true,
    )
    .ok()?;
    Some((journal.boot(), journal.generation()))
}

#[test]
fn failed_preconditions_leave_the_persisted_generation_and_boot_unchanged() {
    let mut chip = fresh();
    let initial = persisted(&mut chip);
    assert_eq!(initial.0, 0);
    let other = Binding {
        revision: BINDING.revision + 1,
        ..BINDING
    };
    for (binding, count, verified) in [
        (other, PAGES, true),
        (BINDING, PAGES, false),
        (BINDING, PAGES - 1, true),
    ] {
        assert_eq!(open(&mut chip, binding, count, verified), None);
        assert_eq!(persisted(&mut chip), initial);
    }
    assert_eq!(open(&mut chip, BINDING, PAGES, true).unwrap().0, 1);
}

#[test]
fn two_cold_opens_advance_and_persist_boot_without_creating_measurements() {
    let mut chip = fresh();
    let mut generation = persisted(&mut chip).1;
    for expected in 1..=2 {
        let current = open(&mut chip, BINDING, PAGES, true).unwrap();
        assert_eq!(current.0, expected);
        assert!(current.1 > generation);
        assert_eq!(persisted(&mut chip), current);
        generation = current.1;
    }
}

#[test]
fn sealed_but_regressing_boot_is_rejected_before_any_write() {
    let mut chip = fresh();
    for _ in 0..2 {
        open(&mut chip, BINDING, PAGES, true).unwrap();
    }
    let root = chip
        .pages
        .values_mut()
        .find(|p| &p[..4] == b"M1RT" && p[32..40] == 3u64.to_le_bytes())
        .unwrap();
    let offset = 64 + atomfast_gateway::afm_store::batch::END + 32;
    assert_eq!(root[offset..offset + 8], 2u64.to_le_bytes());
    root[offset..offset + 8].fill(0);
    let crc = atomfast_core::afm::page_crc(root);
    root[60..64].copy_from_slice(&crc.to_le_bytes());
    assert_eq!(persisted(&mut chip), (0, 3));
    let writes = chip.n;
    assert_eq!(open(&mut chip, BINDING, PAGES, true), None);
    assert_eq!(chip.n, writes);
}

#[test]
fn interrupted_installation_never_falls_back_to_reformat() {
    use atomfast_gateway::{afm_store::Error, volume::Volume};
    let volume = Volume {
        accounting_area: Some([21; 24]),
        board: BOARD,
        instance: ID,
        binding: BINDING,
    };
    let mut chip = Chip {
        cut: 2,
        limit: 47,
        ..Default::default()
    };
    let mut d = [0; DESCRIPTOR];
    let mut page = [0; PAGE];
    let mut media = Media::new(&mut chip).unwrap();
    assert!(matches!(
        volume.prepare(&mut media, &mut d, &mut page),
        Err(Error::Media(_))
    ));
    let writes = chip.n;
    let image = chip.pages.clone();
    let mut media = Media::new(&mut chip).unwrap();
    assert!(Store::mount(&mut media, FMT, ID, &mut page, |_| true).is_err());
    assert_eq!(
        volume.prepare(&mut media, &mut d, &mut page),
        Err(Error::Conflict)
    );
    assert_eq!(chip.n, writes);
    assert!(chip.pages == image);
}

#[test]
fn invalid_installation_identity_does_not_touch_flash() {
    use atomfast_gateway::{afm_store::Error, volume::Volume};
    let mut chip = Chip::default();
    for instance in [[0; 24], [255; 24]] {
        let volume = Volume {
            accounting_area: Some([21; 24]),
            board: BOARD,
            instance,
            binding: BINDING,
        };
        let mut media = Media::new(&mut chip).unwrap();
        assert_eq!(
            volume.prepare(&mut media, &mut [0; DESCRIPTOR], &mut [0; PAGE]),
            Err(Error::Dependencies)
        );
    }
    assert_eq!(chip.n, 0);
}

#[test]
fn interrupted_between_copies_resumes_the_same_identity_only() {
    use atomfast_gateway::{afm_store::Error, volume::Volume};
    let v = Volume {
        accounting_area: Some([21; 24]),
        board: BOARD,
        instance: ID,
        binding: Binding {
            target: [0; 24],
            database_generation: 0,
            ..BINDING
        },
    };
    let mut page = [0; PAGE];
    let mut d = [0; DESCRIPTOR];
    for cut in [3, 5] {
        let mut chip = Chip {
            cut,
            limit: 0,
            ..Default::default()
        };
        let mut m = Media::new(&mut chip).unwrap();
        assert!(v.prepare(&mut m, &mut d, &mut page).is_err());
        if cut == 3 {
            assert!(Volume::load(&mut m, &mut page).is_err())
        }
        assert!(Volume::resume_install(&mut m, BOARD, &mut d, &mut page).unwrap() == v);
        assert!(Volume::load(&mut m, &mut page).unwrap() == v);
        assert_eq!(persisted(&mut chip), (0, 1));
        let writes = chip.n;
        let mut m = Media::new(&mut chip).unwrap();
        assert!(matches!(
            Volume::resume_install(&mut m, BOARD, &mut d, &mut page),
            Err(Error::Conflict)
        ));
        assert_eq!(writes, chip.n);
    }
}

#[test]
fn valid_but_divergent_installation_banks_stay_isolated() {
    use atomfast_gateway::volume::Volume;
    let mut page = [0; PAGE];
    let mut d = [0; DESCRIPTOR];
    let mut a = Chip::default();
    let mut b = Chip::default();
    for (chip, id) in [(&mut a, ID), (&mut b, [6; 24])] {
        Volume {
            accounting_area: Some([21; 24]),
            board: BOARD,
            instance: id,
            binding: BINDING,
        }
        .prepare(&mut Media::new(chip).unwrap(), &mut d, &mut page)
        .unwrap();
    }
    let offset = (3008 + 4665 + 102) * PAGE as u32;
    a.pages.insert(offset, b.pages[&offset]);
    let original = a.pages.clone();
    let mut m = Media::new(&mut a).unwrap();
    assert!(Volume::load(&mut m, &mut page).is_err());
    assert!(Volume::resume_install(&mut m, BOARD, &mut d, &mut page).is_err());
    assert!(a.pages == original);
}

fn interrupted(board: [u8; 6], cut: usize) -> Chip {
    use atomfast_gateway::{afm_store::Error, volume::Volume};
    let mut chip = Chip {
        cut,
        limit: 0,
        ..Default::default()
    };
    let volume = Volume {
        accounting_area: Some([21; 24]),
        board,
        instance: ID,
        binding: BINDING,
    };
    let mut m = Media::new(&mut chip).unwrap();
    assert!(matches!(
        volume.prepare(&mut m, &mut [0; DESCRIPTOR], &mut [0; PAGE]),
        Err(Error::Media(_))
    ));
    assert_eq!(chip.n, cut);
    chip
}

#[test]
fn foreign_board_cannot_resume_after_either_identity_copy() {
    use atomfast_gateway::volume::Volume;
    for cut in [3, 5] {
        let mut chip = interrupted(BOARD, cut);
        let before = chip.pages.clone();
        let mut d = [0; DESCRIPTOR];
        let mut p = [0; PAGE];
        let mut m = Media::new(&mut chip).unwrap();
        assert!(Volume::resume_install(&mut m, OTHER_BOARD, &mut d, &mut p).is_err());
        assert_eq!(chip.n, cut);
        assert!(chip.pages == before);
        let mut m = Media::new(&mut chip).unwrap();
        assert_eq!(
            Volume::resume_install(&mut m, BOARD, &mut d, &mut p)
                .unwrap()
                .board,
            BOARD
        );
    }
}

#[test]
fn valid_identity_copies_disagree_only_on_board() {
    use atomfast_gateway::volume::Volume;
    // Both copies are sealed but no root has been written yet.
    let mut a = interrupted(BOARD, 5);
    let mut b = interrupted(OTHER_BOARD, 5);
    let mut p = [0; PAGE];
    for (chip, board) in [(&mut a, BOARD), (&mut b, OTHER_BOARD)] {
        let mut m = Media::new(chip).unwrap();
        assert_eq!(Volume::load(&mut m, &mut p).unwrap().board, board);
    }
    let offset = (3008 + 4665 + 102) * PAGE as u32;
    a.pages.insert(offset, b.pages[&offset]);
    let before = a.pages.clone();
    let writes = a.n;
    let mut m = Media::new(&mut a).unwrap();
    assert!(Volume::load(&mut m, &mut p).is_err());
    for board in [BOARD, OTHER_BOARD] {
        assert!(Volume::resume_install(&mut m, board, &mut [0; DESCRIPTOR], &mut p).is_err());
    }
    assert_eq!(a.n, writes);
    assert!(a.pages == before);
}

#[test]
fn accounting_area_must_agree_across_installation_copies() {
    use atomfast_gateway::volume::Volume;
    let mut chip = Chip::default();
    let mut d = [0; DESCRIPTOR];
    let mut p = [0; PAGE];
    let mut v = Volume {
        board: BOARD,
        instance: ID,
        accounting_area: None,
        binding: BINDING,
    };
    assert!(v
        .prepare(&mut Media::new(&mut chip).unwrap(), &mut d, &mut p)
        .is_err());
    assert_eq!(chip.n, 0);
    v.accounting_area = Some([21; 24]);
    v.prepare(&mut Media::new(&mut chip).unwrap(), &mut d, &mut p)
        .unwrap();
    let count = chip.n;
    for sector in [102, 70] {
        let page = chip
            .pages
            .get_mut(&((3008 + 4665 + sector) * PAGE as u32))
            .unwrap();
        page[192..216].fill(22);
        let crc = atomfast_core::afm::page_crc(page);
        page[60..64].copy_from_slice(&crc.to_le_bytes());
        let got = Volume::load(&mut Media::new(&mut chip).unwrap(), &mut p);
        if sector == 102 {
            assert!(got.is_err());
        } else {
            assert_eq!(got.unwrap().accounting_area, Some([22; 24]));
        }
        assert_eq!(chip.n, count);
    }
}
