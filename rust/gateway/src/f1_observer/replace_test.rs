use super::*;
use crate::{
    afm_store::{clock_store::Evidence, Edit, DESCRIPTOR},
    clock::{Binding as Clock, Boundary, Origin, Quality},
    f1_observer::{live, records, Observer, RING_BYTES, TX_BYTES},
    media::Media,
    radio_task::{Pending, Record},
    registration::{Boot, Raw},
    volume::Volume,
};
use atomfast_core::{
    afm::Change,
    decoder::{self, Notification},
    ledger::{Arrival, Update},
    raw::{RawSlot, Timestamp},
    time::{Anchor, Mark, Segment},
};
use std::{boxed::Box, vec, vec::Vec};
mod flash {
    use crate as atomfast_gateway;
    include!("../../tests/support/flash.rs");
}
#[test]
fn first_overflow_binds_source_and_event_in_one_root() {
    let mut chip = flash::Chip::default();
    let mut media = Media::new(&mut chip).unwrap();
    let binding = Binding {
        target: [0; 24],
        database_generation: 0,
        revision: 1,
        medium: [3; 16],
    };
    let volume = Volume {
        instance: flash::ID,
        board: [2; 6],
        accounting_area: Some([21; 24]),
        binding,
    };
    let (mut d, mut map, mut p) = ([0; DESCRIPTOR], [0; 4096], [0; 4096]);
    volume.prepare(&mut media, &mut d, &mut p).unwrap();
    let mut store = Store::mount(&mut media, flash::FMT, flash::ID, &mut p, |_| true).unwrap();
    Boot::begin(&mut store, 1, &mut d, &mut p).unwrap();
    let mut o = Observer::new(
        Box::leak(vec![0; RING_BYTES].into_boxed_slice()),
        flash::ID,
        1,
        1,
    )
    .unwrap();
    assert!(o.set_board(volume.board) && o.enable(2) && live::install(o));
    let session = Session {
        device: 0x010203040506,
        selection: 1,
        connection: 1,
    };
    let pending = Pending {
        observed: 0,
        ticket: 1,
        at_us: 20,
        session,
        record: Record::Overflow {
            callbacks: 2,
            saturated: false,
            control_lost: true,
        },
    };
    for _ in 0..2 {
        assert!(!store
            .record_ingress(pending, false, 2, 1, &mut d, &mut map, &mut p)
            .unwrap());
        assert_eq!(store.generation(), 3);
    }
    let mut tx = vec![0; TX_BYTES];
    let n = live::page(1, 0, 30, &mut tx, || (31, 3)).unwrap();
    assert_eq!(tx[104], 0);
    assert_eq!(n, 128 + 2 * 512);
    let s = &tx[128..640];
    let e = &tx[640..n];
    assert_eq!((s[114], s[116], s[124]), (6, 1, 40));
    assert_eq!(&s[256..264], &session.device.to_le_bytes());
    assert_eq!(&s[296..303], &[1, 2, 2, 2, 2, 2, 2]);
    assert_eq!((e[114], e[115], e[124]), (3, 5, 78));
    assert_eq!(&s[16..24], &e[16..24]);
    assert_eq!(&s[96..100], &e[376..380]);
    assert_eq!(
        &e[256..448],
        &store.event(1, &mut d, &mut map, &mut p).unwrap()
    );
    assert_eq!(crate::registration::last(&d, flash::ID, 1), Some(0));
}
#[test]
fn staged_replacement_then_refinement() {
    scenario(false)
}
#[test]
fn mismatched_interval_keeps_raw_and_rejects_observation() {
    scenario(true)
}
fn scenario(corrupt: bool) {
    let mut chip = flash::Chip::default();
    let mut media = Media::new(&mut chip).unwrap();
    let binding = Binding {
        target: [0; 24],
        database_generation: 0,
        revision: 1,
        medium: [3; 16],
    };
    let volume = Volume {
        instance: flash::ID,
        board: [2; 6],
        accounting_area: Some([21; 24]),
        binding,
    };
    let (mut d, mut map, mut p) = ([0; DESCRIPTOR], [0; 4096], [0; 4096]);
    volume.prepare(&mut media, &mut d, &mut p).unwrap();
    let mut store = Store::mount(&mut media, flash::FMT, flash::ID, &mut p, |_| true).unwrap();
    let boot = Boot::begin(&mut store, 1, &mut d, &mut p).unwrap();
    let mut o = Observer::new(
        Box::leak(vec![0; RING_BYTES].into_boxed_slice()),
        flash::ID,
        1,
        1,
    )
    .unwrap();
    assert!(o.set_board(volume.board) && o.enable(2) && live::install(o));
    let session = Session {
        device: 0x010203040506,
        selection: 1,
        connection: 1,
    };
    live::route(1, session.device, 1, 1, 2);
    let mut previous = None;
    let export = |name: &str, data: &[u8]| {
        if let Some(path) = std::env::var_os("AF_F1_REPLACE_DIR") {
            std::fs::write(std::path::Path::new(&path).join(name), data).unwrap()
        }
    };
    for seq in 1..=2 {
        let now = seq * 1_000_000;
        let payload = [
            0,
            0xee,
            0xee,
            0xe1,
            0x3c,
            7,
            0x7a,
            0xba,
            0x3d,
            37 + seq as u8,
            0,
            0x40,
            0x19,
        ];
        let observed = live::input(now, session, 4, 0, true, &payload, || now);
        let value = decoder::decode(
            Some(session),
            Notification {
                session,
                service: decoder::SERVICE,
                characteristic: decoder::CHARACTERISTIC,
                version: 1,
                payload: &payload,
            },
        )
        .unwrap();
        let reading = Reading {
            session,
            at_us: now,
            value,
        };
        let pending = Pending {
            observed,
            ticket: seq,
            at_us: now,
            session,
            record: Record::Update(Update {
                gap_after: None,
                arrival: Arrival::Reading(reading, None),
            }),
        };
        let first = seq == 1;
        // Force a victim at slot zero, without changing production placement.
        let place = Reservation {
            interruption: None,
            current: [None; SLOTS],
            choice: Choice {
                page: 0,
                index: 0,
                reason: if first { Reason::Free } else { Reason::Own },
            },
            expected: if first {
                Status::EMPTY
            } else {
                Status {
                    state: State::Ready,
                    card: false,
                    internal: true,
                    correction: true,
                }
            },
            displaced: previous,
            generation: store.generation(),
            instance: flash::ID,
            binding,
        };
        let fields = Raw {
            dictionary_revision: 1,
            source_revision: 1,
            source_id: 1,
            config_revision: 1,
            timestamp: Timestamp::Unknown,
            interval_us: if first { 0 } else { 1_000_000 },
            sample_flags: 0,
            valid: true,
        };
        let plan = place
            .stage_raw(
                &mut store,
                session,
                &boot,
                fields,
                &mut d,
                &mut p,
                |_, _, _| true,
                None,
            )
            .unwrap();
        let slot = RawSlot::from_reading(plan.meta, &reading)
            .encode(&reading)
            .unwrap();
        store
            .commit(
                plan.generation,
                &[Edit {
                    page: 0,
                    index: 0,
                    change: if first {
                        Change::Insert
                    } else {
                        Change::Replace
                    },
                    slot: &slot,
                }],
                plan.descriptor,
                |_| true,
                &mut p,
            )
            .unwrap();
        if !first && corrupt {
            let mut wrong = store.f1_staged_loss(0, plan.descriptor, &mut p).unwrap();
            wrong.basis ^= 8;
            assert!(wrong.encode().is_some());
            records::loss(store.generation(), 0, 0, None, wrong);
        }
        let before = records::raw(
            &mut store,
            &plan,
            pending,
            &slot,
            &mut p,
            (Some(&mut map), place.choice.reason, place.expected.word()),
        );
        store.restore(&mut p).unwrap();
        store.active_descriptor(&mut p).unwrap();
        let root = records::Root::checked(&p);
        store.read_page(0, &mut p).unwrap();
        if !first && corrupt {
            assert!(before.is_none());
            assert_eq!(&p[64..256], &slot);
            live::finish(observed, now, store.generation(), 0, Some(plan.meta));
            let mut tx = vec![0; TX_BYTES];
            let n = live::page(1, 0, now + 1, &mut tx, || (now + 2, store.generation())).unwrap();
            assert_ne!(tx[104] & 4, 0);
            assert_eq!(u64::from_le_bytes(tx[88..96].try_into().unwrap()), 1);
            assert!(tx[128..n]
                .chunks_exact(512)
                .all(|e| !matches!(e[114], 5 | 8)));
            export("afo1-mismatch.bin", &tx[..n]);
            return;
        }
        records::copy_back(before.expect("checked RAW including victim"), root, &p, now);
        live::finish(observed, now, store.generation(), 0, Some(plan.meta));
        previous = Some(slot);
    }
    let mut pages = vec![PageSummary::default(); PAGES];
    let mut directory = Directory::start(&store, binding, &mut pages).unwrap();
    while !directory
        .rebuild(&mut store, &mut d, &mut map, &mut p)
        .unwrap()
    {}
    let boundary = Boundary::boot(volume.instance, 1);
    let end = 2_000_500;
    let evidence = Evidence {
        source_index: 1,
        binding: Clock {
            dictionary_revision: 2,
            boundary,
            origin: Origin::Ntp,
            quality: Quality::Ntp,
            confirmed: true,
            anchor: Anchor {
                id: 3,
                revision: 4,
                at: Mark {
                    mono_us: 2_000_000,
                    ..boundary.first
                },
                utc_us: 100,
                valid_from_us: 0,
                valid_to_us: end,
                segment: Some(Segment {
                    start_us: 0,
                    end_us: end,
                    jump_epoch: 0,
                }),
                anchor_error_us: Some(2),
                drift_ppm: Some(1),
            },
        },
    };
    let index = directory
        .save_clock(&mut store, evidence, (boundary, end), &mut d, &mut p)
        .unwrap();
    let place = directory
        .reserve_raw(
            &mut store,
            [status::SLOTS as u32, 0, 0],
            &mut d,
            &mut map,
            &mut p,
        )
        .unwrap();
    let corrected = directory
        .refine(
            &mut store,
            &place,
            0,
            &previous.unwrap(),
            index,
            &mut d,
            &mut p,
            |_, _, _, _| true,
            |_| true,
        )
        .unwrap();
    assert_eq!(
        atomfast_core::raw::decode(&corrected).unwrap().meta.version,
        2
    );
    let mut tx = vec![0; TX_BYTES];
    let n = live::page(1, 0, 3_000_000, &mut tx, || (3_000_001, store.generation())).unwrap();
    assert_eq!(tx[104], 0);
    assert_eq!(core::mem::size_of::<Observer<'_>>() <= 4096, true);
    assert_eq!(
        tx[128..n]
            .chunks_exact(512)
            .map(|e| e[114])
            .collect::<Vec<_>>(),
        [1, 6, 3, 9, 2, 1, 6, 6, 6, 6, 6, 6, 6, 6, 8, 5, 3, 9, 2, 6, 4, 9]
    );
    export("afo1-replace.bin", &tx[..n]);
}
