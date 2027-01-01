#[path = "support/flash.rs"]
mod flash;

use atomfast_gateway::{
    afm_store::{batch::BootBuffers, status, Store, DESCRIPTOR},
    catalog::environment::Environment,
    discovery::{Gateway, Input, Scanner},
    media::{Media, PAGE},
    placement::{PageSummary, PAGES},
    poll::{self, Sensor},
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
        target: [1; 24],
        database_generation: 3,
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
use atomfast_core::{
    exchange::{Attempt, Operation, HEADER, ROW},
    fragment::WIDTH,
};
use atomfast_gateway::{
    afm_store::batch::Scratch,
    cold::dispatch::{Channel, FlushBuffers, Route},
};

#[test]
fn environment_before_raw_does_not_take_its_manifest_or_confirmation() {
    let mut chip = Chip::default();
    let mut media = Media::new(&mut chip).unwrap();
    let (mut d, mut m, mut p) = ([0; DESCRIPTOR], [0; PAGE], [0; PAGE]);
    let mut bytes = wifi_record::initial();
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
    let mut store = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
    let env = Environment {
        binding: poll::Binding {
            sensor: Sensor::IndoorSht45,
            identity: 0xbeef_1234,
            period_us: 5_000_000.try_into().unwrap(),
        },
        stream: 41,
        humidity_first: false,
        revision: 1,
        config_revision: 1,
        dictionary_revision: 3,
    };
    assert_eq!(
        store.save_environment(store.generation(), env, &mut d, &mut p),
        Ok(1)
    );
    let active = settings::load(&mut media, &mut p, Some(&mut bytes))
        .unwrap()
        .unwrap();
    let task = Task::restore(Radio(None, 0), active.selection, active.peer).unwrap();
    let mut startup = Owner::attach(Gateway::new(task, NoScan), media, Some(active)).unwrap();
    let mut pages = vec![PageSummary::default(); PAGES];
    let mut owner = startup
        .open_local_with_delivery(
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
        )
        .unwrap();
    let mut storage = [[0; 1024]; 2];
    let g = owner.next_delivery_generation();
    assert!(owner.raw_profile(&mut p).is_err());
    assert!(owner.dependencies(1, &mut storage, &mut p).is_err());
    assert_eq!(g, owner.next_delivery_generation());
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
    let profile = owner.raw_profile(&mut p).unwrap();
    assert_eq!(profile.first.device, PEER.device());
    assert_eq!(profile.first.dictionary_revision, 4);
    assert!(owner.dependencies(1, &mut storage, &mut p).is_err());
    let mut buffers = FlushBuffers::new(&mut storage);
    let mut deps = owner
        .prepare_flush(&mut buffers, &mut p, 10, 4096, 10)
        .unwrap()
        .into_dependencies()
        .unwrap();
    let mut pair = [[0; PAGE]; 2];
    let mut patches = std::array::from_fn(|_| status::Patch {
        slot: 0,
        expected: status::Status::EMPTY,
        next: status::Status::EMPTY,
    });
    macro_rules! work {
        () => {
            Scratch {
                descriptor: &mut d,
                page: &mut p,
                pair: &mut pair,
                patches: &mut patches,
            }
        };
    }
    let attempt = |batch_generation| Attempt {
        target: V.binding.target,
        database_generation: 3,
        binding_revision: 1,
        worker: 0,
        session: [4; 24],
        grant: [7; 24],
        batch_generation,
        attempt: atomfast_core::loss::attempt_id(V.accounting_area.unwrap(), batch_generation)
            .unwrap(),
    };
    // Even a valid description must not pin the environment entry.
    let a = attempt(owner.next_delivery_generation().unwrap());
    let mut bytes = [0; 1024];
    let obj = profile.object(profile.first, 7, &mut bytes).unwrap();
    let mut wrong = atomfast_gateway::manifest::Transfer::new(V.binding, obj);
    let mut wire = [0xff; 4096];
    assert!(owner
        .reserve_manifest(&mut wrong, 1, a, || Some(a), &mut wire, work!())
        .is_err());
    assert!(wire.iter().all(|&byte| byte == 0));
    assert_eq!(owner.next_delivery_generation(), Some(a.batch_generation));
    for kind in [7, 8] {
        assert!(!deps.confirmed(profile.first));
        let a = attempt(owner.next_delivery_generation().unwrap());
        let n = owner
            .begin_dependencies(&mut deps, a, || Some(a), &mut wire, work!())
            .unwrap();
        let mut bytes = [0; 1024];
        let obj = profile.object(profile.first, kind, &mut bytes).unwrap();
        assert_eq!(n, HEADER + obj.count() * WIDTH);
        let mut reply = a.response_header(obj.count()).unwrap().to_vec();
        for i in 0..obj.count() {
            let part = obj.part(i as u32, Operation::Verify).unwrap();
            let k = HEADER + i * WIDTH;
            assert_eq!(wire[k..k + WIDTH], part.encode());
            let mut row = [0; ROW];
            row[..58].copy_from_slice(&part.identity());
            row[58] = 1;
            row[60..].copy_from_slice(&(i as u32).to_le_bytes());
            reply.extend(row);
        }
        owner
            .complete_dependencies(&mut deps, a, &wire[..n], Some(&reply), || Some(a), work!())
            .unwrap();
    }
    assert!(deps.confirmed(profile.first));
    let mut ch = Channel::new(0, Route::Http).unwrap();
    let a = attempt(owner.next_delivery_generation().unwrap());
    assert_eq!(
        owner
            .start_confirmed_delivery(&mut ch, &deps, a, || Some(a), work!())
            .unwrap(),
        1
    );
}
