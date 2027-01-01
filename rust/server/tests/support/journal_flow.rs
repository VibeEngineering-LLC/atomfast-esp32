use super::{next, open_session, A};
use atomfast_core::{
    batch::Raw,
    decoder::{Notification, Session, CHARACTERISTIC, SERVICE},
    exchange::{Operation, HEADER},
    pg::grant::{Lookup, Scope},
};
use atomfast_gateway::{
    afm_store::{
        batch::Scratch,
        status::{Binding, Patch, Status},
        DESCRIPTOR,
    },
    batch_http::RESPONSE,
    batch_socket::{Duplex, Prepared},
    ble::Receiver,
    cold::dispatch::{Flush, Reception},
    config::Selection,
    discovery::{Context, Gateway, Input, Scanner},
    gatt::{Client, Peer},
    media::{Media, PAGE},
    pg_bridge::{self, Mailbox, Worker},
    pg_control::{Action, ResultCode},
    placement::{PageSummary, PAGES},
    radio_task::{Driver, Signal, Task},
    runtime::{Buffer, Cycle, LocalProfile, Owner},
    volume::{Volume, FORMAT},
    wifi_record,
};
use std::{
    io::{self, Read, Write},
    net::{TcpListener, TcpStream},
    process::Command,
    thread,
    time::{Duration, Instant},
};
mod flash {
    include!("../../../gateway/tests/support/flash.rs");
}

// Only the BLE boundary and flash chip are synthetic. The journal, request
// builder, grant checks, nonblocking worker and server are production code.
#[derive(Default)]
struct Radio(Option<Session>, u32, bool);
impl Driver for Radio {
    type Error = ();
    fn start(&mut self, rx: &Receiver, s: Session, p: Peer, mut c: Client) -> Result<(), ()> {
        assert!(rx.owns(s) && c.owns(s, p));
        let _ = c.opened(s, p, 1);
        self.0 = Some(s);
        Ok(())
    }
    fn close(&mut self, _: Session) -> Result<bool, ()> {
        Ok(true)
    }
    fn poll(&mut self, rx: &mut Receiver) -> Result<Signal, ()> {
        let session = self.0.unwrap();
        self.1 += 1;
        match self.1 {
            1 => {
                assert!(rx.subscribed(session));
                Ok(Signal::Subscribed)
            }
            2..=98200 if self.2 || self.1 <= 21 => {
                let at = 21_000_013 + u64::from(self.1 - 2) * 2_000_000;
                let update = rx
                    .notify(
                        at,
                        Notification {
                            session,
                            service: SERVICE,
                            characteristic: CHARACTERISTIC,
                            version: 1,
                            payload: &[
                                0, 0xee, 0xee, 0xe1, 0x3c, 7, 0x7a, 0xba, 0x3d, 0x26, 0, 0x40, 0x19,
                            ],
                        },
                    )
                    .unwrap();
                Ok(Signal::Update(update, at))
            }
            _ => Ok(Signal::Idle),
        }
    }
}
struct Gap;
impl Scanner for Gap {
    fn configure(&mut self, _: u32) -> bool {
        false
    }
    fn start(&mut self) -> bool {
        false
    }
    fn stop(&mut self) -> bool {
        false
    }
    fn next(&mut self) -> Option<Input> {
        None
    }
}

// The local socket provides nonblocking semantics over the fixture pipe.
// No network listener remains open while the session is in use.
struct Local(TcpStream);
// Only capture synthetic application writes during a single raw exchange.
thread_local! {
    static RAW_WIRE: std::cell::RefCell<Option<Vec<u8>>> = const {std::cell::RefCell::new(None)};
}
impl Read for Local {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.0.read(b)
    }
}
impl Write for Local {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let n = self.0.write(b)?;
        RAW_WIRE.with_borrow_mut(|capture| {
            if let Some(bytes) = capture {
                bytes.extend_from_slice(&b[..n]);
            }
        });
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}
impl Duplex for Local {
    fn nonblocking(&mut self) -> io::Result<()> {
        self.0.set_nonblocking(true)
    }
    fn authority(&self) -> Option<&str> {
        Some("fixture.invalid")
    }
}
fn connect(
    scope: Scope,
    area: Option<[u8; 24]>,
    challenge: u8,
    start: Instant,
) -> (Mailbox, Worker<Prepared<Local>>, thread::JoinHandle<()>) {
    let mut pipe = open_session(true);
    let query = Lookup::new(scope, [challenge; 24], 1).unwrap();
    let mut buf = [0; 512];
    pipe.write_all(query.encode(&mut buf).unwrap()).unwrap();
    let mut result = Vec::new();
    loop {
        let msg = next(&mut pipe);
        assert_ne!(msg[0], b'E');
        result.extend_from_slice(&msg);
        if msg[0] == b'Z' {
            break;
        }
    }
    let grant = query.reply(2, &result).unwrap().unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (mut socket, peer) = listener.accept().unwrap();
    assert_eq!(client.local_addr().unwrap(), peer);
    drop(listener);
    client.set_nodelay(true).unwrap();
    socket.set_nodelay(true).unwrap();
    let mut reverse = socket.try_clone().unwrap();
    let mut tx = pipe.0.stdin.take().unwrap();
    let mut rx = pipe.0.stdout.take().unwrap();
    let join = thread::spawn(move || {
        let replies = thread::spawn(move || io::copy(&mut rx, &mut reverse));
        io::copy(&mut socket, &mut tx).unwrap();
        drop(tx);
        replies.join().unwrap().unwrap();
        drop(pipe);
    });
    let prepared = Prepared::open(
        Local(client),
        || start.elapsed() < Duration::from_secs(15),
        thread::yield_now,
    )
    .unwrap();
    let (mail, worker) = pg_bridge::pair(prepared, grant, scope.instance, area, 15_000_000);
    (mail, worker, join)
}

#[test]
#[ignore = "fresh networkless PostgreSQL 17 with all migrations and grant, accept, manifest fixtures"]
fn lost_insert_is_verified_from_journal() {
    journal_case(false, false, false, false);
}

#[test]
#[ignore = "fresh networkless PostgreSQL 17, migrations 1–5 and dedicated fixtures"]
fn revised_settings_after_lost_insert() {
    journal_case(true, false, false, false);
}

#[test]
#[ignore = "two grants on fresh isolated PostgreSQL 17 with dedicated fixtures"]
fn dual_pg_journal_pass() {
    journal_case(false, true, false, false);
}
#[test]
#[ignore = "isolated PostgreSQL 17 with event catalogue"]
fn dual_event_description() {
    run_case(false, true, false, false, true, Overflow::Off);
}
#[test]
#[ignore = "isolated PostgreSQL 17 with loss_grant.sql, fills the S1 ring in release"]
fn loss_pg_journal_pass() {
    run_case(false, true, false, false, true, Overflow::Reconnect);
}
#[test]
#[ignore = "isolated PostgreSQL 17 with loss_grant.sql, fills S1 in release"]
fn mixed_loss_pass() {
    run_case(false, true, false, false, true, Overflow::Mixed);
}

#[test]
#[ignore = "isolated PostgreSQL 17, loss_grant.sql and two grants, full S1"]
fn wide_loss_pass() {
    run_case(false, true, false, false, true, Overflow::Wide);
}

#[test]
#[ignore = "isolated PostgreSQL 17, loss_grant.sql, drop both range replies"]
fn wide_loss_cut() {
    run_case(false, true, false, false, true, Overflow::WideCut);
}

#[test]
#[ignore = "fresh isolated PostgreSQL 17, external registry and psql bridge"]
fn registered_cycle_recovery() {
    run_case(false, true, false, false, true, Overflow::Cycle);
}

#[test]
#[ignore = "fresh isolated PostgreSQL 17, psql bridge and witness executable"]
fn witness_process_recovery() {
    run_case(false, true, false, false, true, Overflow::Process);
}

#[test]
#[ignore = "isolated PostgreSQL 17, loss discovery and dropped first receipt"]
fn monitored_loss_pass() {
    run_case(false, true, false, false, true, Overflow::Monitor);
}

#[test]
#[ignore = "isolated PostgreSQL 17, migrations 1–6 and journal fixtures"]
fn corrected_time_after_lost_reply() {
    journal_case(false, false, true, false);
}
#[test]
#[ignore = "fresh networkless PostgreSQL 17; migrations 1–6 and journal fixtures"]
fn correction_before_missing_original() {
    journal_case(false, false, true, true);
}
fn journal_case(change: bool, dual: bool, correction: bool, missing: bool) {
    run_case(change, dual, correction, missing, false, Overflow::Off)
}
#[derive(PartialEq, Eq)]
enum Overflow {
    Outage { http: bool, committed: bool },
    Switch(bool),
    Cycle,
    Process,
    Monitor,
    WideCut,
    Wide,
    Off,
    Reconnect,
    Mixed,
}
// Loopback stands in for the authenticated stream. TLS is exercised in receiver_process.
fn http_connect(
    scope: Scope,
    area: Option<[u8; 24]>,
    challenge: u8,
    start: Instant,
) -> (Mailbox, Worker<Local>, thread::JoinHandle<()>) {
    use atomfast_server::batches::{PgConnection, Session as Http};
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (mut server, peer) = listener.accept().unwrap();
    assert_eq!(client.local_addr().unwrap(), peer);
    drop(listener);
    client.set_nodelay(true).unwrap();
    server.set_nodelay(true).unwrap();
    let clock = move || Some(start.elapsed().as_micros() as u64 + 2);
    let join = thread::spawn(move || {
        server
            .set_read_timeout(Some(Duration::from_secs(15)))
            .unwrap();
        server
            .set_write_timeout(Some(Duration::from_secs(15)))
            .unwrap();
        let db = PgConnection::prepared(super::open(true));
        let session = Http::open(db, scope, area, [challenge ^ 128; 24], clock).unwrap();
        let mut reader = io::BufReader::new(server.try_clone().unwrap());
        session
            .serve(&mut reader, &mut server, "fixture.invalid")
            .unwrap();
    });
    let (mail, worker) = pg_bridge::service_pair(
        Local(client),
        scope,
        [challenge; 24],
        area,
        15_000_000,
        clock,
        thread::yield_now,
    )
    .unwrap();
    (mail, worker, join)
}
#[test]
#[ignore = "fresh isolated PostgreSQL 17, full S1, two HTTP workers"]
fn mixed_http_pass() {
    run_with(
        false,
        true,
        false,
        false,
        true,
        Overflow::Mixed,
        http_connect,
    );
}
#[test]
#[ignore = "fresh isolated PostgreSQL 17, HTTP workers, lost first witness receipt"]
fn monitored_http_pass() {
    run_with(
        false,
        true,
        false,
        false,
        true,
        Overflow::Monitor,
        http_connect,
    );
}
#[test]
#[ignore = "isolated PostgreSQL 17, lost direct reply and service verification"]
fn lost_pg_to_http() {
    run_case(false, false, false, false, false, Overflow::Switch(false));
}
#[test]
#[ignore = "isolated PostgreSQL 17, lost service reply and direct verification"]
fn lost_http_to_pg() {
    run_case(false, false, false, false, false, Overflow::Switch(true));
}

#[test]
#[ignore = "isolated PostgreSQL 17, two lost replies, verify both time revisions over HTTP"]
fn lost_pg_time_to_http() {
    run_case(false, false, true, false, false, Overflow::Switch(false));
}
#[test]
#[ignore = "isolated PostgreSQL 17, two lost replies, verify both time revisions over PostgreSQL"]
fn lost_http_time_to_pg() {
    run_case(false, false, true, false, false, Overflow::Switch(true));
}
#[test]
#[ignore = "fresh isolated PostgreSQL 17, offline witness at 42 and uncertain 43"]
fn outage_pg_committed() {
    run_case(
        false,
        false,
        false,
        false,
        false,
        Overflow::Outage {
            http: false,
            committed: true,
        },
    );
}
#[test]
#[ignore = "fresh isolated PostgreSQL 17, offline witness at 42 and uncertain 43"]
fn outage_pg_absent() {
    run_case(
        false,
        false,
        false,
        false,
        false,
        Overflow::Outage {
            http: false,
            committed: false,
        },
    );
}
#[test]
#[ignore = "fresh isolated PostgreSQL 17, offline witness at 42 and uncertain 43"]
fn outage_http_committed() {
    run_case(
        false,
        false,
        false,
        false,
        false,
        Overflow::Outage {
            http: true,
            committed: true,
        },
    );
}
#[test]
#[ignore = "fresh isolated PostgreSQL 17, offline witness at 42 and uncertain 43"]
fn outage_http_absent() {
    run_case(
        false,
        false,
        false,
        false,
        false,
        Overflow::Outage {
            http: true,
            committed: false,
        },
    );
}
fn run_case(
    change: bool,
    dual: bool,
    correction: bool,
    missing: bool,
    events: bool,
    mode: Overflow,
) {
    run_with(change, dual, correction, missing, events, mode, connect);
}
fn run_with<T: Duplex>(
    change: bool,
    dual: bool,
    correction: bool,
    missing: bool,
    events: bool,
    mode: Overflow,
    connect: fn(
        Scope,
        Option<[u8; 24]>,
        u8,
        Instant,
    ) -> (Mailbox, Worker<T>, thread::JoinHandle<()>),
) {
    let overflow = !matches!(mode, Overflow::Off | Overflow::Switch(_));
    use atomfast_server::{
        witness::{Controlled, Journal},
        worker::Queue,
    };
    let db = std::env::var("AF_TEST_PG_DATABASE").unwrap();
    assert!(db
        .strip_prefix("af_accept_09_flow_")
        .is_some_and(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit())));
    let id = std::env::var("AF_TEST_PG_CONTAINER").unwrap();
    let root = std::path::PathBuf::from(std::env::var_os("AF_WITNESS_TEST_DIR").unwrap());
    if matches!(mode, Overflow::Process | Overflow::Cycle) {
        assert!(
            root.join(format!("psql{}", std::env::consts::EXE_SUFFIX))
                .is_file(),
            "missing isolated psql bridge"
        );
    }
    let log = root.join(format!("{db}.afw"));
    let pin = root.join(format!("{db}.pins"));
    let initial = Journal::create(&log, A.target, [8; 24], 5).unwrap().head();
    let mut proof = Controlled::enroll(&pin, &log, A.target, [8; 24], 5, initial).unwrap();
    let mut chip = flash::Chip::default();
    let mut pages = vec![PageSummary::default(); PAGES];
    let (mut d, mut m, mut p) = ([0; DESCRIPTOR], [0; PAGE], [0; PAGE]);
    let mut pair = [[0; PAGE]; 2];
    let mut patches = std::array::from_fn(|_| Patch {
        slot: 0,
        expected: Status::EMPTY,
        next: Status::EMPTY,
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
    let volume = Volume {
        accounting_area: Some([21; 24]),
        board: [2, 0, 0, 0, 0, 2],
        instance: [9; 24],
        binding: Binding {
            target: A.target,
            database_generation: 5,
            revision: 6,
            medium: [3; 16],
        },
    };
    assert_ne!(volume.instance, flash::ID);
    assert_eq!(FORMAT, flash::FMT);
    let mut media = Media::new(&mut chip).unwrap();
    volume.prepare(&mut media, &mut d, &mut p).unwrap();
    let task = Task::restore(
        Radio(None, 0, overflow),
        Selection {
            revision: 0,
            device: None,
        },
        None,
    )
    .unwrap();
    let mut boot = Owner::attach(Gateway::new(task, Gap), media, None).unwrap();
    let mut owner = boot
        .open_local(volume, &mut pages, &mut d, &mut m, &mut p)
        .unwrap();
    let access = Context {
        csrf_verified: true,
        measuring: false,
        records: 0,
    };
    assert_eq!(
        owner
            .post(
                1,
                "/api/ble/manual",
                br#"{"addr":"020000000001","atype":0}"#,
                access
            )
            .status,
        200
    );
    let mut bytes = wifi_record::initial();
    let profile = LocalProfile {
        first_dictionary: 1,
        event_dictionary: 2,
        targets: [97965, 0, 0],
    };
    for i in 2..40 {
        let b = if owner.active().is_some() {
            Buffer::Scratch(&mut bytes)
        } else {
            Buffer::Initial(&mut bytes)
        };
        if matches!(
            owner
                .local_cycle(i, b, profile, &mut d, &mut m, &mut p)
                .unwrap(),
            Cycle::Reading(..)
        ) && (!dual || owner.local_records() == 12)
        {
            break;
        }
    }
    assert_eq!(owner.local_records(), if dual { 12 } else { 1 });
    let mut reopened;
    let mut owner = if correction {
        use atomfast_core::time::{Anchor, Mark, Segment};
        use atomfast_gateway::{
            afm_store::clock_store::Evidence,
            clock::{Binding as TimeBinding, Boundary, Origin, Quality},
        };
        let active = owner.active().unwrap();
        drop(owner);
        let mut media = Media::new(&mut chip).unwrap();
        let mut originals = Vec::new();
        let mut journal = atomfast_gateway::cold::Journal::open(
            &mut media,
            FORMAT,
            volume.instance,
            volume.binding,
            &mut pages,
            &mut d,
            &mut m,
            &mut p,
            |_| true,
            |s| {
                originals.push(*s);
                true
            },
        )
        .unwrap();
        let first = &originals[0];
        let raw = atomfast_core::raw::decode(first).unwrap();
        let boundary = Boundary::boot(volume.instance, raw.meta.boot);
        let end = raw.mono_us + 101;
        let e = Evidence {
            source_index: 1,
            binding: TimeBinding {
                dictionary_revision: 0x200000001,
                boundary,
                origin: Origin::Ntp,
                quality: Quality::Ntp,
                confirmed: true,
                anchor: Anchor {
                    id: 0x300000001,
                    revision: 0x400000001,
                    at: Mark {
                        mono_us: raw.mono_us + 100,
                        ..boundary.first
                    },
                    utc_us: 1700000000000100,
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
        let index = journal
            .save_clock(e, (boundary, end), &mut d, &mut p)
            .unwrap();
        let corrected = journal
            .refine_step(profile.targets, &mut d, &mut m, &mut p)
            .unwrap()
            .unwrap();
        assert_eq!(
            atomfast_core::raw::decode(&corrected)
                .unwrap()
                .meta
                .dictionary_index,
            index
        );
        assert!(journal
            .refine_step(profile.targets, &mut d, &mut m, &mut p)
            .unwrap()
            .is_none());
        let task = Task::restore(Radio::default(), active.selection, active.peer).unwrap();
        reopened = Owner::attach(
            Gateway::new(task, Gap),
            Media::new(&mut chip).unwrap(),
            Some(active),
        )
        .unwrap();
        reopened
            .open_local(volume, &mut pages, &mut d, &mut m, &mut p)
            .unwrap()
    } else {
        owner
    };
    let mut storage = [[0; 1024]; 2];
    let mut q = Flush::new(
        owner.dependencies(1, &mut storage, &mut p).unwrap(),
        10,
        4096,
    )
    .unwrap();
    if let Overflow::Outage { http, committed } = mode {
        use atomfast_gateway::{
            http::{Access, Method},
            pg_pair::Pair,
        };
        let mut now = 40;
        // No queue process or open witness file during the simulated outage.
        drop(proof);
        let attest = || {
            let mut proof = Controlled::open(&pin, &log, A.target, [8; 24], 5).unwrap();
            let mut queue = Queue::start(Command::new("docker").args([
                "--context",
                "desktop-linux",
                "exec",
                "-i",
                &id,
                "psql",
                "-d",
                &db,
                "-c",
                "SET SESSION AUTHORIZATION af_witness_probe",
            ]))
            .unwrap();
            queue.turn(&mut proof, [7; 24], 0).unwrap()
        };
        let mut answer = [0u8; 2048];
        for pass in 0..7u8 {
            let goal = match pass {
                0 | 1 => 41,
                2 => 42,
                _ => 43,
            };
            while owner.local_records() < goal {
                now += 1;
                assert!(now < 150);
                owner
                    .local_cycle(
                        now,
                        Buffer::Scratch(&mut bytes),
                        profile,
                        &mut d,
                        &mut m,
                        &mut p,
                    )
                    .unwrap();
            }
            if pass > 0 {
                assert!(q.restart(10, 4096));
            }
            owner.freeze_delivery(&mut q, &mut p).unwrap();
            let start = Instant::now();
            let tick = || start.elapsed().as_micros() as u64 + 2;
            let scope = owner.grant_scope(0).unwrap();
            let mut rx = [0; RESPONSE];
            let mut inserts = 0;
            let mut cut = false;
            let mut sent = Vec::new();
            macro_rules! drive {
                ($open:ident) => {{
                    let (mail, mut worker, join) =
                        $open(scope, q.accounting_area(), 110 + pass, start);
                    let mut pair = Pair::new(mail, None);
                    for _ in 0..64 {
                        if !q.more() {
                            break;
                        }
                        if let Some((n, ok)) = pair
                            .drive(&mut owner, &mut q, || Ok(tick()), work!())
                            .map_err(|c| c as u8)
                            .unwrap()
                        {
                            assert!(ok);
                            inserts += n;
                        }
                        if !q.raw_pending() {
                            worker
                                .step(|| Some(tick()), thread::yield_now, &mut rx)
                                .unwrap();
                            continue;
                        }
                        let a = q.pending().unwrap();
                        if pass == 3 && !committed {
                            assert_eq!(
                                owner
                                    .flush_reply(&mut q, a, None, || None, work!())
                                    .unwrap(),
                                Reception::Lost
                            );
                            cut = true;
                            break;
                        }
                        RAW_WIRE.set(Some(Vec::new()));
                        assert!(worker
                            .step(|| Some(tick()), thread::yield_now, &mut rx)
                            .unwrap());
                        let wire = RAW_WIRE.take().unwrap();
                        let prefix = a.response_header(1).unwrap();
                        let at = wire
                            .windows(121)
                            .position(|part| part == &prefix[..121])
                            .unwrap();
                        let count = usize::from(wire[at + 123]);
                        let len = HEADER + count * atomfast_core::batch::WIDTH;
                        assert_eq!(
                            wire[at..at + HEADER],
                            atomfast_core::batch::request_header(&a, count, len).unwrap()
                        );
                        for bytes in
                            wire[at + HEADER..at + len].chunks_exact(atomfast_core::batch::WIDTH)
                        {
                            let r = Raw::decode(bytes).unwrap();
                            sent.push((r.position.seq, r.position.operation));
                        }
                        if pass == 3 && sent.contains(&(43, Operation::Insert)) {
                            assert_eq!(
                                owner
                                    .flush_reply(&mut q, a, None, || None, work!())
                                    .unwrap(),
                                Reception::Lost
                            );
                            cut = true;
                            break;
                        }
                    }
                    drop(pair);
                    drop(worker);
                    join.join().unwrap();
                }};
            }
            if http == (pass < 4) {
                drive!(http_connect)
            } else {
                drive!(connect)
            }
            assert_eq!(cut, pass == 3);
            assert!(cut || !q.more());
            assert!(q.pending().is_none());
            let status = owner.pg_command(
                Method::Get,
                "/api/pg/status",
                &[],
                Access {
                    authorized: true,
                    command: access,
                },
                &mut [0; 1024],
                &mut p,
                &mut answer,
            );
            assert_eq!(status.status, 200);
            let text = std::str::from_utf8(status.json).unwrap();
            let debt = match pass {
                0 => 41,
                1 => 0,
                2 => 1,
                3 => 2,
                4 | 5 if !committed => 1,
                _ => 0,
            };
            assert!(
                text.contains(&format!("\"raw_unconfirmed\":{debt},")),
                "pass {pass} {sent:?} {text}"
            );
            let states = text
                .split_once("\"raw_states\":[")
                .unwrap()
                .1
                .split_once(']')
                .unwrap()
                .0;
            let states: Vec<u32> = states.split(',').map(|v| v.parse().unwrap()).collect();
            assert_eq!(states.len(), 7);
            assert_eq!(states[4], goal - debt);
            assert_eq!(states.iter().sum::<u32>(), goal);
            assert_eq!(&states[5..], &[0, 0]);
            match pass {
                0 => {
                    assert_eq!(inserts, 41);
                    assert_eq!(attest(), 43);
                }
                1 => assert_eq!(inserts, 0),
                2 => {
                    assert_eq!(inserts, 1);
                    assert!(text.contains("\"raw_stored\":1,"));
                }
                3 => {
                    assert_eq!(attest(), 1 + usize::from(committed));
                }
                4 => {
                    assert!(
                        sent.contains(&(42, Operation::Verify))
                            && sent.contains(&(43, Operation::Verify)),
                        "{sent:?}"
                    );
                    assert_eq!(inserts, 0);
                }
                5 if !committed => {
                    assert_eq!(sent, [(43, Operation::Insert)]);
                    assert_eq!(inserts, 1);
                    assert_eq!(states[3], 1);
                    assert_eq!(attest(), 1);
                }
                6 if !committed => {
                    assert_eq!(sent, [(43, Operation::Verify)]);
                    assert_eq!(inserts, 0);
                }
                _ => {
                    assert!(sent.is_empty());
                    assert_eq!(inserts, 0);
                }
            }
        }
        assert_eq!(attest(), 0);
        assert_eq!(std::fs::metadata(&log).unwrap().len(), 47 * 256);
        return;
    }
    if dual {
        use atomfast_gateway::pg_pair::Pair;
        for pass in 0..2 {
            if events {
                assert!(q.restart_with_event_source(10, 4096, true));
            } else if pass == 1 {
                assert!(q.restart(10, 4096));
            }
            owner.freeze_delivery(&mut q, &mut p).unwrap();
            if pass == 0 {
                // Twelve rows of history plus eight arrivals after the cut.
                for i in 40..60 {
                    owner
                        .local_cycle(
                            i,
                            Buffer::Scratch(&mut bytes),
                            profile,
                            &mut d,
                            &mut m,
                            &mut p,
                        )
                        .unwrap();
                    if owner.local_records() == 20 {
                        break;
                    }
                }
                assert_eq!(owner.local_records(), 20);
            }
            let start = Instant::now();
            let now = || start.elapsed().as_micros() as u64 + 2;
            let (a, mut first, j1) = connect(
                owner.grant_scope(0).unwrap(),
                q.accounting_area(),
                50 + pass,
                start,
            );
            let (b, mut second, j2) = connect(
                owner.grant_scope(1).unwrap(),
                q.accounting_area(),
                60 + pass,
                start,
            );
            let mut mail = Pair::new(a, Some(b));
            let mut received = 0;
            let mut both = false;
            let mut rx = [[0; RESPONSE]; 2];
            for _ in 1..=32 {
                if !q.more() {
                    break;
                }
                if let Some((n, ok)) = mail
                    .drive(&mut owner, &mut q, || Ok(now()), work!())
                    .map_err(|e| e as u8)
                    .unwrap()
                {
                    assert!(ok);
                    received += n;
                }
                if q.raw_pending() && !both {
                    if let (Some(x), Some(y)) = (q.pending_for(0), q.pending_for(1)) {
                        assert_ne!(x.grant, y.grant);
                        assert_ne!(x.batch_generation, y.batch_generation);
                        for sent in [x, y] {
                            assert!(atomfast_core::loss::attempt_number(
                                volume.instance,
                                sent.attempt
                            )
                            .is_none());
                            assert_eq!(
                                atomfast_core::loss::attempt_number(
                                    volume.accounting_area.unwrap(),
                                    sent.attempt
                                ),
                                Some(sent.batch_generation)
                            );
                        }
                        both = true;
                    } else {
                        continue;
                    }
                }
                pg_bridge::step_pair(
                    &mut first,
                    &mut second,
                    || Some(now()),
                    thread::yield_now,
                    &mut rx,
                )
                .unwrap();
            }
            assert!(both && !q.more());
            assert_eq!(received, if pass == 0 { 20 } else { 0 });
            drop(mail);
            drop(first);
            drop(second);
            j1.join().unwrap();
            j2.join().unwrap();
            for (worker, token) in [(0, 7), (1, 3)] {
                let mut queue = Queue::start(Command::new("docker").args([
                    "--context",
                    "desktop-linux",
                    "exec",
                    "-i",
                    &id,
                    "psql",
                    "-d",
                    &db,
                    "-c",
                    "SET SESSION AUTHORIZATION af_witness_probe",
                ]))
                .unwrap();
                assert_eq!(
                    queue.turn(&mut proof, [token; 24], worker).unwrap(),
                    if pass == 0 {
                        22 + usize::from(events)
                    } else {
                        0
                    }
                );
            }
        }
        assert!(owner.pg_worker(owner.boot(), owner.active().unwrap().generation, true));
        owner.pg_poll(80_000_000, 10, || 0);
        assert!(owner.pg_take().is_none());
        if overflow {
            use atomfast_gateway::pg_pair::{LossQueue, LossTurn};
            use atomfast_server::{afq::Source as Entry, worker::LossRequest};
            // The first twenty records were witnessed.
            let cut = mode == Overflow::WideCut;
            let wide = cut
                || matches!(
                    mode,
                    Overflow::Wide | Overflow::Monitor | Overflow::Process | Overflow::Cycle
                );
            let count = if wide { 88 } else { 5 };
            let mut losses = 0;
            for i in 60..98260 {
                owner
                    .local_cycle(
                        i,
                        Buffer::Scratch(&mut bytes),
                        profile,
                        &mut d,
                        &mut m,
                        &mut p,
                    )
                    .unwrap();
                if owner.local_records() == 97965
                    && owner.local_loss_debt(&mut d, &mut p).unwrap().pending != 0
                {
                    losses += 1;
                    if losses == count {
                        break;
                    }
                }
            }
            assert_eq!(owner.local_loss_debt(&mut d, &mut p).unwrap().pending, 1);
            let area = volume.accounting_area.unwrap();
            let epoch = owner.active().unwrap().generation;
            let mut buffers = [[0; 2944]; 2];
            let mut tx = LossQueue::new(&mut buffers);
            let mut revision = 0;
            let start = Instant::now();
            let now = || start.elapsed().as_micros() as u64 + 2;
            let (a, mut first, mut j1) =
                connect(owner.grant_scope(0).unwrap(), Some(area), 93, start);
            if mode == Overflow::Mixed || wide {
                let (rows, size) = if wide { (44, 16384) } else { (10, 4096) };
                assert!(q.restart_with_event_source(rows, size, true));
                owner.freeze_delivery(&mut q, &mut p).unwrap();
                let (b, mut second, mut j2) =
                    connect(owner.grant_scope(1).unwrap(), Some(area), 97, start);
                let mut mail = Pair::new(a, Some(b));
                let mut rx = [[0; RESPONSE]; 2];
                let mut raw = 0;
                let mut overlap = false;
                let mut both = false;
                let mut sent = 0;
                let mut generations = [0; 2];
                let mut concurrent = 0;
                let mut interrupted = false;
                let expected = if cut { 10 } else { 8 };
                for _ in 0..120 {
                    if !q.more() {
                        break;
                    }
                    let (n, state) = mail
                        .drive_mixed(
                            &mut owner,
                            &mut q,
                            &mut tx,
                            area,
                            epoch,
                            || Ok(now()),
                            work!(),
                        )
                        .map_err(|e| e as u8)
                        .unwrap();
                    assert!(state != LossTurn::Done);
                    raw += n;
                    overlap |= q.pending().is_some() && tx.pending();
                    both |=
                        q.raw_pending() && q.pending_for(0).is_some() && q.pending_for(1).is_some();
                    for worker in 0..2 {
                        if let Some(a) = tx.pending_for(worker) {
                            let last = &mut generations[worker as usize];
                            if *last != a.batch_generation {
                                assert!(a.batch_generation > *last);
                                *last = a.batch_generation;
                                sent += 1;
                            }
                        }
                    }
                    if wide
                        && (matches!(sent, 3 | 5) || cut && sent == 7)
                        && tx.pending_for(0).is_some()
                    {
                        // Leave the first mailbox full until both are ready.
                        continue;
                    }
                    if let (Some(a), Some(b)) = (tx.pending_for(0), tx.pending_for(1)) {
                        // Fixture grants share a session, but not a permit.
                        assert_eq!(a.session, b.session);
                        assert_ne!(a.grant, b.grant);
                        assert_ne!(a.batch_generation, b.batch_generation);
                        concurrent += 1;
                    }
                    pg_bridge::step_pair(
                        &mut first,
                        &mut second,
                        || Some(now()),
                        thread::yield_now,
                        &mut rx,
                    )
                    .unwrap();
                    if cut && sent == 6 && !interrupted {
                        // Both INSERTs finished on the server. Drop the replies
                        // before the owner receives either one, then reconnect.
                        assert!(tx.pending_for(0).is_some() && tx.pending_for(1).is_some());
                        let pinned = owner.local_loss_debt(&mut d, &mut p).unwrap().pinned;
                        assert_ne!(pinned, 0);
                        drop(mail);
                        tx.suspend(&mut owner, work!())
                            .map_err(|e| e as u8)
                            .unwrap();
                        assert!(!tx.pending());
                        assert_eq!(
                            owner.local_loss_debt(&mut d, &mut p).unwrap().pinned,
                            pinned
                        );
                        drop(first);
                        drop(second);
                        j1.join().unwrap();
                        j2.join().unwrap();
                        assert!(q.restart_with_event_source(rows, size, true));
                        owner.freeze_delivery(&mut q, &mut p).unwrap();
                        let (a, left, jl) =
                            connect(owner.grant_scope(0).unwrap(), Some(area), 101, start);
                        let (b, right, jr) =
                            connect(owner.grant_scope(1).unwrap(), Some(area), 102, start);
                        mail = Pair::new(a, Some(b));
                        first = left;
                        second = right;
                        j1 = jl;
                        j2 = jr;
                        interrupted = true;
                        continue;
                    }
                    // Deferred loss receipts do not end an active raw pass.
                    // Stop immediately after the final summary batch reply.
                    if sent == expected && !tx.pending() {
                        break;
                    }
                }
                assert!(!overlap && both && raw > 0);
                assert_eq!(interrupted, cut);
                assert_eq!(
                    concurrent,
                    if cut {
                        3
                    } else if wide {
                        2
                    } else {
                        0
                    }
                );
                // Four batches each verified then inserted. Wide uses two detail batches
                // and a single summary, narrow uses one detail and two summaries.
                assert!(
                    q.more() && sent == expected,
                    "raw={raw}, loss requests={sent}"
                );
                let debt = owner.local_loss_debt(&mut d, &mut p).unwrap();
                assert_eq!(debt.pending, 1);
                let mut queue = Queue::start(Command::new("docker").args([
                    "--context",
                    "desktop-linux",
                    "exec",
                    "-i",
                    &id,
                    "psql",
                    "-d",
                    &db,
                    "-c",
                    "SET SESSION AUTHORIZATION af_witness_probe",
                ]))
                .unwrap();
                let request = LossRequest {
                    permit: [7; 24],
                    worker: 0,
                    binding: 6,
                    area,
                    revision: debt.pinned,
                };
                let sources = [
                    Entry {
                        index: 1,
                        instance: volume.instance,
                        stream: 1,
                        event: false,
                        dependencies: 0,
                    },
                    Entry {
                        index: 2,
                        instance: volume.instance,
                        stream: 8,
                        event: true,
                        dependencies: 0,
                    },
                ];
                let snap = queue.read_loss(&proof, &request, &sources).unwrap();
                assert_eq!(snap.intervals().len(), count);
                assert_eq!(
                    (snap.intervals()[0].first, snap.intervals()[count - 1].first),
                    (21, 20 + count as u64)
                );
                assert!(q.pending().is_none());
                if matches!(
                    mode,
                    Overflow::Monitor | Overflow::Process | Overflow::Cycle
                ) {
                    // The controller knows the installation, not the staged revision.
                    let hex = |v: &[u8]| v.iter().map(|b| format!("{b:02x}")).collect::<String>();
                    let mut context = [0; 72];
                    context[..24].copy_from_slice(&volume.binding.target);
                    context[24..32].copy_from_slice(&6u64.to_le_bytes());
                    context[32..48].copy_from_slice(&volume.binding.medium);
                    context[48..56].copy_from_slice(&5u64.to_le_bytes());
                    context[56..64].copy_from_slice(&6u64.to_le_bytes());
                    let policy = |floor: u64, ctx: &[u8]| {
                        format!(
                            "poll 0 6 {} {floor} 2 1 0\nsource 1 {} 1 0\nsource 2 {} 8 0\ncontext {}\n",
                            hex(&area),
                            hex(&volume.instance),
                            hex(&volume.instance),
                            hex(ctx)
                        )
                    };
                    let grants = [Some([7; 24]), Some([3; 24])];
                    let before = proof.head();
                    let mut out = Vec::new();
                    queue
                        .supervise(
                            &mut proof,
                            grants,
                            policy(debt.pinned + 1, &context).as_bytes(),
                            &mut out,
                        )
                        .unwrap();
                    assert_eq!(out, b"idle\n");
                    let mut foreign = context;
                    foreign[32] ^= 1;
                    assert!(queue
                        .supervise(
                            &mut proof,
                            grants,
                            policy(1, &foreign).as_bytes(),
                            Vec::new()
                        )
                        .is_err());
                    assert_eq!(proof.head(), before);
                    let command = if matches!(mode, Overflow::Process | Overflow::Cycle) {
                        let site = format!(
                            "s1 0 6 {} 1 0\nsite {} 5 {} {} 0 0\n",
                            hex(&area),
                            hex(&A.target),
                            hex(&volume.instance),
                            hex(&volume.binding.medium)
                        );
                        let wrong = site.replace(&hex(&volume.binding.medium), &"ff".repeat(16));
                        assert!(queue
                            .supervise(&mut proof, grants, wrong.as_bytes(), Vec::new())
                            .is_err());
                        assert_eq!(proof.head(), before);
                        site
                    } else {
                        policy(1, &context)
                    };
                    // A second policy on the private pipe must fail before processing ordinary jobs.
                    assert!(queue
                        .monitor(
                            &mut proof,
                            grants,
                            command.repeat(2).as_bytes(),
                            Vec::new(),
                            || false
                        )
                        .is_err());
                    assert_eq!(before, proof.head());
                    if mode == Overflow::Cycle {
                        use atomfast_server::witness::registry::{Mount, Registry};
                        use std::process::Stdio;
                        let mount = Mount {
                            target: A.target,
                            volume: [31; 24],
                            attachment: 17,
                            process: [32; 24],
                        };
                        let registry = root.join("cycle.registry");
                        let anchor = Registry::create(&registry, mount, &proof).unwrap().head();
                        drop(proof);
                        let run = |head: [u8; 32], attachment: u64| {
                            let mut child = Command::new(env!("CARGO_BIN_EXE_witness"))
                                .arg("cycle")
                                .arg(&pin)
                                .arg(&log)
                                .args([
                                    hex(&A.target),
                                    hex(&[8; 24]),
                                    "5".into(),
                                    format!("{},{}", hex(&[7; 24]), hex(&[3; 24])),
                                    "both".into(),
                                ])
                                .arg(&registry)
                                .args([
                                    hex(&head),
                                    hex(&mount.volume),
                                    attachment.to_string(),
                                    hex(&mount.process),
                                ])
                                .env("PATH", &root)
                                .stdin(Stdio::piped())
                                .stdout(Stdio::piped())
                                .stderr(Stdio::piped())
                                .spawn()
                                .unwrap();
                            child
                                .stdin
                                .take()
                                .unwrap()
                                .write_all(command.as_bytes())
                                .unwrap();
                            child.wait_with_output().unwrap()
                        };
                        let deny = |head, attachment| {
                            let rejected = run(head, attachment);
                            assert!(!rejected.status.success() && rejected.stdout.is_empty());
                            assert!(
                                String::from_utf8_lossy(&rejected.stderr)
                                    .contains("inactive witness mount"),
                                "{:?}",
                                rejected
                            );
                        };
                        deny(anchor, 18);
                        assert_eq!(
                            Controlled::open(&pin, &log, A.target, [8; 24], 5)
                                .unwrap()
                                .head(),
                            before
                        );
                        let cut = run(anchor, 17);
                        assert!(!cut.status.success() && cut.stdout.is_empty());
                        let reopened = Controlled::open(&pin, &log, A.target, [8; 24], 5).unwrap();
                        assert_eq!(reopened.snapshots(area).unwrap().len(), 1);
                        drop(reopened);
                        let seal = std::fs::metadata(&log).unwrap().len() / 256 - 1;
                        let replay = run(anchor, 17);
                        assert!(replay.status.success(), "{:?}", replay);
                        assert_eq!(
                            replay.stdout,
                            format!("loss 0 {} {seal}\n", debt.pinned).as_bytes()
                        );
                        let idle = run(anchor, 17);
                        assert!(idle.status.success() && idle.stdout == b"idle\n");
                        let prior = std::fs::read(&log).unwrap();
                        let mut reg = Registry::open(&registry, anchor).unwrap();
                        reg.begin(mount, 5, [33; 24]).unwrap();
                        let closing = reg.head();
                        drop(reg);
                        deny(closing, 17);
                        let stale = run(anchor, 17);
                        assert!(!stale.status.success() && stale.stdout.is_empty());
                        assert_eq!(prior, std::fs::read(&log).unwrap());
                        proof = Controlled::open(&pin, &log, A.target, [8; 24], 5).unwrap();
                        assert_eq!(proof.snapshots(area).unwrap().len(), 1);
                    } else if mode == Overflow::Process {
                        drop(proof);
                        let launch = || {
                            use std::process::Stdio;
                            let mut child = Command::new(env!("CARGO_BIN_EXE_witness"))
                                .arg("monitor")
                                .arg(&pin)
                                .arg(&log)
                                .args([
                                    hex(&A.target),
                                    hex(&[8; 24]),
                                    "5".into(),
                                    format!("{},{}", hex(&[7; 24]), hex(&[3; 24])),
                                    "both".into(),
                                ])
                                .env("PATH", &root)
                                .stdin(Stdio::piped())
                                .stdout(Stdio::piped())
                                .stderr(Stdio::piped())
                                .spawn()
                                .unwrap();
                            child
                                .stdin
                                .take()
                                .unwrap()
                                .write_all(command.as_bytes())
                                .unwrap();
                            child
                        };
                        let finish = |mut child: std::process::Child| {
                            let deadline = Instant::now() + Duration::from_secs(30);
                            while child.try_wait().unwrap().is_none() {
                                if Instant::now() >= deadline {
                                    let _ = child.kill();
                                    let _ = child.wait();
                                    panic!("witness did not stop");
                                }
                                thread::sleep(Duration::from_millis(20));
                            }
                            child.wait_with_output().unwrap()
                        };
                        let first_run = finish(launch());
                        assert!(!first_run.status.success() && first_run.stdout.is_empty());
                        let reopened = Controlled::open(&pin, &log, A.target, [8; 24], 5).unwrap();
                        assert_eq!(
                            reopened.snapshots(area).unwrap().len(),
                            1,
                            "{}",
                            String::from_utf8_lossy(&first_run.stderr)
                        );
                        let len = std::fs::metadata(&log).unwrap().len() as usize;
                        let seal = len / 256 - 1;
                        let head = reopened.head();
                        drop(reopened);
                        let sealed = std::fs::read(&log).unwrap();
                        assert_eq!(&sealed[seal * 256 + 224..], &head);
                        assert_eq!(sealed[seal * 256], 6);
                        assert_eq!(&sealed[seal * 256 + 48..seal * 256 + 52], &[0; 4]);
                        let mut second_run = launch();
                        let stdout = second_run.stdout.take().unwrap();
                        let (notify, received) = std::sync::mpsc::channel();
                        let reader = thread::spawn(move || {
                            let mut pipe = io::BufReader::new(stdout);
                            let mut line = String::new();
                            io::BufRead::read_line(&mut pipe, &mut line).unwrap();
                            let _ = notify.send(line);
                            let mut tail = Vec::new();
                            pipe.read_to_end(&mut tail).unwrap();
                            tail
                        });
                        let line = received.recv_timeout(Duration::from_secs(30));
                        let exclusive = Controlled::open(&pin, &log, A.target, [8; 24], 5).is_err();
                        let live = second_run.try_wait().unwrap().is_none();
                        // Expire the isolated attester after a successful replay.
                        let status=Command::new("docker").args(["--context","desktop-linux","exec",&id,
                            "psql","-Xq","-v","ON_ERROR_STOP=1","-d",&db,"-c",
                            "UPDATE atomfast.attester SET expires=clock_timestamp() WHERE principal='af_witness_probe'"]).status().unwrap();
                        let stopped = finish(second_run);
                        assert!(status.success() && exclusive && live);
                        assert_eq!(line.unwrap(), format!("loss 0 {} {seal}\n", debt.pinned));
                        assert!(!stopped.status.success());
                        let reason = String::from_utf8_lossy(&stopped.stderr);
                        assert!(
                            reason.contains("inactive witness grant")
                                && reason.contains("PermissionDenied"),
                            "{reason}"
                        );
                        assert!(reader.join().unwrap().is_empty());
                        proof = Controlled::open(&pin, &log, A.target, [8; 24], 5).unwrap();
                        // The monitor can drain more raw jobs between receipt and revocation.
                        // The entire old chain, including its accounting seal, must be immutable.
                        let final_head = proof.head();
                        drop(proof);
                        let after = std::fs::read(&log).unwrap();
                        assert!(after.starts_with(&sealed));
                        assert_eq!(after.len() % 256, 0);
                        assert!(after[len..].chunks_exact(256).all(|b| b[0] == 3));
                        assert_eq!(&after[after.len() - 32..], &final_head);
                        proof = Controlled::open(&pin, &log, A.target, [8; 24], 5).unwrap();
                        eprintln!(
                            "seal={seal} raw_append={} stop={}",
                            (after.len() - len) / 256,
                            String::from_utf8_lossy(&stopped.stderr)
                        );
                        assert_eq!(proof.snapshots(area).unwrap().len(), 1);
                    } else {
                        let once = || {
                            let mut run = true;
                            move || std::mem::take(&mut run)
                        };
                        assert!(queue
                            .monitor(&mut proof, grants, command.as_bytes(), Vec::new(), once())
                            .is_err());
                        assert_eq!(proof.snapshots(area).unwrap().len(), 1);
                        drop(proof);
                        proof = Controlled::open(&pin, &log, A.target, [8; 24], 5).unwrap();
                        out.clear();
                        queue
                            .monitor(&mut proof, grants, command.as_bytes(), &mut out, once())
                            .unwrap();
                        let head = proof.head();
                        assert_eq!(proof.snapshots(area).unwrap().len(), 1);
                        queue
                            .supervise(&mut proof, grants, command.as_bytes(), &mut out)
                            .unwrap();
                        let output = String::from_utf8(out).unwrap();
                        assert!(
                            output.starts_with(&format!("loss 0 {} ", debt.pinned))
                                && output.ends_with("\nidle\n")
                        );
                        assert_eq!(head, proof.head());
                    }
                    assert_eq!(owner.local_loss_debt(&mut d, &mut p).unwrap().pending, 1);
                    for revoked in [true, false] {
                        if revoked && mode != Overflow::Process {
                            continue;
                        }
                        tx.suspend(&mut owner, work!())
                            .map_err(|e| e as u8)
                            .unwrap();
                        for _ in 0..4 {
                            let state = tx
                                .turn(&mut owner, &mut mail, area, epoch, || Ok(now()), work!())
                                .map_err(|e| e as u8)
                                .unwrap();
                            if state == LossTurn::Done {
                                break;
                            }
                            pg_bridge::step_pair(
                                &mut first,
                                &mut second,
                                || Some(now()),
                                thread::yield_now,
                                &mut rx,
                            )
                            .unwrap();
                        }
                        if revoked {
                            let held = owner.local_loss_debt(&mut d, &mut p).unwrap();
                            assert_eq!((held.pending, held.pinned, held.full), (1, debt.pinned, 0));
                            let status = Command::new("docker").args([
                                "--context","desktop-linux","exec",&id,"psql","-Xq","-v","ON_ERROR_STOP=1","-d",&db,"-c",
                                "UPDATE atomfast.attester SET expires=clock_timestamp()+interval '1 hour' WHERE principal='af_witness_probe'"
                            ]).status().unwrap();
                            assert!(status.success());
                        }
                    }
                    let final_debt = owner.local_loss_debt(&mut d, &mut p).unwrap();
                    assert_eq!(
                        (final_debt.pending, final_debt.pinned, final_debt.full),
                        (0, 0, debt.pinned)
                    );
                }
                tx.abort(&mut owner, work!()).map_err(|e| e as u8).unwrap();
                drop(mail);
                drop(first);
                drop(second);
                j1.join().unwrap();
                j2.join().unwrap();
                return;
            }
            let mut mail = Pair::new(a, None);
            let mut rx = [0; RESPONSE];
            let mut witnessed = false;
            let mut requests = 0;
            let mut reconnects = 0;
            let mut lost_reply = false;
            for turn in 0..48 {
                let state = tx
                    .turn(&mut owner, &mut mail, area, epoch, || Ok(now()), work!())
                    .map_err(|e| e as u8)
                    .unwrap();
                if turn == 0 {
                    revision = owner.local_loss_debt(&mut d, &mut p).unwrap().pinned;
                    assert_ne!(revision, 0);
                }
                if turn == 1 {
                    assert!(tx.pending());
                    tx.abort(&mut owner, work!()).map_err(|e| e as u8).unwrap();
                    assert!(!tx.pending());
                    drop(mail);
                    drop(first);
                    j1.join().unwrap();
                    let (a, b, c) = connect(owner.grant_scope(0).unwrap(), Some(area), 94, start);
                    mail = Pair::new(a, None);
                    first = b;
                    j1 = c;
                    continue;
                }
                first
                    .step(|| Some(now()), thread::yield_now, &mut rx)
                    .unwrap();
                if state == LossTurn::Done {
                    break;
                }
                assert_eq!(
                    owner.local_loss_debt(&mut d, &mut p).unwrap().pinned,
                    revision
                );
                if tx.pending() {
                    requests += 1;
                }
                // Lose the reply to the grouped interval INSERT, then three
                // verification replies on fresh connections.
                let drop_reply = tx.pending()
                    && ((reconnects == 1 && requests == 2)
                        || ((2..=4).contains(&reconnects) && requests == 1));
                if drop_reply {
                    lost_reply = true;
                }
                if drop_reply || (requests == 2 && !tx.pending()) {
                    // Short grant windows. Start a fresh connection every
                    // two completed requests, with the same installation.
                    tx.suspend(&mut owner, work!())
                        .map_err(|e| e as u8)
                        .unwrap();
                    drop(mail);
                    drop(first);
                    j1.join().unwrap();
                    reconnects += 1;
                    requests = 0;
                    let (a, b, c) = connect(
                        owner.grant_scope(0).unwrap(),
                        Some(area),
                        94 + reconnects,
                        start,
                    );
                    mail = Pair::new(a, None);
                    first = b;
                    j1 = c;
                }
                if state == LossTurn::Deferred {
                    assert!(!witnessed);
                    assert_eq!(owner.local_loss_debt(&mut d, &mut p).unwrap().pending, 1);
                    let mut queue = Queue::start(Command::new("docker").args([
                        "--context",
                        "desktop-linux",
                        "exec",
                        "-i",
                        &id,
                        "psql",
                        "-d",
                        &db,
                        "-c",
                        "SET SESSION AUTHORIZATION af_witness_probe",
                    ]))
                    .unwrap();
                    let request = LossRequest {
                        permit: [7; 24],
                        worker: 0,
                        binding: 6,
                        area,
                        revision,
                    };
                    let sources = [
                        Entry {
                            index: 1,
                            instance: volume.instance,
                            stream: 1,
                            event: false,
                            dependencies: 0,
                        },
                        Entry {
                            index: 2,
                            instance: volume.instance,
                            stream: 8,
                            event: true,
                            dependencies: 0,
                        },
                    ];
                    let mut ctx = [0; 72];
                    ctx[..24].copy_from_slice(&volume.binding.target);
                    ctx[24..32].copy_from_slice(&6u64.to_le_bytes());
                    ctx[32..48].copy_from_slice(&volume.binding.medium);
                    ctx[48..56].copy_from_slice(&5u64.to_le_bytes());
                    ctx[56..64].copy_from_slice(&6u64.to_le_bytes());
                    let snapshot = queue.read_loss(&proof, &request, &sources).unwrap();
                    assert_eq!(snapshot.intervals().len(), 5);
                    assert_eq!(snapshot.intervals()[4].first, 25);
                    assert_eq!(snapshot.intervals()[0].first, 21);
                    // tests/loss_grant.sql deliberately drops only the first
                    // receipt after the independent journal has been pinned.
                    let before = proof.head();
                    assert!(queue
                        .attest_loss(&mut proof, &request, &sources, &[ctx])
                        .is_err());
                    let pinned = proof.head();
                    assert_ne!(before, pinned);
                    assert_eq!(owner.local_loss_debt(&mut d, &mut p).unwrap().pending, 1);
                    queue
                        .attest_loss(&mut proof, &request, &sources, &[ctx])
                        .unwrap();
                    assert_eq!(owner.local_loss_debt(&mut d, &mut p).unwrap().pending, 1);
                    assert_eq!(proof.head(), pinned);
                    witnessed = true;
                }
            }
            assert!(
                witnessed && lost_reply && !tx.pending() && reconnects >= 6,
                "reconnects {reconnects}, witnessed {witnessed}"
            );
            tx.abort(&mut owner, work!()).map_err(|e| e as u8).unwrap();
            assert!(
                tx.turn(&mut owner, &mut mail, area, epoch, || Ok(now()), work!())
                    .map_err(|e| e as u8)
                    .unwrap()
                    == LossTurn::Done
            );
            let debt = owner.local_loss_debt(&mut d, &mut p).unwrap();
            assert_eq!((debt.pending, debt.pinned, debt.full), (0, 0, revision));
            drop(mail);
            drop(first);
            j1.join().unwrap();
        }
        return;
    }
    if missing {
        use atomfast_gateway::pg_pair::Pair;
        // The original is claimed, but the connection fails before its write.
        // The resumed scan reaches the correction before that original.
        let mut rx = [0; RESPONSE];
        for pass in 0..5u8 {
            if pass > 0 {
                assert!(q.restart(10, 4096));
            }
            let start = Instant::now();
            let now = || start.elapsed().as_micros() as u64 + 2;
            let (a, mut worker, join) = connect(
                owner.grant_scope(0).unwrap(),
                q.accounting_area(),
                80 + pass,
                start,
            );
            let mut mail = Pair::new(a, None);
            let mut inserts = 0;
            let mut failed = false;
            let mut raw_jobs = 0;
            for _ in 1..=40 {
                if !q.more() {
                    break;
                }
                let was_pending = q.raw_pending();
                if let Some((n, ok)) = mail
                    .drive(&mut owner, &mut q, || Ok(now()), work!())
                    .map_err(|c| c as u8)
                    .unwrap()
                {
                    inserts += n;
                    if !ok {
                        assert!(
                            !q.more(),
                            "dependency failure must not abort the rest of the scan"
                        );
                        failed = true;
                        break;
                    }
                }
                if !was_pending && q.raw_pending() {
                    raw_jobs += 1;
                    if pass == 0 {
                        let sent = q.pending().unwrap();
                        assert_eq!(
                            owner
                                .flush_reply(&mut q, sent, None, || None, work!())
                                .unwrap(),
                            Reception::Lost
                        );
                        break;
                    }
                }
                worker
                    .step(|| Some(now()), thread::yield_now, &mut rx)
                    .unwrap();
            }
            assert_eq!(raw_jobs, [1, 2, 2, 2, 1][pass as usize], "pass {pass}");
            assert_eq!(inserts, u64::from(pass == 2));
            assert_eq!(failed, matches!(pass, 1 | 2));
            drop(mail);
            drop(worker);
            join.join().unwrap();
            let mut queue = Queue::start(Command::new("docker").args([
                "--context",
                "desktop-linux",
                "exec",
                "-i",
                &id,
                "psql",
                "-d",
                &db,
                "-c",
                "SET SESSION AUTHORIZATION af_witness_probe",
            ]))
            .unwrap();
            assert_eq!(
                queue.turn(&mut proof, [7; 24], 0).unwrap(),
                [2, 1, 1, 1, 0][pass as usize]
            );
        }
        assert_eq!(std::fs::metadata(&log).unwrap().len(), 7 * 256);
        assert_eq!(owner.local_records(), 2);
        return;
    }
    let mut original = None;
    let mut rx = [0; RESPONSE];
    let mut revised = None;
    let mut times = 0;
    for pass in 0..if change || correction { 4 } else { 2 } {
        if change && pass == 2 {
            use atomfast_gateway::http::{Access, Method};
            let old = owner.active().unwrap().generation;
            assert_eq!(
                owner
                    .pg_config(
                        Method::Post,
                        br#"{"interval_s":17}"#,
                        Access {
                            authorized: true,
                            command: access
                        },
                        &mut [0; 1024],
                        &mut p,
                        &mut [0; 768]
                    )
                    .status,
                200
            );
            assert_eq!(owner.active().unwrap().generation, old + 1);
            for i in 12..24 {
                if matches!(
                    owner
                        .local_cycle(
                            i,
                            Buffer::Scratch(&mut bytes),
                            profile,
                            &mut d,
                            &mut m,
                            &mut p
                        )
                        .unwrap(),
                    Cycle::Reading(..)
                ) {
                    break;
                }
            }
            assert_eq!(owner.local_records(), 2);
        }
        times = pass * 20_000_000;
        let g = owner.active().unwrap().generation;
        assert!(owner.pg_worker(owner.boot(), g, true));
        if pass >= 1 {
            assert!(q.restart(10, 4096));
        }
        owner.pg_poll(times, 10, || 0);
        let t = owner.pg_take().unwrap();
        assert_eq!(t.action(), Action::Flush);
        let start = Instant::now();
        let tick = || start.elapsed().as_micros() as u64 + 2;
        if let Overflow::Switch(http_first) = mode {
            use atomfast_gateway::{cold::dispatch::Route, pg_pair::Pair};
            let scope = owner.grant_scope(0).unwrap();
            let area = q.accounting_area();
            let writing = pass == 0 || correction && pass == 1;
            let http = http_first == writing;
            let corrected = correction && pass % 2 == 1;
            let nonce = 40 + pass as u8;
            // The same journal and witness survive the loss. Only the network
            // worker and grant are replaced. Never feed the first receipt back.
            macro_rules! exercise {
                ($open:ident,$route:expr) => {{
                    let (mail, mut worker, join) = $open(scope, area, nonce, start);
                    assert!(mail.route() == $route);
                    let mut pair = Pair::new(mail, None);
                    let mut finished = false;
                    for _ in 0..16 {
                        let pending = q.raw_pending();
                        let progress = pair
                            .drive(&mut owner, &mut q, || Ok(tick()), work!())
                            .map_err(|c| c as u8)
                            .unwrap();
                        if pending {
                            assert!(!writing);
                            assert_eq!(progress, Some((0, true)));
                            assert!(q.pending().is_none());
                            finished = true;
                            break;
                        }
                        if q.raw_pending() {
                            RAW_WIRE.set(Some(Vec::new()));
                        }
                        if worker
                            .step(|| Some(tick()), thread::yield_now, &mut rx)
                            .unwrap()
                            && q.raw_pending()
                        {
                            let a = q.pending().unwrap();
                            assert_eq!(
                                (a.target, a.database_generation, a.binding_revision),
                                (scope.target, scope.generation, scope.revision)
                            );
                            let wire = RAW_WIRE.take().unwrap();
                            let n = HEADER + atomfast_core::batch::WIDTH;
                            let head = atomfast_core::batch::request_header(&a, 1, n).unwrap();
                            let offset =
                                wire.windows(HEADER).position(|part| part == head).unwrap();
                            let row = Raw::decode(&wire[offset + HEADER..offset + n]).unwrap();
                            assert_eq!(row.position.instance, scope.instance);
                            assert_eq!(row.position.stream, 1);
                            assert_eq!(row.position.seq, 1);
                            assert_eq!(row.position.version, if corrected { 2 } else { 1 });
                            assert_eq!(row.previous, u32::from(corrected));
                            assert_eq!(
                                row.position.operation,
                                match (writing, corrected) {
                                    (false, _) => Operation::Verify,
                                    (true, false) => Operation::Insert,
                                    (true, true) => Operation::CorrectTime,
                                }
                            );
                            if corrected {
                                assert_eq!(row.dictionary_revision, 0x200000001);
                                assert_eq!(
                                    i64::from_le_bytes(row.slot[40..48].try_into().unwrap()),
                                    1700000000000000
                                );
                            }
                            let saved = if corrected {
                                &mut revised
                            } else {
                                &mut original
                            };
                            if writing {
                                assert!(saved.replace(*row.slot).is_none());
                            } else {
                                assert_eq!(saved.as_ref(), Some(row.slot));
                            }
                            if writing {
                                assert_eq!(
                                    owner
                                        .flush_reply(&mut q, a, None, || None, work!())
                                        .unwrap(),
                                    Reception::Lost
                                );
                                finished = true;
                                break;
                            }
                        }
                    }
                    assert!(finished);
                    drop(pair);
                    drop(worker);
                    join.join().unwrap();
                }};
            }
            if http {
                exercise!(http_connect, Route::Http)
            } else {
                exercise!(connect, Route::Postgres)
            }
        } else {
            let (mut mail, mut worker, join) = connect(
                owner.grant_scope(0).unwrap(),
                q.accounting_area(),
                40 + pass as u8,
                start,
            );
            let mut delivered = false;
            for _ in 0..10 {
                let a = mail
                    .attempt(tick(), owner.next_delivery_generation().unwrap())
                    .unwrap();
                let Some(packet) = owner
                    .flush_request(&mut q, a, || mail.active(a, tick()), work!())
                    .unwrap()
                else {
                    assert!(q.more());
                    continue;
                };
                let raw = q.raw_pending();
                if raw {
                    let r = Raw::decode(&packet.bytes[HEADER..]).unwrap();
                    if pass == 0 {
                        assert_eq!(r.position.operation, Operation::Insert);
                        original = Some(*r.slot);
                    // A new pass resumes at the physical successor. Both writes
                    // commit before their individual lost replies are reconciled.
                    } else if pass == if correction { 2 } else { 1 } {
                        assert_eq!(r.position.operation, Operation::Verify);
                        assert_eq!(original.as_ref(), Some(r.slot));
                    } else if correction {
                        assert_eq!(r.dictionary_revision, 0x200000001);
                        assert_eq!(r.position.version, 2);
                        assert_eq!(r.previous, 1);
                        assert_eq!(&r.slot[8..40], &original.unwrap()[8..40]);
                        assert_eq!(
                            i64::from_le_bytes(r.slot[40..48].try_into().unwrap()),
                            1700000000000000
                        );
                        if pass == 1 {
                            assert_eq!(r.position.operation, Operation::CorrectTime);
                            revised = Some(*r.slot);
                        } else {
                            assert_eq!(r.position.operation, Operation::Verify);
                            assert_eq!(revised.as_ref(), Some(r.slot));
                        }
                    } else {
                        assert_eq!(r.dictionary_revision, 3);
                        assert_eq!(
                            u64::from_le_bytes(r.slot[48..56].try_into().unwrap()),
                            owner.active().unwrap().generation
                        );
                        assert_ne!(original.as_ref(), Some(r.slot));
                        if pass == 2 {
                            assert_eq!(r.position.operation, Operation::Insert);
                            revised = Some(*r.slot);
                        } else {
                            assert_eq!(r.position.operation, Operation::Verify);
                            assert_eq!(revised.as_ref(), Some(r.slot));
                        }
                    }
                }
                assert!(mail.submit(tick(), packet.binding, a, packet.bytes));
                assert!(worker
                    .step(|| Some(tick()), thread::yield_now, &mut rx)
                    .unwrap());
                let reply = mail.receive(tick()).unwrap().unwrap();
                assert_eq!(reply.sent, a);
                if raw && (pass == 0 || correction && pass == 1) {
                    assert_eq!(
                        q.raw_receipts(&reply.envelope),
                        Some((u64::from(pass == 0), true))
                    );
                    assert_eq!(
                        owner
                            .flush_reply(&mut q, a, None, || None, work!())
                            .unwrap(),
                        Reception::Lost
                    );
                    delivered = true;
                    break;
                }
                if raw {
                    assert_eq!(
                        q.raw_receipts(&reply.envelope),
                        Some((u64::from(change && pass == 2), true))
                    );
                }
                assert_eq!(
                    owner
                        .flush_reply(
                            &mut q,
                            a,
                            Some(&reply.envelope),
                            || mail.active(a, tick()),
                            work!()
                        )
                        .unwrap(),
                    Reception::Processed
                );
                if raw {
                    delivered = true;
                    break;
                }
            }
            assert!(delivered);
            drop(worker);
            drop(mail);
            join.join().unwrap();
        }
        let code = if pass == 0 || correction && pass == 1 {
            ResultCode::Network
        } else {
            ResultCode::Ok
        };
        assert!(owner.pg_finish_at(t, code, 1, u64::from(change && pass == 2), times + 1000, 0));
        let mut queue = Queue::start(Command::new("docker").args([
            "--context",
            "desktop-linux",
            "exec",
            "-i",
            &id,
            "psql",
            "-d",
            &db,
            "-c",
            "SET SESSION AUTHORIZATION af_witness_probe",
        ]))
        .unwrap();
        assert_eq!(
            queue.turn(&mut proof, [7; 24], 0).unwrap(),
            match pass {
                0 => 3,
                n if n == if correction { 1 } else { 2 } => 2,
                _ => 0,
            }
        );
        if !change && !correction && pass == 0 {
            use atomfast_core::loss::{Interval, Role, RESTORE_UNCERTAIN};
            use atomfast_server::witness::Review;
            let lost = Interval {
                stream: 1,
                boot: 0,
                start_us: 0,
                end_us: 0,
                first: 1,
                version: 1,
                basis: 1,
                attempt: 0,
                flags: RESTORE_UNCERTAIN,
                role: Role::Independent,
                additional: 0,
            };
            let mut context = [0; 72];
            context[..24].copy_from_slice(&volume.binding.target);
            context[24..32].copy_from_slice(&volume.binding.revision.to_le_bytes());
            context[32..48].copy_from_slice(&volume.binding.medium);
            context[48..56].copy_from_slice(&volume.binding.database_generation.to_le_bytes());
            context[56..64].copy_from_slice(&volume.binding.revision.to_le_bytes());
            let original = proof.head();
            for (seq, expected) in [
                (1, Review::Confirmed),
                (2, Review::Unproven),
                (1, Review::Confirmed),
            ] {
                let v = Interval { first: seq, ..lost }.encode().unwrap();
                assert_eq!(
                    queue
                        .review_eviction(&proof, [7; 24], 0, volume.instance, &context, &v)
                        .unwrap(),
                    expected
                );
                assert!(queue
                    .review_eviction(&proof, [7; 24], 0, [11; 24], &context, &v)
                    .is_err());
                assert!(queue
                    .review_eviction(&proof, [6; 24], 0, volume.instance, &context, &v)
                    .is_err());
            }
            for offset in [0, 24, 48, 56, 64, 71, 72] {
                let mut other = context;
                if offset == 72 {
                    other[24] ^= 1;
                    other[56] ^= 1;
                } else {
                    other[offset] ^= 1;
                }
                assert!(queue
                    .review_eviction(
                        &proof,
                        [7; 24],
                        0,
                        volume.instance,
                        &other,
                        &lost.encode().unwrap()
                    )
                    .is_err());
            }
            assert_eq!(original, proof.head());
            let e = atomfast_server::witness::Eviction {
                instance: volume.instance,
                snapshot: 19,
                context,
                encoded: lost.encode().unwrap(),
            };
            let (outcome, n) = queue.settle_eviction(&mut proof, [7; 24], 0, e).unwrap();
            assert_eq!((outcome, n), (Review::Confirmed, 5));
            let pinned = proof.head();
            drop(proof);
            proof = Controlled::open(&pin, &log, A.target, [8; 24], 5).unwrap();
            assert_eq!(proof.saved_review(&e).unwrap(), Some(Review::Confirmed));
            assert_eq!(
                queue.settle_eviction(&mut proof, [7; 24], 0, e).unwrap(),
                (outcome, n)
            );
            let mut wrong = e;
            wrong.context[32] ^= 1;
            assert!(queue
                .settle_eviction(&mut proof, [7; 24], 0, wrong)
                .is_err());
            assert!(queue.settle_eviction(&mut proof, [6; 24], 0, e).is_err());
            assert_eq!(proof.head(), pinned);
        }
    }
    owner.pg_poll(times + 20_000_000, 10, || 0);
    assert!(owner.pg_take().is_none());
    assert_eq!(
        owner.local_records(),
        if change || correction { 2 } else { 1 }
    );
    assert_eq!(
        std::fs::metadata(&log).unwrap().len(),
        if change || correction {
            7 * 256
        } else {
            // Header, registration, two manifests, one raw version and
            // one settled eviction. A repeated lookup adds no record.
            6 * 256
        }
    );
}
