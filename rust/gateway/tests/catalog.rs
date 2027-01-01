#[path = "support/flash.rs"]
mod flash;

use atomfast_gateway::{
    afm_store::{status, Store, DESCRIPTOR},
    catalog::{self, Source},
    media::{Media, PAGE},
    registration,
};
use flash::{Chip, FMT, ID};

const SOURCE: Source = Source {
    device: 0x0123_4567_89ab,
    source_id: 17,
    config_revision: 0x0000_0001_0000_0003,
    dictionary_revision: 0x8123_4567_89ab_cdef,
    source_revision: 7,
};

fn fresh() -> Chip {
    let mut chip = Chip::default();
    let mut media = Media::new(&mut chip).unwrap();
    let mut d = [0; DESCRIPTOR];
    let binding = status::Binding {
        target: [1; 24],
        database_generation: 3,
        revision: 2,
        medium: [4; 16],
    };
    assert!(status::initialize(&mut d, binding));
    assert!(registration::initialize(&mut d, ID));
    assert!(catalog::initialize(&mut d));
    Store::provision(&mut media, FMT, ID, &d, &mut [0; PAGE]).unwrap();
    chip
}

fn assert_source(found: Source) {
    assert_eq!(found.device, SOURCE.device);
    assert_eq!(found.source_id, SOURCE.source_id);
    assert_eq!(found.config_revision, SOURCE.config_revision);
    assert_eq!(found.dictionary_revision, SOURCE.dictionary_revision);
}

#[test]
fn stale_generation_cannot_stage_or_write_a_source() {
    let mut chip = fresh();
    let writes = chip.n;
    let mut media = Media::new(&mut chip).unwrap();
    let mut page = [0; PAGE];
    let mut store = Store::mount(&mut media, FMT, ID, &mut page, |_| true).unwrap();
    let generation = store.generation();
    let active = *store.active_descriptor(&mut page).unwrap();
    let mut d = active;
    assert!(store
        .stage_source(generation - 1, SOURCE, &mut d, &mut page)
        .is_err());
    assert_eq!(store.generation(), generation);
    assert_eq!(store.active_descriptor(&mut page).unwrap(), &active);
    assert!(store.source(1, &mut page).is_err());
    assert_eq!(chip.n, writes);
}

#[test]
fn first_source_is_private_until_root_publication_and_corruption_is_detected() {
    let mut chip = fresh();
    let original = chip.pages.clone();
    let mut page = [0; PAGE];
    let mut media = Media::new(&mut chip).unwrap();
    let mut store = Store::mount(&mut media, FMT, ID, &mut page, |_| true).unwrap();
    let generation = store.generation();
    let active = *store.active_descriptor(&mut page).unwrap();
    let mut d = active;
    let index = store
        .stage_source(generation, SOURCE, &mut d, &mut page)
        .unwrap();
    assert_eq!(index, 1);
    assert_ne!(d, active);
    assert_source(store.staged_source(&d, index, &mut page).unwrap());
    assert!(store.source(index, &mut page).is_err());
    assert_eq!(store.generation(), generation);
    assert_eq!(store.active_descriptor(&mut page).unwrap(), &active);

    let mut media = Media::new(&mut chip).unwrap();
    let mut store = Store::mount(&mut media, FMT, ID, &mut page, |_| true).unwrap();
    assert_eq!(store.generation(), generation);
    assert_eq!(store.active_descriptor(&mut page).unwrap(), &active);
    assert!(store.source(index, &mut page).is_err());
    assert_source(store.staged_source(&d, index, &mut page).unwrap());

    // Flip one bit of the staged revision without disturbing either root.
    let revision = SOURCE.dictionary_revision.to_le_bytes();
    let mut matches = 0;
    for (key, bytes) in &mut chip.pages {
        if original.get(key) == Some(&*bytes) {
            continue;
        }
        if let Some(offset) = bytes.windows(revision.len()).position(|w| w == revision) {
            bytes[offset + 7] ^= 1;
            matches += 1;
        }
    }
    assert_eq!(matches, 1);
    let mut media = Media::new(&mut chip).unwrap();
    let mut store = Store::mount(&mut media, FMT, ID, &mut page, |_| true).unwrap();
    assert_eq!(store.generation(), generation);
    assert!(store.staged_source(&d, index, &mut page).is_err());
    assert!(store.source(index, &mut page).is_err());
}

#[test]
fn local_dictionary_skips_event_revision_and_never_wraps() {
    use atomfast_gateway::afm_store::Error;
    let mut chip = fresh();
    let writes = chip.n;
    let mut media = Media::new(&mut chip).unwrap();
    let mut page = [0; PAGE];
    let mut store = Store::mount(&mut media, FMT, ID, &mut page, |_| true).unwrap();
    let mut d = [0; DESCRIPTOR];
    assert_eq!(
        store.local_revision(SOURCE, SOURCE.dictionary_revision, &mut d, &mut page),
        Ok(SOURCE.dictionary_revision + 1)
    );
    let last = Source {
        dictionary_revision: u64::MAX,
        ..SOURCE
    };
    assert_eq!(
        store.local_revision(last, u64::MAX, &mut d, &mut page),
        Err(Error::Exhausted)
    );
    assert_eq!(
        store.local_revision(last, 1, &mut d, &mut page),
        Ok(u64::MAX)
    );
    assert_eq!(
        store.local_revision(SOURCE, 0, &mut d, &mut page),
        Err(Error::Dependencies)
    );
    assert_eq!(chip.n, writes);
}
