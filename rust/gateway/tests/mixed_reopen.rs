#[path = "support/flash.rs"]
mod flash;

use atomfast_core::{
    channel::{Channel::*, Source},
    raw::Timestamp,
};
use atomfast_gateway::{
    afm_store::{batch::BootBuffers, status, Store, DESCRIPTOR},
    catalog::environment::Environment,
    discovery::{Gateway, Input, Scanner},
    media::{Flash, Media, Partition, PAGE},
    placement::{Directory, PageSummary, PAGES},
    poll::{self, record::Context, Sensor},
    registration::{self, Boot},
    runtime::{Buffer, Cycle, LocalProfile, Owner},
    selection_record, settings,
    volume::Volume,
    wifi_record,
};
use flash::{Chip, FMT, ID};
const TARGETS: [u32; 3] = [50000, 20000, 27965];
const V: Volume = Volume {
    accounting_area: Some([21; 24]),
    board: [2; 6],
    instance: ID,
    binding: status::Binding {
        target: [0; 24],
        database_generation: 0,
        revision: 1,
        medium: [3; 16],
    },
};
const PEER: Peer = Peer {
    address: [1, 2, 3, 4, 5, 6],
    address_type: 0,
};

// The test selects a specific peer. Scanning for a replacement is a failure.
struct NoScan;
impl Scanner for NoScan {
    fn configure(&mut self, _: u32) -> bool {
        panic!("unexpected scan")
    }
    fn start(&mut self) -> bool {
        panic!("unexpected scan")
    }
    fn stop(&mut self) -> bool {
        panic!("unexpected scan")
    }
    fn next(&mut self) -> Option<Input> {
        None
    }
}
use atomfast_core::decoder::{Notification, Session, CHARACTERISTIC, SERVICE};
use atomfast_gateway::{
    ble::Receiver,
    config::Selection,
    gatt::{Client, Peer},
    radio_task::{Driver, Signal, Task},
};
struct Radio(Option<Session>, u64);
impl Driver for Radio {
    type Error = ();
    fn start(&mut self, _: &Receiver, s: Session, _: Peer, _: Client) -> Result<(), ()> {
        self.0 = Some(s);
        Ok(())
    }
    fn close(&mut self, _: Session) -> Result<bool, ()> {
        panic!()
    }
    fn poll(&mut self, rx: &mut Receiver) -> Result<Signal, ()> {
        let session = self.0.unwrap();
        if self.1 == 0 {
            assert!(rx.subscribed(session));
            self.1 = 1;
            return Ok(Signal::Subscribed);
        }
        self.1 += 2_000_000;
        let update = rx
            .notify(
                self.1,
                Notification {
                    session,
                    service: SERVICE,
                    characteristic: CHARACTERISTIC,
                    version: 1,
                    payload: &[0; 13],
                },
            )
            .unwrap();
        Ok(Signal::Update(update, self.1))
    }
}
fn run(
    chip: impl Flash<Error = ()>,
    boot: u64,
    records: u32,
    append: bool,
) -> Result<(), atomfast_gateway::placement::Failure<()>> {
    let mut media = Media::new(chip).unwrap();
    let (mut d, mut m, mut p) = ([0; DESCRIPTOR], [0; PAGE], [0; PAGE]);
    let mut bytes = wifi_record::initial();
    if boot == 1 {
        V.prepare(&mut media, &mut d, &mut p).unwrap();
        assert!(selection_record::encode(
            &mut bytes,
            Selection {
                revision: 1,
                device: Some(PEER.device())
            },
            Some(PEER)
        ));
        settings::commit(&mut media, 0, &bytes, &mut p).unwrap();
    }
    let active = settings::load(&mut media, &mut p, Some(&mut bytes))
        .unwrap()
        .unwrap();
    let task = Task::restore(Radio(None, 0), active.selection, active.peer).unwrap();
    let mut startup = Owner::attach(Gateway::new(task, NoScan), media, Some(active)).unwrap();
    let mut pages = vec![PageSummary::default(); PAGES];
    let mut owner = startup.open_local_with_delivery(
        V,
        &mut pages,
        &mut d,
        &mut m,
        &mut p,
        Some(BootBuffers {
            pair: &mut [[0; PAGE]; 2],
            patches: &mut std::array::from_fn(|_| status::Patch {
                slot: 0,
                expected: status::Status::EMPTY,
                next: status::Status::EMPTY,
            }),
        }),
    )?;
    assert_eq!(owner.boot(), boot);
    assert_eq!(owner.local_records(), records);
    if append {
        let profile = LocalProfile {
            first_dictionary: 1,
            event_dictionary: 2,
            targets: TARGETS,
        };
        for t in [0, 1, 2_000_001] {
            let c = owner
                .local_cycle(
                    t,
                    Buffer::Scratch(&mut bytes),
                    profile,
                    &mut d,
                    &mut m,
                    &mut p,
                )
                .unwrap();
            if t > 1 {
                assert!(matches!(c, Cycle::Reading(..)), "{c:?}");
            }
        }
        assert_eq!(owner.local_records(), records + 1);
    }
    Ok(())
}

fn mixed() -> Chip {
    samples(1, 1)
}
fn samples(count: u8, distinct: u8) -> Chip {
    let mut chip = Chip::default();
    run(&mut chip, 1, 0, true).unwrap();
    let mut media = Media::new(&mut chip).unwrap();
    let (mut d, mut m, mut p) = ([0; DESCRIPTOR], [0; PAGE], [0; PAGE]);
    let mut store = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
    let g = store.generation();
    let boot = Boot::begin(&mut store, g, &mut d, &mut p).unwrap();
    let mut indices = vec![];
    for i in 0..distinct {
        let env = Environment {
            binding: poll::Binding {
                sensor: Sensor::IndoorSht45,
                identity: 0xbeef_1234 + u64::from(i),
                period_us: 5_000_000.try_into().unwrap(),
            },
            stream: 41 + u32::from(i),
            humidity_first: false,
            revision: 1,
            config_revision: 1,
            dictionary_revision: 3 + u64::from(i),
        };
        let index = store
            .save_environment(store.generation(), env, &mut d, &mut p)
            .unwrap();
        indices.push((index, env));
    }
    let mut pages = vec![PageSummary::default(); PAGES];
    let mut dir = Directory::start(&store, V.binding, &mut pages).unwrap();
    while !dir.rebuild(&mut store, &mut d, &mut m, &mut p).unwrap() {}
    for n in 0..count {
        let i = n % distinct;
        let (index, env) = indices[usize::from(i)];
        let ctx = Context {
            binding: env.binding,
            revision: 1,
            source: Source {
                instance: ID,
                stream: 41 + u32::from(i),
            },
            channels: &[Temperature, Humidity],
            dictionary_index: index,
            config_revision: 1,
            seq: 1 + u64::from(n / distinct),
            registration_order: 2 + u64::from(n),
            boot: 2,
            read_us: 10006 + u64::from(n) * 5_000_000,
            timestamp: Timestamp::Unknown,
            correction_revision: 0,
            corrections: None,
        };

        let mut b = [0; 192];
        b[..24].copy_from_slice(&ID);
        b[24] = 3;
        b[28..32].copy_from_slice(&ctx.dictionary_index.to_le_bytes());
        b[32..36].copy_from_slice(&ctx.source.stream.to_le_bytes());
        b[36] = 1;
        b[40] = 1 + n / distinct;
        b[48] = 2 + n;
        b[56] = 2;
        b[64..72].copy_from_slice(&ctx.read_us.to_le_bytes());
        b[80..88].copy_from_slice(&ctx.config_revision.to_le_bytes());
        b[93] = 1;
        b[94] = 64;
        b[96] = 3;
        for (dst, n) in b[104..136].chunks_exact_mut(8).zip([25f64, 25., 69., 69.]) {
            dst.copy_from_slice(&n.to_le_bytes());
        }
        dir.append_environment(
            &mut store,
            &boot,
            &b,
            TARGETS,
            |_, _| Some(ctx),
            &mut d,
            &mut m,
            &mut p,
        )
        .unwrap();
    }
    chip
}

#[test]
fn reopen_and_continue_plus2_after_environment() {
    let mut chip = mixed();
    run(&mut chip, 3, 2, true).unwrap();
    run(&mut chip, 4, 3, false).unwrap();
    let mut media = Media::new(&mut chip).unwrap();
    let mut p = [0; PAGE];
    let mut store = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
    let root = store.active_descriptor(&mut p).unwrap();
    assert_eq!(registration::last(root, ID, 1), Some(2));
    assert_eq!(registration::last(root, ID, 41), Some(1));
    store.read_page(0, &mut p).unwrap();
    assert_eq!(p[256 + 24], 3);
    let raw = atomfast_core::raw::decode(&p[448..640]).unwrap();
    assert_eq!((raw.meta.seq, raw.meta.boot, raw.meta.session), (2, 3, 2));
    assert!(raw.meta.registration_order > 2);
}

// A storage fixture with internally consistent CRCs, including both root
// mappings. A read must reach the semantic checks, not fail on a torn page.
fn tamper(chip: &mut Chip, change: impl Fn(&mut [u8])) {
    use atomfast_core::afm::page_crc;
    let mut crc = None;
    for page in chip
        .pages
        .values_mut()
        .filter(|p| &p[..4] == b"AFM1" && p[256 + 24] == 3)
    {
        change(&mut page[256..448]);
        let value = page_crc(page).to_le_bytes();
        page[60..64].copy_from_slice(&value);
        assert_eq!(FMT.validate(page).unwrap().used, 2);
        if let Some(old) = crc.replace(value) {
            assert_eq!(old, value);
        }
    }
    let mut roots = 0;
    for page in chip.pages.values_mut().filter(|p| &p[..4] == b"M1RT") {
        assert_eq!(page[40..42], [0; 2]);
        page[42..46].copy_from_slice(&crc.unwrap());
        let value = page_crc(page).to_le_bytes();
        page[60..64].copy_from_slice(&value);
        roots += 1;
    }
    assert_eq!(roots, 2);
    let mut media = Media::new(chip).unwrap();
    let mut p = [0; PAGE];
    let mut store = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
    assert!(!store.uncertain());
    store.read_page(0, &mut p).unwrap();
}

#[test]
fn incompatible_local_context_stops_before_writing() {
    let original = mixed();
    let cases: &[fn(&mut [u8])] = &[
        |b| b[28..32].copy_from_slice(&u32::MAX.to_le_bytes()),
        |b| b[28..32].copy_from_slice(&1u32.to_le_bytes()), // raw source
        |b| b[32] = 42,                                     // unknown stream
        |b| b[32] = 1,                                      // registered, wrong source
        |b| b[0] ^= 1,                                      // foreign instance
        |b| b[36] = 2,                                      // unsupported format
        |b| b[40] = 2,                                      // past stream high-water mark
        |b| b[48] = 3,                                      // past registration order
        |b| b[56] = 3,                                      // future boot
        |b| b[64..72].fill(0),
        |b| b[80] = 2, // wrong settings revision
        |b| {
            b[72..80].copy_from_slice(&1_800_000_000_000_000i64.to_le_bytes());
            b[88] = 1;
            b[92] = 1;
        },
        |b| b[112] ^= 1, // corrected value disagrees with the raw value
    ];
    for (n, change) in cases.iter().enumerate() {
        let mut chip = original.clone();
        tamper(&mut chip, change);
        let before = chip.n;
        assert!(run(&mut chip, 3, 2, false).is_err(), "case {n}");
        assert_eq!(chip.n, before, "case {n}");
    }
}

#[test]
fn unproved_status_stops_before_writing() {
    let original = mixed();
    for flag in 0..3 {
        let mut chip = original.clone();
        let mut media = Media::new(&mut chip).unwrap();
        let mut p = [0; PAGE];
        let mut d = [0; DESCRIPTOR];
        let mut store = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
        let expected = store.status(V.binding, 1, true, &mut d, &mut p).unwrap();
        let mut next = expected;
        match flag {
            0 => next.correction = false,
            1 => next.card = true,
            _ => next.state = status::State::Stored,
        }
        store
            .apply_status(
                store.generation(),
                V.binding,
                &[status::Patch {
                    slot: 1,
                    expected,
                    next,
                }],
                &mut d,
                &mut p,
            )
            .unwrap();
        assert_eq!(
            store.status(V.binding, 1, true, &mut d, &mut p).unwrap(),
            next
        );
        let before = chip.n;
        assert!(run(&mut chip, 3, 2, false).is_err());
        assert_eq!(chip.n, before);
    }
}

struct Count<'a>(&'a mut Chip, &'a mut usize);
impl Flash for Count<'_> {
    type Error = ();
    fn check_s1(&mut self, size: u32, p: Partition) -> Result<(), ()> {
        self.0.check_s1(size, p)
    }
    fn read(&mut self, p: Partition, offset: u32, dst: &mut [u8]) -> Result<(), ()> {
        self.0.read(p, offset, dst)?;
        if dst.starts_with(b"M1SC") {
            *self.1 += 1;
        }
        Ok(())
    }
    fn erase_sector(&mut self, p: Partition, offset: u32) -> Result<(), ()> {
        self.0.erase_sector(p, offset)
    }
    fn program(&mut self, p: Partition, offset: u32, src: &[u8]) -> Result<(), ()> {
        self.0.program(p, offset, src)
    }
}

#[test]
fn four_alternating_dictionary_indices_are_read_once_each() {
    let reads = |n: u8| {
        let mut chip = samples(n, 4);
        let mut count = 0;
        run(Count(&mut chip, &mut count), 3, 1 + u32::from(n), false).unwrap();
        count
    };
    let first = reads(4);
    assert!(first > 0);
    assert_eq!(reads(20), first);
}
