//! M1-Б / О-4. Scripted controller callbacks and time, no network or real board.
#[path = "support/flash.rs"]
mod flash;
use atomfast_core::decoder::{Session, CHARACTERISTIC, SERVICE};
use atomfast_gateway::{
    afm_store::{batch::BootBuffers, registration, status, Store, DESCRIPTOR},
    ble::Receiver,
    ble_frame::Frame,
    config::Selection,
    discovery::{Context, Gateway, Input, Scanner, Step},
    gatt::{Client, Command, Discovery, Handles, Peer},
    http::{Access, Method, System},
    media::{Media, PAGE},
    placement::{PageSummary, PAGES},
    radio_task::{Action, Driver, Signal, Task},
    raw_writer::Receipt,
    runtime::{Buffer, Cycle, Event, LocalProfile, Owner},
    settings,
    volume::Volume,
    wifi_record,
};
use std::cell::Cell;

#[cfg(feature = "f1")]
static JOURNAL_TEST: std::sync::Mutex<()> = std::sync::Mutex::new(());
const FIRST: u64 = 1_000_000;
const LOST: u64 = FIRST + 6_010_000;
const RETURN: u64 = LOST + 100_000;
const SECOND: u64 = RETURN + 40_000_000;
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

#[derive(Clone, Copy)]
enum Callback {
    Idle,
    Subscribe,
    Packet(u8),
    #[cfg(feature = "f1")]
    Malformed(usize),
    Replay,
    End,
}

struct Radio<'a> {
    input: &'a Cell<(u64, Callback)>,
    allowed: &'a Cell<bool>,
    live: Option<(Session, Client)>,
    expected: Peer,
    prior: Option<Frame>,
    #[cfg(feature = "f1")]
    observed: u64,
}

impl Driver for Radio<'_> {
    type Error = ();
    #[cfg(feature = "f1")]
    fn take_observation(&mut self) -> u64 {
        std::mem::take(&mut self.observed)
    }
    fn start(&mut self, rx: &Receiver, s: Session, peer: Peer, c: Client) -> Result<(), ()> {
        assert!(self.allowed.get(), "connection before user choice");
        assert!(peer == self.expected && rx.owns(s) && c.owns(s, peer));
        assert!(self.live.replace((s, c)).is_none());
        Ok(())
    }
    fn close(&mut self, _: Session) -> Result<bool, ()> {
        panic!("unexpected close")
    }

    fn poll(&mut self, rx: &mut Receiver) -> Result<Signal, ()> {
        let (now, event) = self.input.get();
        let (s, client) = self.live.as_mut().unwrap();
        let s = *s;
        Ok(match event {
            Callback::Idle => Signal::Idle,
            Callback::End => {
                let timer = client
                    .schedule_after_end(rx, s, client.connection(), now)
                    .unwrap();
                self.live = None;
                Signal::Released(Some(timer))
            }
            Callback::Subscribe => {
                // The native connection ID and handles are deliberately reused.
                assert_eq!(client.opened(s, self.expected, 1), Command::Search(SERVICE));
                let found = Discovery {
                    service: SERVICE,
                    characteristic: CHARACTERISTIC,
                    range: (1, 9),
                    handles: Handles { value: 4, cccd: 6 },
                    supports_notify: true,
                };
                assert_eq!(client.discovered(s, 1, Some(found)), Command::Register(4));
                assert_eq!(
                    client.registered(s, 4, true),
                    Command::WriteWithResponse(6, [1, 0])
                );
                assert_eq!(client.written(rx, s, 1, 6, true, now), Command::Ready);
                Signal::Subscribed
            }
            #[cfg(feature = "f1")]
            Callback::Malformed(len) => {
                let bytes = &[0; 14][..len];
                self.observed =
                    atomfast_gateway::f1_observer::live::input(now, s, 4, 0, true, bytes, || now);
                let frame = client.capture(s, 1, self.expected, now, 4, bytes).unwrap();
                Signal::Update(client.dispatch(rx, &frame).unwrap().unwrap(), now)
            }
            Callback::Packet(pulses) => {
                // docs/08.md: control vector, then a synthetic change in the low pulse byte.
                let bytes = [
                    0, 0xee, 0xee, 0xe1, 0x3c, 7, 0x7a, 0xba, 0x3d, pulses, 0, 0x40, 0x19,
                ];
                #[cfg(feature = "f1")]
                {
                    self.observed = atomfast_gateway::f1_observer::live::input(
                        now,
                        s,
                        4,
                        0,
                        true,
                        &bytes,
                        || now,
                    );
                }
                let frame = client.capture(s, 1, self.expected, now, 4, &bytes).unwrap();
                self.prior.get_or_insert(frame);
                Signal::Update(client.dispatch(rx, &frame).unwrap().unwrap(), now)
            }
            Callback::Replay => {
                let frame = self.prior.as_ref().unwrap();
                assert_ne!(frame.session.connection, s.connection);
                assert_eq!(frame.session.selection, s.selection);
                assert_eq!(frame.session.device, s.device);
                assert_eq!(client.dispatch(rx, frame), Ok(None));
                Signal::Progress
            }
        })
    }
}

fn action(cycle: Cycle) -> Action {
    let Cycle::Control(Event::Link(Step::Radio(a))) = cycle else {
        panic!("{cycle:?}")
    };
    a
}

#[test]
fn plus2_offline_gap_reconnect_and_cold_history() {
    #[cfg(feature = "f1")]
    let _guard = JOURNAL_TEST.lock().unwrap();
    let volume = Volume {
        accounting_area: Some([21; 24]),
        board: [2; 6],
        instance: flash::ID,
        binding: status::Binding {
            target: [0; 24],
            database_generation: 0,
            revision: 1,
            medium: [3; 16],
        },
    };
    let mut chip = flash::Chip::default();
    let access = Access {
        authorized: true,
        command: Context {
            csrf_verified: true,
            measuring: false,
            records: 0,
        },
    };
    let mut history = None;
    for boot in 1..=2 {
        let mut media = Media::new(&mut chip).unwrap();
        let (mut d, mut m, mut p) = ([0; DESCRIPTOR], [0; PAGE], [0; PAGE]);
        if boot == 1 {
            volume.prepare(&mut media, &mut d, &mut p).unwrap();
        } else {
            let mut store = Store::mount(&mut media, flash::FMT, flash::ID, &mut p, |root| {
                registration::last(root, flash::ID, 1) == Some(2)
            })
            .unwrap();
            let source = store.source(1, &mut p).unwrap();
            assert_eq!((source.device, source.source_id), (PEER.device(), 1));
            assert_eq!(store.diagnostics(&mut p).unwrap().open_seq, 0);
            let last =
                registration::last(store.active_descriptor(&mut p).unwrap(), flash::ID, 8).unwrap();
            let open = store.event(last - 1, &mut d, &mut m, &mut p).unwrap();
            let close = store.event(last, &mut d, &mut m, &mut p).unwrap();
            assert_eq!((open[64], close[64]), (5, 11));
            assert_eq!(&open[80..88], &(FIRST + 6_000_000).to_le_bytes());
            assert_eq!(&close[80..88], &open[80..88]);
            assert_eq!(&close[88..96], &SECOND.to_le_bytes());
            assert_eq!(&close[160..168], &(last - 1).to_le_bytes());
        }
        let mut bytes = wifi_record::initial();
        let active = settings::load(&mut media, &mut p, Some(&mut bytes)).unwrap();
        assert_eq!(active.is_some(), boot == 2);
        let input = Cell::new((0, Callback::Idle));
        let radio = Radio {
            allowed: &Cell::new(true),
            input: &input,
            live: None,
            expected: PEER,
            prior: None,
            #[cfg(feature = "f1")]
            observed: 0,
        };
        let task = Task::restore(
            radio,
            active.map_or(
                Selection {
                    revision: 0,
                    device: None,
                },
                |a| a.selection,
            ),
            active.and_then(|a| a.peer),
        )
        .unwrap();
        let mut startup = Owner::attach(Gateway::new(task, NoScan), media, active).unwrap();
        let mut pages = vec![PageSummary::default(); PAGES];
        let mut owner = startup
            .open_local_with_delivery(
                volume,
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
                })
                .filter(|_| !cfg!(feature = "f1")),
            )
            .unwrap();
        assert_eq!(owner.boot(), boot);
        if boot == 1 {
            #[cfg(feature = "f1")]
            {
                use atomfast_gateway::f1_observer::{live, Observer, RING_BYTES};
                let mut observer = Observer::new(
                    Box::leak(vec![0; RING_BYTES].into_boxed_slice()),
                    volume.instance,
                    1,
                    1,
                )
                .unwrap();
                assert!(observer.set_board(volume.board));
                assert!(observer.enable(2));
                assert!(live::install(observer));
            }
            let profile = LocalProfile {
                first_dictionary: 1,
                event_dictionary: atomfast_gateway::manifest::EVENT_DICTIONARY,
                targets: [status::SLOTS as u32, 0, 0],
            };
            macro_rules! turn {
                ($now:expr,$event:expr) => {{
                    let now = $now;
                    input.set((now, $event));
                    let buffer = if owner.active().is_some() {
                        Buffer::Scratch(&mut bytes)
                    } else {
                        Buffer::Initial(&mut bytes)
                    };
                    owner
                        .local_cycle(now, buffer, profile, &mut d, &mut m, &mut p)
                        .unwrap()
                }};
            }
            let sys = System {
                wifi_connected: false,
                setup_active: false,
                setup_closing: false,
                ble_ready: true,
                session: 1,
                boot_count: 1,
                fs_mounted: false,
                fs_mount_failed: false,
                fs_mount_err: 0,
            };
            macro_rules! check_status {
                ($now:expr,$connected:expr,$stale:expr,$pulses:expr) => {{
                    let mut out = [0; 1024];
                    let reply =
                        owner.http($now, Method::Get, "/api/status", b"", access, sys, &mut out);
                    assert_eq!(reply.status, 200);
                    let json: serde_json::Value = serde_json::from_slice(reply.json).unwrap();
                    assert_eq!(json["wifi_connected"], false);
                    assert_eq!(json["ble_connected"], $connected);
                    assert_eq!(json["ble_stale"], $stale);
                    assert_eq!(json["ble_last_rec"]["pulses_2s"], $pulses);
                    assert_eq!(json["ble_last_rec"]["cps"], $pulses / 2);
                }};
            }
            use Callback::*;
            assert_eq!(
                owner
                    .post(
                        1,
                        "/api/ble/manual",
                        br#"{"addr":"010203040506","atype":0}"#,
                        access.command
                    )
                    .status,
                200
            );
            assert!(matches!(action(turn!(10_000, Idle)), Action::Started(_)));
            assert_eq!(action(turn!(20_000, Subscribe)), Action::Subscribed);
            assert_eq!(turn!(FIRST, Packet(38)), Cycle::Control(Event::Bound(1)));
            assert_eq!(
                turn!(FIRST + 10_000, Idle),
                Cycle::Reading(1, Receipt::Written)
            );
            #[cfg(feature = "f1")]
            {
                use atomfast_gateway::f1_observer::{live, TX_BYTES};
                let mut tx = vec![0; TX_BYTES];
                let size =
                    live::page(0, 0, FIRST + 15_000, &mut tx, || (FIRST + 15_001, 4)).unwrap();
                let elems = tx[128..size].chunks_exact(512).collect::<Vec<_>>();
                assert_eq!(
                    elems.iter().map(|e| e[114]).collect::<Vec<_>>(),
                    [1, 6, 3, 9, 2]
                );
                assert_eq!(tx[104], 0);
                assert_eq!(elems[1][124], 40);
                assert_eq!(elems[2][124], 79);
                assert_eq!(elems[2][120], 41);
                assert_eq!(elems[3][116], 1);
                assert_eq!(&elems[3][320..352], &elems[3][352..384]);
                assert_eq!(elems[4][116], 0);
                let raw = atomfast_core::raw::decode(&elems[2][256..448]).unwrap();
                assert_eq!(&raw.raw, &elems[0][168..181]);
                assert_eq!(raw.mono_us, FIRST);
                if let Some(dir) = std::env::var_os("AF_F1_VECTOR_DIR") {
                    std::fs::write(
                        std::path::Path::new(&dir).join("afo1-flow.bin"),
                        &tx[..size],
                    )
                    .unwrap();
                }
            }
            #[cfg(feature = "f1")]
            {
                use atomfast_gateway::f1_observer::{live, TX_BYTES};
                let save_root = |g: u64, bytes: &[u8]| {
                    if let Some(dir) = std::env::var_os("AF_F1_VECTOR_DIR") {
                        std::fs::write(
                            std::path::Path::new(&dir).join(format!("afo1-descriptor-{g}.bin")),
                            bytes,
                        )
                        .unwrap();
                    }
                };
                save_root(4, &d);
                assert_eq!(turn!(FIRST + 20_000, Malformed(12)), Cycle::Diagnostic(2));
                save_root(5, &d);
                assert_eq!(turn!(FIRST + 30_000, Malformed(14)), Cycle::Diagnostic(3));
                save_root(6, &d);
                let mut tx = vec![0; TX_BYTES];
                let n = live::page(1, 5, FIRST + 40_000, &mut tx, || (FIRST + 40_001, 6)).unwrap();
                let elems = tx[128..n].chunks_exact(512).collect::<Vec<_>>();
                assert_eq!(
                    elems.iter().map(|e| (e[114], e[116])).collect::<Vec<_>>(),
                    [(1, 0), (9, 2), (2, 8), (1, 0), (9, 2), (2, 8)]
                );
                assert_eq!(tx[104], 0);
                if let Some(dir) = std::env::var_os("AF_F1_VECTOR_DIR") {
                    std::fs::write(
                        std::path::Path::new(&dir).join("afo1-rejected.bin"),
                        &tx[..n],
                    )
                    .unwrap();
                }
            }
            let selected = owner.active().unwrap();
            assert!(selected.peer == Some(PEER));
            for age in [5_999_999, 6_000_000] {
                assert_eq!(action(turn!(FIRST + age, Idle)), Action::Idle);
                check_status!(FIRST + age, true, age == 6_000_000, 38);
            }
            assert_eq!(
                turn!(FIRST + 6_000_001, Idle),
                Cycle::Diagnostic(if cfg!(feature = "f1") { 4 } else { 2 })
            );
            assert_eq!(action(turn!(LOST, End)), Action::Released);
            check_status!(LOST, false, true, 38);
            // Failed direct opens exercise the real bounded backoff before the last attempt.
            assert_eq!(
                action(turn!(RETURN, Idle)),
                Action::WaitUntil(u128::from(LOST + 600_000))
            );
            let mut at = LOST;
            let delays = [600, 600, 1200, 2400, 4800, 9600, 9600, 9600];
            for (i, delay) in delays.into_iter().enumerate() {
                let due = at + delay * 1000;
                assert_eq!(
                    action(turn!(due - 1, Idle)),
                    Action::WaitUntil(u128::from(due))
                );
                assert!(matches!(action(turn!(due, Idle)), Action::Started(_)));
                at = due + 10_000;
                if i + 1 < delays.len() {
                    assert_eq!(action(turn!(at, End)), Action::Released);
                }
            }
            assert!((RETURN..SECOND - 1).contains(&at));
            assert_eq!(action(turn!(at, Subscribe)), Action::Subscribed);
            assert_eq!(action(turn!(SECOND - 1, Replay)), Action::Progress);
            check_status!(SECOND - 1, true, true, 38);
            assert_eq!(owner.local_records(), 1);
            assert_eq!(
                turn!(SECOND, Packet(42)),
                Cycle::Reading(if cfg!(feature = "f1") { 5 } else { 3 }, Receipt::Written)
            );
            #[cfg(feature = "f1")]
            {
                use atomfast_gateway::f1_observer::{live, TX_BYTES};
                let mut tx = vec![0; TX_BYTES];
                let n = live::page(1, 11, SECOND + 1, &mut tx, || (SECOND + 2, 10)).unwrap();
                let events = tx[128..n].chunks_exact(512).collect::<Vec<_>>();
                assert_eq!(
                    events.iter().map(|e| (e[114], e[115])).collect::<Vec<_>>(),
                    [(3, 5), (1, 0), (3, 1), (9, 0), (2, 1), (3, 5)]
                );
                assert_eq!(tx[104], 0);
                assert_eq!((events[0][320], events[5][320]), (5, 11));
                if let Some(dir) = std::env::var_os("AF_F1_VECTOR_DIR") {
                    std::fs::write(
                        std::path::Path::new(&dir).join("afo1-reconnect.bin"),
                        &tx[..n],
                    )
                    .unwrap();
                }
            }
            check_status!(SECOND, true, false, 42);
            assert!(owner.active() == Some(selected));
        }
        assert!(owner.active().unwrap().peer == Some(PEER));
        assert!(matches!(
            owner.station(&mut bytes, &mut p).unwrap(),
            wifi_record::Saved::Empty
        ));
        assert_eq!(owner.local_records(), 2);
        let mut job = None;
        let mut out = vec![0; 49152];
        let n = (0..PAGES + 32)
            .find_map(|_| {
                owner
                    .readings_step(&mut job, "/api/v1/readings", access, &mut p, &mut out)
                    .unwrap()
            })
            .expect("history did not finish");
        let json: serde_json::Value = serde_json::from_slice(&out[..n]).unwrap();
        let rows = json["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        for (row, seq, at, pulses) in [(&rows[0], "1", FIRST, 38), (&rows[1], "2", SECOND, 42)] {
            assert_eq!(row["seq"], seq);
            assert_eq!(row["boot"], "1");
            assert_eq!(row["source"], "1");
            assert_eq!(row["temp_c"], 25);
            assert_eq!(row["session"], seq);
            assert_eq!(row["mono_us"], at.to_string());
            assert_eq!(row["pulses_2s"], pulses);
            assert_eq!(row["time_quality"], "unknown");
            assert_eq!(row["battery_pct"], 64);
            assert_eq!(
                (row["rate_usvh"].as_f64().unwrap() as f32).to_bits(),
                0x3dba7a07
            );
            assert_eq!(
                (row["dose_msv"].as_f64().unwrap() as f32).to_bits(),
                0x3ce1eeee
            );
        }

        if let Some(first) = &history {
            assert_eq!(&json, first);
        } else {
            history = Some(json);
        }
    }
}

#[test]
fn fresh_unbound_scan_choice_and_first_reading_survive_restart() {
    #[cfg(feature = "f1")]
    let _guard = JOURNAL_TEST.lock().unwrap();
    use atomfast_gateway::{
        discovery::{Event as GapEvent, Packet, Phase},
        provision,
    };
    use std::collections::VecDeque;

    #[derive(Default)]
    struct Search(VecDeque<Input>);
    impl Scanner for Search {
        fn configure(&mut self, epoch: u32) -> bool {
            assert_eq!(epoch, 1);
            self.0.push_back(Input {
                epoch,
                at: 2,
                event: GapEvent::Configured(true),
            });
            true
        }
        fn start(&mut self) -> bool {
            self.0.push_back(Input {
                epoch: 1,
                at: 3,
                event: GapEvent::Started(true),
            });
            for (at, peer) in [
                (
                    4,
                    Peer {
                        address: [9; 6],
                        address_type: 1,
                    },
                ),
                (5, PEER),
            ] {
                let mut bytes = [0; 62];
                bytes[..19].copy_from_slice(b"\x02\x01\x06\x0f\x09AtomFast Plus2");
                self.0.push_back(Input {
                    epoch: 1,
                    at,
                    event: GapEvent::Found(Packet {
                        peer,
                        bytes,
                        adv: 3,
                        response: 16,
                        rssi: -60,
                    }),
                });
            }
            self.0.push_back(Input {
                epoch: 1,
                at: 20_000_003,
                event: GapEvent::Ended,
            });
            true
        }
        fn stop(&mut self) -> bool {
            panic!("expected a completed search")
        }
        fn next(&mut self) -> Option<Input> {
            self.0.pop_front()
        }
    }

    // Synthetic factory identity and entropy stand in for the ESP-IDF boundary.
    assert_eq!(provision::mode("fresh-v1"), Some(provision::Mode::Fresh));
    let fresh = Volume {
        accounting_area: Some([21; 24]),
        board: [2; 6],
        instance: flash::ID,
        binding: status::Binding {
            target: [0; 24],
            database_generation: 0,
            revision: 1,
            medium: [3; 16],
        },
    };
    let mut chip = flash::Chip::default();
    let mut saved = None;
    for boot in 0..=2 {
        let (mut d, mut m, mut p) = ([0; DESCRIPTOR], [0; PAGE], [0; PAGE]);
        let mut media = Media::new(&mut chip).unwrap();
        if boot == 2 {
            let mut store = Store::mount(&mut media, flash::FMT, flash::ID, &mut p, |root| {
                registration::last(root, flash::ID, 1) == Some(1)
            })
            .unwrap();
            let source = store.source(1, &mut p).unwrap();
            assert_eq!((source.device, source.source_id), (PEER.device(), 1));
        }
        let active = settings::load(&mut media, &mut p, None).unwrap();
        assert!(active == saved);
        let input = Cell::new((0, Callback::Idle));
        let allowed = Cell::new(boot == 2);
        let radio = Radio {
            allowed: &allowed,
            input: &input,
            live: None,
            expected: PEER,
            prior: None,
            #[cfg(feature = "f1")]
            observed: 0,
        };
        let task = Task::restore(
            radio,
            active.map_or(
                Selection {
                    revision: 0,
                    device: None,
                },
                |a| a.selection,
            ),
            active.and_then(|a| a.peer),
        )
        .unwrap();
        let mut startup =
            Owner::attach(Gateway::new(task, Search::default()), media, active).unwrap();
        if boot == 0 {
            assert!(startup.installed(&mut p).is_err());
            startup.install(fresh, &mut d, &mut p).unwrap();
            assert!(startup.installed(&mut p).unwrap() == fresh);
            continue;
        }
        let volume = startup.installed(&mut p).unwrap();
        assert!(volume == fresh);
        let mut pages = vec![PageSummary::default(); PAGES];
        let mut owner = startup
            .open_local_with_delivery(
                volume,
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
                })
                .filter(|_| !cfg!(feature = "f1")),
            )
            .unwrap();
        assert_eq!(owner.boot(), boot);
        let access = Access {
            authorized: true,
            command: Context {
                csrf_verified: true,
                measuring: false,
                records: 0,
            },
        };
        let profile = LocalProfile {
            first_dictionary: 1,
            event_dictionary: atomfast_gateway::manifest::EVENT_DICTIONARY,
            targets: [status::SLOTS as u32, 0, 0],
        };
        let mut scratch = [0; settings::CAPACITY];
        macro_rules! cycle {
            ($now:expr,$cb:expr) => {{
                let now = $now;
                input.set((now, $cb));
                let buf = if owner.active().is_some() {
                    Buffer::Scratch(&mut scratch)
                } else {
                    let initial = &mut scratch[..wifi_record::END];
                    initial.copy_from_slice(&wifi_record::initial());
                    Buffer::Initial(initial)
                };
                owner
                    .local_cycle(now, buf, profile, &mut d, &mut m, &mut p)
                    .unwrap()
            }};
        }
        use Callback::*;
        if boot == 1 {
            let sys = System {
                wifi_connected: false,
                setup_active: false,
                setup_closing: false,
                ble_ready: true,
                session: 1,
                boot_count: 1,
                fs_mounted: false,
                fs_mount_failed: false,
                fs_mount_err: 0,
            };
            let mut out = [0; 2048];
            assert_eq!(action(cycle!(0, Idle)), Action::Unselected);
            let search = owner.http(
                1,
                Method::Post,
                "/api/ble/rescan",
                br#"{"replace":false}"#,
                access,
                sys,
                &mut out,
            );
            assert_eq!(search.status, 200);
            let end = 20_000_003;
            let listed = Cycle::Control(Event::Link(Step::Scan(Phase::List)));
            assert_eq!(cycle!(end, Idle), listed);
            let reply = owner.http(
                end + 1,
                Method::Get,
                "/api/ble/cands",
                b"",
                access,
                sys,
                &mut out,
            );
            assert_eq!(reply.status, 200);
            let list: serde_json::Value = serde_json::from_slice(reply.json).unwrap();
            assert_eq!(list["state"], "list");
            assert!(list["tgt"].is_null() && list["conn"].is_null());
            let items = list["cands"].as_array().unwrap();
            assert_eq!(items.len(), 2);
            let chosen = items
                .iter()
                .find(|v| v["addr"] == "01:02:**:**:**:06")
                .unwrap();
            assert_eq!(chosen["name"], "AtomFast Plus2");
            let generation = list["gen"].as_u64().unwrap();
            let token = chosen["tok"].as_u64().unwrap();
            let select = |g: u64| format!(r#"{{"gen":{g},"tok":{token}}}"#);
            let path = "/api/ble/select";
            let stale = owner.http(
                end + 2,
                Method::Post,
                path,
                select(generation - 1).as_bytes(),
                access,
                sys,
                &mut out,
            );
            assert_eq!(stale.status, 409);
            assert_eq!(stale.json, br#"{"error":"stale"}"#);
            assert_eq!(cycle!(end + 3, Idle), listed);
            assert!(owner.active().is_none());
            assert_eq!(owner.local_records(), 0);
            assert_eq!(
                owner
                    .http(
                        end + 4,
                        Method::Post,
                        path,
                        select(generation).as_bytes(),
                        access,
                        sys,
                        &mut out
                    )
                    .status,
                200
            );
            allowed.set(true);
            assert!(matches!(action(cycle!(end + 5, Idle)), Action::Started(_)));
            assert_eq!(action(cycle!(end + 6, Subscribe)), Action::Subscribed);
            assert!(owner.active().is_none());
            assert_eq!(cycle!(end + 7, Packet(38)), Cycle::Control(Event::Bound(1)));
            saved = owner.active();
            assert!(saved.unwrap().peer == Some(PEER));
            assert_eq!(cycle!(end + 8, Idle), Cycle::Reading(1, Receipt::Written));
        } else {
            assert!(matches!(action(cycle!(0, Idle)), Action::Started(_)));
        }
        assert_eq!(owner.local_records(), 1);
        let mut job = None;
        let mut out = vec![0; 49152];
        let n = (0..PAGES + 32)
            .find_map(|_| {
                owner
                    .readings_step(&mut job, "/api/v1/readings", access, &mut p, &mut out)
                    .unwrap()
            })
            .unwrap();
        let history: serde_json::Value = serde_json::from_slice(&out[..n]).unwrap();
        let rows = history["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["seq"], "1");
        assert_eq!(rows[0]["source"], "1");
        assert_eq!(rows[0]["boot"], "1");
        assert_eq!(rows[0]["mono_us"], "20000010");
        assert_eq!(rows[0]["pulses_2s"], 38);
    }
}

#[cfg(feature = "f1")]
#[test]
fn independent_detectors_survive_reselection_and_clock_binding() {
    use atomfast_core::{
        raw,
        time::{Anchor, Mark, Segment},
    };
    use atomfast_gateway::{
        afm_store::clock_store::Evidence,
        clock::{Binding, Boundary, Origin, Quality},
        selection_record,
    };
    let _guard = JOURNAL_TEST.lock().unwrap();
    const OTHER: Peer = Peer {
        address: [6, 5, 4, 3, 2, 1],
        address_type: 0,
    };
    const NEXT: u32 = 0x8000_0002;
    for pair in [[PEER, OTHER], [OTHER, PEER]] {
        let volume = Volume {
            accounting_area: Some([21; 24]),
            board: [2; 6],
            instance: [pair[0].address[0]; 24],
            binding: status::Binding {
                target: [0; 24],
                database_generation: 0,
                revision: 1,
                medium: [3; 16],
            },
        };
        let mut chip = flash::Chip::default();
        let (mut d, mut m, mut p) = ([0; DESCRIPTOR], [0; PAGE], [0; PAGE]);
        for (i, peer) in [pair[0], pair[1], pair[0]].into_iter().enumerate() {
            let mut media = Media::new(&mut chip).unwrap();
            if i == 0 {
                volume.prepare(&mut media, &mut d, &mut p).unwrap()
            }
            if let Some(dir) =
                std::env::var_os("AF_F1_SECOND_VECTOR_DIR").filter(|_| pair[0] == PEER && i == 1)
            {
                let folder = std::path::Path::new(&dir);
                let mut store =
                    Store::mount(&mut media, flash::FMT, volume.instance, &mut p, |_| true)
                        .unwrap();
                store.read_page(0, &mut p).unwrap();
                std::fs::write(folder.join("afo1-first-page.bin"), p).unwrap();
                let s = store.source(1, &mut p).unwrap();
                assert_eq!(
                    (
                        s.device,
                        s.config_revision,
                        s.source_id,
                        s.dictionary_revision,
                        s.source_revision
                    ),
                    (PEER.device(), 1, 1, 1, 1)
                );
                let mut source = [0; 184];
                for i in [0, 8, 40, 48, 120, 124, 136, 144, 152, 160] {
                    source[i] = 1
                }
                source[128..136].copy_from_slice(&s.device.to_le_bytes());
                source[168] = 1;
                source[169..175].copy_from_slice(&volume.board);
                source[175] = 1;
                source[176..182].copy_from_slice(&PEER.address);
                source[182..].fill(1);
                std::fs::write(folder.join("afo1-first-source.bin"), source).unwrap();
            }
            let mut bytes = wifi_record::initial();
            let selection = Selection {
                revision: i as u64 + 1,
                device: Some(peer.device()),
            };
            assert!(selection_record::encode(&mut bytes, selection, Some(peer)));
            let active = settings::commit(&mut media, i as u64, &bytes, &mut p).unwrap();
            let input = Cell::new((0, Callback::Idle));
            let radio = Radio {
                expected: peer,
                input: &input,
                allowed: &Cell::new(true),
                live: None,
                prior: None,
                observed: 0,
            };
            let task = Task::restore(radio, active.selection, active.peer).unwrap();
            let mut startup =
                Owner::attach(Gateway::new(task, NoScan), media, Some(active)).unwrap();
            let mut pages = vec![PageSummary::default(); PAGES];
            let mut owner = startup
                .open_local(volume, &mut pages, &mut d, &mut m, &mut p)
                .unwrap();
            let capture =
                std::env::var_os("AF_F1_SECOND_VECTOR_DIR").filter(|_| pair[0] == PEER && i == 1);
            if capture.is_some() {
                use atomfast_gateway::f1_observer::{live, Observer, RING_BYTES};
                let mut o = Observer::new(
                    Box::leak(vec![0; RING_BYTES].into_boxed_slice()),
                    volume.instance,
                    2,
                    5,
                )
                .unwrap();
                assert!(o.set_board(volume.board));
                assert!(o.enable(6));
                assert!(live::install(o));
            }
            let profile = LocalProfile {
                first_dictionary: 1,
                event_dictionary: atomfast_gateway::manifest::EVENT_DICTIONARY,
                targets: [status::SLOTS as u32, 0, 0],
            };
            for (now, event) in [
                (10_000, Callback::Idle),
                (20_000, Callback::Subscribe),
                (FIRST, Callback::Packet(38)),
            ] {
                input.set((now, event));
                let cycle = owner
                    .local_cycle(
                        now,
                        Buffer::Scratch(&mut bytes),
                        profile,
                        &mut d,
                        &mut m,
                        &mut p,
                    )
                    .unwrap();
                if now == FIRST {
                    assert!(matches!(cycle, Cycle::Reading(1, Receipt::Written)))
                }
            }
            if let Some(dir) = capture {
                use atomfast_gateway::f1_observer::{live, TX_BYTES};
                let mut tx = vec![0; TX_BYTES];
                let n = live::page(0, 0, FIRST + 1, &mut tx, || (FIRST + 2, 9)).unwrap();
                let events = tx[128..n].chunks_exact(512).collect::<Vec<_>>();
                assert_eq!(
                    events.iter().map(|e| e[114]).collect::<Vec<_>>(),
                    [1, 6, 3, 9, 2, 3]
                );
                assert_eq!(tx[104], 0);
                assert_eq!(&events[1][310..312], &[0, 0]);
                for i in [1, 2, 4] {
                    assert_eq!(&events[i][96..100], &NEXT.to_le_bytes())
                }
                std::fs::write(std::path::Path::new(&dir).join("afo1-second.bin"), &tx[..n])
                    .unwrap();
            }
        }
        let mut media = Media::new(&mut chip).unwrap();
        let mut store =
            Store::mount(&mut media, flash::FMT, volume.instance, &mut p, |_| true).unwrap();
        d.copy_from_slice(store.active_descriptor(&mut p).unwrap());
        assert_eq!(registration::last(&d, volume.instance, 1), Some(2));
        assert_eq!(registration::last(&d, volume.instance, NEXT), Some(1));
        let last_event = registration::last(&d, volume.instance, 8).unwrap();
        assert_eq!(last_event, 4);
        for (n, stream) in [(1, 1u32), (2, 1), (3, NEXT), (4, NEXT)] {
            let event = store.event(n, &mut d, &mut m, &mut p).unwrap();
            assert_eq!(&event[120..124], &stream.to_le_bytes());
            if let Some(dir) =
                std::env::var_os("AF_F1_SECOND_VECTOR_DIR").filter(|_| pair[0] == PEER && n == 1)
            {
                std::fs::write(std::path::Path::new(&dir).join("afo1-opening.bin"), event).unwrap();
            }
        }
        store.read_page(0, &mut p).unwrap();
        let slots: [[u8; 192]; 3] =
            std::array::from_fn(|i| p[64 + i * 192..64 + (i + 1) * 192].try_into().unwrap());
        for (i, (stream, seq, peer)) in [(1, 1, pair[0]), (NEXT, 1, pair[1]), (1, 2, pair[0])]
            .into_iter()
            .enumerate()
        {
            let meta = raw::decode(&slots[i]).unwrap().meta;
            assert_eq!(
                (meta.stream, meta.seq, meta.boot),
                (stream, seq, i as u64 + 1)
            );
            let source = store.source(meta.dictionary_index, &mut p).unwrap();
            assert_eq!(
                (source.device, source.source_id),
                (peer.device(), meta.source_id)
            );
        }
        let boundary = Boundary::boot(volume.instance, 2);
        let end = FIRST + 500;
        let evidence = Evidence {
            source_index: 2,
            binding: Binding {
                dictionary_revision: 0x200000001,
                boundary,
                origin: Origin::Ntp,
                quality: Quality::Ntp,
                confirmed: true,
                anchor: Anchor {
                    id: 0x300000001,
                    revision: 0x400000001,
                    at: Mark {
                        mono_us: FIRST,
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
        let index = store
            .save_clock(
                store.generation(),
                evidence,
                (boundary, end),
                &mut d,
                &mut p,
            )
            .unwrap();
        assert_eq!(
            store
                .project_time(index, &slots[1], &mut d, &mut p)
                .unwrap()
                .utc_us,
            100
        );
        let mut wrong = slots[1];
        wrong[32..36].copy_from_slice(&1u32.to_le_bytes());
        assert!(store.project_time(index, &wrong, &mut d, &mut p).is_err());
    }
}
