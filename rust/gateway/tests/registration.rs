#[path = "support/flash.rs"]
mod flash;

use atomfast_gateway::{
    afm_store::{status, Descriptor, Error, Store, DESCRIPTOR},
    media::{Media, PAGE},
    registration::{initialize, read, Boot},
};
use flash::{Chip, FMT, ID};

fn descriptor() -> Descriptor {
    let mut d = [0; DESCRIPTOR];
    let binding = status::Binding {
        target: [1; 24],
        database_generation: 3,
        revision: 2,
        medium: [4; 16],
    };
    assert!(status::initialize(&mut d, binding));
    d
}

fn provision(d: &Descriptor) -> Chip {
    let mut chip = Chip::default();
    let mut media = Media::new(&mut chip).unwrap();
    Store::provision(&mut media, FMT, ID, d, &mut [0; PAGE]).unwrap();
    chip
}

fn assert_empty_history(d: &Descriptor, expected_boot: u64) {
    let head = read(d, ID).unwrap();
    assert_eq!((head.boot, head.order, head.session), (expected_boot, 0, 0));
}

#[test]
fn initialization_is_explicit_once_and_bound_to_instance() {
    let mut d = descriptor();
    assert!(read(&d, ID).is_none());
    assert!(initialize(&mut d, ID));
    assert_empty_history(&d, 0);
    let initial = d;
    assert!(!initialize(&mut d, ID));
    assert_eq!(d, initial);
    let mut other = ID;
    other[23] ^= 1;
    assert!(read(&d, other).is_none());
    assert!(!initialize(&mut d, other));
    assert_eq!(d, initial);
}

#[test]
fn empty_store_without_counters_is_not_silently_provisioned() {
    let initial = descriptor();
    let mut chip = provision(&initial);
    let writes = chip.n;
    let mut media = Media::new(&mut chip).unwrap();
    let mut page = [0; PAGE];
    let mut store = Store::mount(&mut media, FMT, ID, &mut page, |_| true).unwrap();
    let generation = store.generation();
    let mut d = *store.active_descriptor(&mut page).unwrap();
    assert_eq!(store.count(), 0);
    assert!(matches!(
        Boot::begin(&mut store, generation, &mut d, &mut page),
        Err(Error::Dependencies)
    ));
    assert_eq!(store.generation(), generation);
    assert_eq!(store.active_descriptor(&mut page).unwrap(), &initial);
    assert_eq!(chip.n, writes);
}

#[test]
fn remount_advances_only_boot_and_rejects_the_old_generation() {
    let mut d = descriptor();
    assert!(initialize(&mut d, ID));
    let mut chip = provision(&d);
    let mut previous = None;
    for number in 1..=2 {
        let mut media = Media::new(&mut chip).unwrap();
        let mut page = [0; PAGE];
        let mut store =
            Store::mount(&mut media, FMT, ID, &mut page, |d| read(d, ID).is_some()).unwrap();
        let generation = store.generation();
        let active = *store.active_descriptor(&mut page).unwrap();
        assert_empty_history(&active, number - 1);
        if let Some(stale) = previous {
            assert!(generation > stale);
            let mut scratch = active;
            assert!(matches!(
                Boot::begin(&mut store, stale, &mut scratch, &mut page),
                Err(Error::Conflict)
            ));
            assert_eq!(store.generation(), generation);
            assert_eq!(store.active_descriptor(&mut page).unwrap(), &active);
        }
        let mut scratch = active;
        let boot = Boot::begin(&mut store, generation, &mut scratch, &mut page).unwrap();
        assert_eq!(boot.number(), number);
        assert!(store.generation() > generation);
        assert_eq!(store.count(), 0);
        assert_empty_history(store.active_descriptor(&mut page).unwrap(), number);
        previous = Some(generation);
    }
    // Read back after losing all volatile state, without starting a third boot.
    let mut media = Media::new(&mut chip).unwrap();
    let mut page = [0; PAGE];
    let mut store = Store::mount(&mut media, FMT, ID, &mut page, |_| true).unwrap();
    assert_empty_history(store.active_descriptor(&mut page).unwrap(), 2);
}
