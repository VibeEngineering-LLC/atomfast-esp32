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
use atomfast_gateway::{
    poll::turn::{Action, Adapter, Reply},
    poll::{sht45, Request},
    registration,
    runtime::environment::{Outcome, Permit, Poller},
};
use std::{cell::Cell, task::Poll};

#[derive(Default)]
struct Sensors {
    old: Option<Request>,
    hold: bool,
    cancelled: std::rc::Rc<Cell<bool>>,
    replay: bool,
}
impl Adapter for Sensors {
    fn start(&mut self, r: Request, _: u8, a: Action) -> bool {
        assert!(matches!(
            a,
            Action::Sht45(sht45::Action::Write(_) | sht45::Action::ReadSix)
        ));
        if r.binding.sensor == Sensor::IndoorSht45 && self.old.is_none() {
            self.old = Some(r);
        }
        true
    }
    fn poll(&mut self, r: Request) -> Poll<Reply<'_>> {
        if self.hold && r.binding.sensor == Sensor::OutdoorSht45 && r.started_us == 2_000_009 {
            return Poll::Pending;
        }
        let token = if self.replay && r.binding.sensor == Sensor::IndoorSht45 {
            self.old.unwrap()
        } else {
            r
        };
        Poll::Ready(match r.started_us - 1_990_000 {
            0 | 4 | 10007 => Reply::Ack(token, None),
            2 | 10009 => Reply::Data(token, None, &[0xbe, 0xef, 0x92, 0x12, 0x34, 0x37]),
            10005 => Reply::Data(token, None, &[0x66, 0x66, 0x93, 0x99, 0x99, 0xbe]),
            _ => panic!(),
        })
    }
    fn cancel(&mut self, r: Request) {
        assert_eq!(r.binding.sensor, Sensor::OutdoorSht45);
        assert_eq!(r.revision, u64::MAX);
        assert!(!self.cancelled.replace(true));
    }
}
fn row(i: u32) -> Environment {
    Environment {
        binding: poll::Binding {
            sensor: if i == 1 {
                Sensor::IndoorSht45
            } else {
                Sensor::OutdoorSht45
            },
            identity: 0xbeef1234,
            period_us: 5_000_000.try_into().unwrap(),
        },
        revision: if i == 2 { u64::MAX } else { 1 },
        config_revision: 1,
        stream: 40 + i,
        humidity_first: false,
        dictionary_revision: 2 + u64::from(i),
    }
}
use atomfast_gateway::media::{Flash, Partition};
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Fault {
    NoFault,
    FirstBody,
    SecondBody,
    BeforeRegistration,
    AfterCopyBack,
    AwaitRootRead,
}
use Fault::*;
struct Cut<'a>(&'a mut Chip, &'a Cell<Fault>);
impl Flash for Cut<'_> {
    type Error = ();
    fn check_s1(&mut self, n: u32, p: Partition) -> Result<(), ()> {
        self.0.check_s1(n, p)
    }
    fn read(&mut self, p: Partition, o: u32, b: &mut [u8]) -> Result<(), ()> {
        if self.1.get() == BeforeRegistration || (self.1.get() == AwaitRootRead && b.len() == PAGE)
        {
            self.1.set(NoFault);
            return Err(());
        }
        self.0.read(p, o, b)
    }
    fn erase_sector(&mut self, p: Partition, o: u32) -> Result<(), ()> {
        self.0.erase_sector(p, o)
    }
    fn program(&mut self, p: Partition, o: u32, b: &[u8]) -> Result<(), ()> {
        self.0.program(p, o, b)?;
        let slot = match self.1.get() {
            FirstBody => 256,
            SecondBody => 448,
            AfterCopyBack if &b[..6] == b"M1RT\x01\x00" => {
                // Media::verify reads 256-byte chunks. Fail the full root read
                // only after Store::restore has returned success.
                self.1.set(AwaitRootRead);
                return Ok(());
            }
            _ => return Ok(()),
        };
        if b[slot..slot + 24] == ID && b[slot + 24] == 3 {
            self.1.set(NoFault);
            Err(())
        } else {
            Ok(())
        }
    }
}
fn run(
    chip: &mut Chip,
    prior: Option<Poller<Sensors>>,
    replay: bool,
    fail: Fault,
) -> Poller<Sensors> {
    let cut = Cell::new(NoFault);
    let mut media = Media::new(Cut(chip, &cut)).unwrap();
    let (mut d, mut m, mut p) = ([0; DESCRIPTOR], [0; PAGE], [0; PAGE]);
    let mut bytes = wifi_record::initial();
    if prior.is_none() {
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
        for i in 1..=2 {
            assert_eq!(
                store.save_environment(store.generation(), row(i), &mut d, &mut p),
                Ok(i)
            );
        }
    }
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
    let cancelled = std::rc::Rc::new(Cell::new(false));
    let mut buses = owner
        .environment(Sensors {
            hold: fail == BeforeRegistration,
            cancelled: cancelled.clone(),
            replay,
            ..Default::default()
        })
        .unwrap();
    assert!(owner.environment(Sensors::default()).is_none());
    if let Some(mut stale) = prior {
        assert_eq!(owner.boot(), 2);
        assert_eq!(owner.local_records(), 3);
        assert!(owner
            .poll_environment(&mut stale, 5_000_000, TARGETS, &mut d, &mut m, &mut p)
            .is_err());
    }
    assert!(owner
        .enable_environment(&mut buses, 0, 2, row(1), Permit::Sht45, &mut d, &mut p)
        .is_err());
    for i in 1..=2 {
        owner
            .enable_environment(&mut buses, 0, i, row(i), Permit::Sht45, &mut d, &mut p)
            .unwrap();
    }
    let profile = LocalProfile {
        first_dictionary: 1,
        event_dictionary: 2,
        targets: TARGETS,
    };
    for t in [0, 1] {
        owner
            .local_cycle(
                t,
                Buffer::Scratch(&mut bytes),
                profile,
                &mut d,
                &mut m,
                &mut p,
            )
            .unwrap();
    }
    let n = owner.local_records() + 1;
    for now in [0, 1, 2, 3, 4, 5, 10005, 10006, 10007, 10008, 10009, 10010] {
        if now == 10005 {
            let event = owner
                .local_cycle(
                    2_000_001,
                    Buffer::Scratch(&mut bytes),
                    profile,
                    &mut d,
                    &mut m,
                    &mut p,
                )
                .unwrap();
            assert!(matches!(event, Cycle::Reading(..)));
        }
        if now == 10010 {
            cut.set(fail);
        }
        let tick =
            owner.poll_environment(&mut buses, 1_990_000 + now, TARGETS, &mut d, &mut m, &mut p);
        if now < 10010 {
            if replay && now == 3 {
                assert!(matches!(tick.unwrap(), [Some(Outcome::Rejected(..)), None]));
            } else {
                assert_eq!(tick.unwrap(), [None, None]);
            }
        } else if fail == BeforeRegistration {
            assert!(tick.is_err());
            assert_eq!(cut.get(), NoFault);
            assert!(buses.pending()[0].is_some() && buses.pending()[1].is_none());
            assert!(cancelled.get());
            assert!(!owner.environment_recovery_required());
            assert!(owner
                .poll_environment(&mut buses, 3_000_000, TARGETS, &mut d, &mut m, &mut p)
                .is_err());
            assert!(matches!(
                owner.local_cycle(
                    4_000_001,
                    Buffer::Scratch(&mut bytes),
                    profile,
                    &mut d,
                    &mut m,
                    &mut p
                ),
                Ok(Cycle::Reading(..))
            ));
            assert_eq!(owner.local_records(), n + 1);
            return buses;
        } else if fail != NoFault {
            assert!(tick.is_err());
            assert_eq!(cut.get(), NoFault);
            assert!(buses.pending()[1].is_some());
            assert_eq!(buses.pending()[0].is_some(), fail != SecondBody);
            assert_eq!(buses.completed()[0].is_some(), fail == SecondBody);
            assert_eq!(owner.local_records(), n + u32::from(fail == SecondBody));
            assert!(buses.attempted().is_some());
            assert!(owner.environment_recovery_required());
            assert!(owner
                .poll_environment(&mut buses, 10_000_000, TARGETS, &mut d, &mut m, &mut p)
                .is_err());
            assert!(owner
                .local_cycle(
                    10_000_000,
                    Buffer::Scratch(&mut bytes),
                    profile,
                    &mut d,
                    &mut m,
                    &mut p
                )
                .is_err());
            return buses;
        } else {
            let [a, b] = tick.unwrap();
            assert_eq!(a.is_some(), !replay);
            assert!(matches!(b, Some(Outcome::Stored { stream: 42, .. })));
            assert_eq!(owner.local_records(), n + if replay { 1 } else { 2 });
        }
    }
    assert_eq!(
        owner
            .poll_environment(&mut buses, 2_000_010, TARGETS, &mut d, &mut m, &mut p)
            .unwrap(),
        [None, None]
    );
    buses
}
#[test]
fn mixed_boot_order_and_reopen() {
    let mut chip = Chip::default();
    let prior = run(&mut chip, None, false, NoFault);
    run(&mut chip, Some(prior), false, NoFault);
    let mut media = Media::new(&mut chip).unwrap();
    let mut p = [0; PAGE];
    let mut store = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
    let root = store.active_descriptor(&mut p).unwrap();
    for s in [1, 41, 42] {
        assert_eq!(registration::last(root, ID, s), Some(2));
    }
    // Reboot opens an ingress gap (order 4), BLE closes it after readback (6).
    assert_eq!(registration::last(root, ID, 8), Some(2));
    assert_eq!(registration::read(root, ID).unwrap().order, 8);
    store.read_page(0, &mut p).unwrap();
    for (i, b) in p[64..].chunks_exact(192).take(6).enumerate() {
        let wide = |k| u64::from_le_bytes(b[k..k + 8].try_into().unwrap());
        assert_eq!(wide(48), [1, 2, 3, 5, 7, 8][i]);
        assert_eq!(wide(40), 1 + i as u64 / 3);
        assert_eq!(wide(56), 1 + i as u64 / 3);
        assert_eq!(b[24], if i % 3 == 0 { 1 } else { 3 });
        if i % 3 != 0 {
            assert_eq!(wide(64), 2_000_006);
            assert_eq!(wide(72), 0);
            assert_eq!(b[92], 0);
        }
    }
}
#[test]
fn stale_token_does_not_block_external_bus() {
    run(&mut Chip::default(), None, true, NoFault);
}
#[test]
fn failed_first_publication_retains_both_events_and_stops() {
    run(&mut Chip::default(), None, false, FirstBody);
}

#[test]
fn failed_second_publication_keeps_first_receipt_and_second_event() {
    run(&mut Chip::default(), None, false, SecondBody);
}

#[test]
fn read_failure_before_registration_cancels_pending_bus_but_preserves_ble() {
    run(&mut Chip::default(), None, false, BeforeRegistration);
}

#[test]
fn lost_readback_after_copy_back_requires_recovery_even_with_settled_root() {
    let mut chip = Chip::default();
    let poller = run(&mut chip, None, false, AfterCopyBack);
    let mut media = Media::new(&mut chip).unwrap();
    let mut p = [0; PAGE];
    let mut store = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
    assert!(!store.staged() && !store.uncertain());
    let root = store.active_descriptor(&mut p).unwrap();
    assert_eq!(registration::last(root, ID, 41), Some(1));
    assert_eq!(registration::last(root, ID, 42), Some(0));
    store.read_page(0, &mut p).unwrap();
    assert_eq!(poller.attempted().unwrap(), &p[256..448]);
}
