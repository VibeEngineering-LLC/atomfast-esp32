#[path = "support/flash.rs"]
mod flash;
use atomfast_core::channel::Channel::*;
use atomfast_gateway::{
    afm_store::{status, Error, Store, DESCRIPTOR},
    catalog::{self, environment::Environment, Source},
    media::{Media, PAGE},
    poll::{Binding, Sensor},
    registration,
};
use flash::{Chip, FMT, ID};

fn fresh() -> Chip {
    let mut chip = Chip::default();
    let mut media = Media::new(&mut chip).unwrap();
    let mut d = [0; DESCRIPTOR];
    assert!(status::initialize(
        &mut d,
        status::Binding {
            target: [1; 24],
            database_generation: 1,
            revision: 1,
            medium: [4; 16]
        }
    ));
    assert!(registration::initialize(&mut d, ID));
    assert!(catalog::initialize(&mut d));
    Store::provision(&mut media, FMT, ID, &d, &mut [0; PAGE]).unwrap();
    chip
}
fn sensor() -> Environment {
    Environment {
        binding: Binding {
            sensor: Sensor::OutdoorSht45,
            identity: 0x1234_5678,
            period_us: 5_000_000.try_into().unwrap(),
        },
        stream: 41,
        humidity_first: true,
        revision: 7,
        config_revision: 1 << 38,
        dictionary_revision: 1 << 56,
    }
}
const RAW: Source = Source {
    device: 123,
    source_id: 1,
    config_revision: 1,
    dictionary_revision: 2,
    source_revision: 1,
};

#[test]
fn first_sensor_reopens_and_cannot_be_read_as_raw() {
    let mut chip = fresh();
    let mut media = Media::new(&mut chip).unwrap();
    let mut p = [0; PAGE];
    let mut d = [0; DESCRIPTOR];
    let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
    let g = s.generation();
    let e = sensor();
    assert_eq!(
        s.save_environment(g - 1, e, &mut d, &mut p),
        Err(Error::Conflict)
    );
    assert_eq!(s.save_environment(g, e, &mut d, &mut p), Ok(1));
    assert_eq!(s.save_environment(g + 1, e, &mut d, &mut p), Ok(1));
    assert_eq!(s.generation(), g + 1);
    let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
    let dict = s.environment_dictionary(&mut d, &mut p).unwrap();
    assert!(dict.matches(&d));
    assert_eq!(dict.dictionary_revision(1), Some(e.dictionary_revision));
    let c = dict.resolve(1).unwrap();
    assert_eq!(
        (c.binding, c.revision, c.config_revision),
        (e.binding, e.revision, e.config_revision)
    );
    assert_eq!(c.channels, &[Humidity, Temperature]);
    assert_eq!(
        (c.source.instance, c.source.stream, c.dictionary_index),
        (ID, 41, 1)
    );
    for i in [0, 2, 65, u32::MAX] {
        assert!(dict.resolve(i).is_none());
    }
    let active = s.active_environment(1, &mut p).unwrap();
    assert_eq!(active.binding, e.binding);
    assert_eq!(active.revision, e.revision);
    assert_eq!(active.config_revision, e.config_revision);
    assert_eq!(active.channels, &[Humidity, Temperature]);
    assert_eq!(active.source, c.source);
    assert_eq!(active.dictionary_index, 1);
    for i in [0, 2, 65, u32::MAX] {
        assert!(s.active_environment(i, &mut p).is_err());
    }
    assert!(s.source(1, &mut p).is_err());
    assert!(s.staged_source(&d, 1, &mut p).is_err());
    assert_eq!(
        s.local_revision(RAW, 4, &mut d, &mut p),
        Ok(e.dictionary_revision + 1)
    );
    assert_eq!(s.stage_source(g + 1, RAW, &mut d, &mut p), Ok(2));
    assert_eq!(s.staged_source(&d, 2, &mut p).unwrap().device, RAW.device);
    assert_eq!(
        s.resolve_environment(1, &mut d, &mut p).unwrap().binding,
        e.binding
    );
}
#[test]
fn conflicts_do_not_replace_existing_entries() {
    let mut chip = fresh();
    let mut media = Media::new(&mut chip).unwrap();
    let mut p = [0; PAGE];
    let mut d = [0; DESCRIPTOR];
    let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
    let e = sensor();
    s.save_environment(s.generation(), e, &mut d, &mut p)
        .unwrap();
    let g = s.generation();
    for other in [
        Environment { stream: 1, ..e },
        Environment { revision: 0, ..e },
        Environment {
            config_revision: 1,
            ..e
        },
        Environment {
            dictionary_revision: 5,
            ..e
        },
        Environment {
            dictionary_revision: 5,
            config_revision: 2,
            binding: Binding {
                identity: 5,
                ..e.binding
            },
            ..e
        },
        Environment {
            dictionary_revision: 5,
            config_revision: 2,
            stream: 3,
            ..e
        },
        Environment {
            binding: Binding {
                sensor: Sensor::Scd43,
                ..e.binding
            },
            ..e
        },
    ] {
        assert!(s.save_environment(g, other, &mut d, &mut p).is_err());
    }
    assert!(s
        .stage_source(
            g,
            Source {
                dictionary_revision: e.dictionary_revision,
                ..RAW
            },
            &mut d,
            &mut p
        )
        .is_err());
    let next = Environment {
        dictionary_revision: 5,
        config_revision: 2,
        revision: 8,
        ..e
    };
    assert_eq!(s.save_environment(g, next, &mut d, &mut p), Ok(2));
    let dict = s.environment_dictionary(&mut d, &mut p).unwrap();
    assert_eq!(dict.resolve(1).unwrap().revision, 7);
    assert_eq!(dict.resolve(2).unwrap().revision, 8);
}
#[test]
fn event_stream_and_dictionary_are_reserved() {
    for e in [
        Environment {
            stream: 8,
            ..sensor()
        },
        Environment {
            dictionary_revision: atomfast_gateway::manifest::EVENT_DICTIONARY,
            ..sensor()
        },
    ] {
        let mut chip = fresh();
        let mut media = Media::new(&mut chip).unwrap();
        let mut p = [0; PAGE];
        let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
        assert!(s
            .save_environment(s.generation(), e, &mut [0; DESCRIPTOR], &mut p)
            .is_err());
    }
}
#[test]
fn interrupted_registration_is_invisible_until_the_new_root_is_durable() {
    for (cut, limit, published) in [
        (1, 77, false),
        (2, PAGE, false),
        (3, PAGE, false),
        (4, 77, false),
        (4, PAGE, true),
    ] {
        let mut chip = fresh();
        chip.cut = chip.n + cut;
        chip.limit = limit;
        let mut media = Media::new(&mut chip).unwrap();
        let mut p = [0; PAGE];
        let mut d = [0; DESCRIPTOR];
        let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
        assert!(s
            .save_environment(s.generation(), sensor(), &mut d, &mut p)
            .is_err());
        assert!(s.resolve_environment(1, &mut d, &mut p).is_err());
        let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
        assert_eq!(s.resolve_environment(1, &mut d, &mut p).is_ok(), published);
        assert_eq!(s.active_environment(1, &mut p).is_ok(), published);
    }
}
#[test]
fn all_64_rows_are_shared_and_a_damaged_catalog_is_not_a_source() {
    let mut chip = fresh();
    let mut media = Media::new(&mut chip).unwrap();
    let mut p = [0; PAGE];
    let mut d = [0; DESCRIPTOR];
    let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
    let env = |n| Environment {
        dictionary_revision: n + 100,
        config_revision: n,
        ..sensor()
    };
    for i in 1..=64 {
        assert_eq!(
            s.save_environment(s.generation(), env(i), &mut d, &mut p),
            Ok(i as u32)
        );
    }
    assert_eq!(
        s.save_environment(s.generation(), env(65), &mut d, &mut p),
        Err(Error::Exhausted)
    );
    assert_eq!(
        s.stage_source(s.generation(), RAW, &mut d, &mut p),
        Err(Error::Exhausted)
    );
    assert_eq!(
        s.active_environment(64, &mut p).unwrap().config_revision,
        64
    );
    let mut damaged = false;
    for page in chip.pages.values_mut() {
        if &page[..4] == b"M1SC" && page[6] == 64 {
            page[128 + 8] ^= 1;
            damaged = true;
        }
    }
    assert!(damaged);
    let mut media = Media::new(&mut chip).unwrap();
    let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
    assert!(s.resolve_environment(1, &mut d, &mut p).is_err());
    assert!(s.active_environment(1, &mut p).is_err());
    assert!(s
        .save_environment(s.generation(), env(1), &mut d, &mut p)
        .is_err());
}
