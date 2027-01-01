use atomfast_core::{
    batch::*,
    exchange::{
        Attempt, Operation,
        Outcome::{self, *},
        HEADER,
    },
    raw::SLOT_SIZE,
};
use atomfast_gateway::batch_http::*;
use atomfast_server::batches::*;
use std::collections::{BTreeMap, BTreeSet};
const A: Attempt = Attempt {
    target: [1; 24],
    session: [2; 24],
    grant: [3; 24],
    attempt: [4; 24],
    database_generation: 5,
    binding_revision: 6,
    batch_generation: 7,
    worker: 1,
};

fn slot(seq: u64) -> [u8; SLOT_SIZE] {
    let mut b = [0; SLOT_SIZE];
    b[..24].fill(9);
    b[24] = 1;
    b[28] = 47;
    b[32] = 1;
    b[36] = 1;
    b[40..48].copy_from_slice(&seq.to_le_bytes());
    b[48..56].copy_from_slice(&seq.to_le_bytes());
    b[56] = 1;
    b[64] = 1;
    b[80] = 1;
    b[93] = 1;
    b[94] = 64;
    b[105] = 38;
    b[107] = 64;
    b[112] = 1;
    b[120] = 1;
    b[128..136].copy_from_slice(&2000000u64.to_le_bytes());
    b
}
fn rows(slots: &[[u8; SLOT_SIZE]], op: Operation) -> Vec<Raw<'_>> {
    slots
        .iter()
        .map(|s| Raw::local(s, (1u64 << 45) + 3, 5, op).unwrap())
        .collect()
}
fn packet(a: &Attempt, r: &[Raw<'_>]) -> Vec<u8> {
    let mut b = vec![0xa5; LIMIT];
    let n = encode(a, r, &mut b).unwrap();
    b.truncate(n);
    b
}
// Deterministic one-source transaction fixture. No external database or witness.
#[derive(Default)]
struct Model {
    accepted: BTreeMap<u64, Vec<u8>>,
    tasks: BTreeSet<u64>,
    proof: BTreeSet<u64>,
    cut: Option<usize>,
    calls: usize,
}
impl Accept for Model {
    fn call(
        &mut self,
        _: &Attempt,
        body: &[u8],
        rows: &[Raw<'_>],
    ) -> Result<Vec<Outcome>, Failure> {
        self.calls += 1;
        let mut out = Vec::new();
        for (i, r) in rows.iter().enumerate() {
            if self.cut == Some(i) {
                return Err(Failure::Unavailable);
            }
            let seq = r.position.seq;
            let mut value = body[HEADER + i * WIDTH..HEADER + (i + 1) * WIDTH].to_vec();
            value[45] = 1;
            out.push(if !r.valid_row() {
                Invalid
            } else if let Some(old) = self.accepted.get(&seq) {
                if old != &value {
                    Conflict
                } else if self.proof.contains(&seq) {
                    Witnessed
                } else {
                    Stored
                }
            } else if r.position.operation == Operation::Verify {
                NotFound
            } else {
                self.accepted.insert(seq, value);
                assert!(self.tasks.insert(seq));
                Stored
            });
        }
        if self.cut == Some(rows.len()) {
            return Err(Failure::Unavailable);
        }
        Ok(out)
    }
}
fn send(db: &mut Model, a: &Attempt, b: &[u8]) -> Result<Vec<u8>, Failure> {
    post(db, Some(a), "POST", PATH, MIME, b)
}
fn frame(body: &[u8]) -> Vec<u8> {
    let mut f = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\n\r\n",
        body.len()
    )
    .into_bytes();
    f.extend(body);
    f
}

#[test]
fn all_commit_boundaries_and_fresh_attempt() {
    let slots: Vec<_> = (1..=64).map(slot).collect();
    let insert = rows(&slots, Operation::Insert);
    let verify = rows(&slots, Operation::Verify);
    let b = packet(&A, &insert);
    assert_eq!(b.len(), 11392);
    assert_eq!(&b[120..128], &[2, 0, 1, 64, 128, 44, 0, 0]);
    assert_eq!(&b[152..160], &[3, 0, 0, 0, 0, 32, 0, 0]);
    assert_eq!(&b[168..176], &[0, 0, 0, 0, 1, 1, 128, 0]);
    assert_eq!(&b[176..304], &slots[0][32..160]);
    let next = Attempt {
        attempt: [8; 24],
        batch_generation: 8,
        ..A
    };
    let v = packet(&next, &verify);
    let expected: Vec<_> = verify.iter().map(|r| r.position).collect();
    for k in 0..=64 {
        let mut db = Model {
            cut: Some(k),
            ..Model::default()
        };
        assert_eq!(send(&mut db, &A, &b), Err(Failure::Unavailable));
        assert_eq!(db.accepted.len(), k);
        assert_eq!(db.tasks.len(), k);
        db.cut = None;
        let f = frame(&send(&mut db, &next, &v).unwrap());
        let result = receive(Some(&next), &next, &expected, &f).unwrap().unwrap();
        for (i, item) in result.iter().enumerate() {
            assert_eq!(*item, Some(if i < k { Stored } else { NotFound }))
        }
        assert_eq!(db.accepted.len(), k);
        assert_eq!(db.tasks.len(), k);
    }
}

#[test]
fn conflict_does_not_hide_neighbours_or_create_proof() {
    let mut slots = [slot(1), slot(2), slot(3)];
    let mut db = Model::default();
    send(
        &mut db,
        &A,
        &packet(&A, &rows(&slots[1..2], Operation::Insert)),
    )
    .unwrap();
    slots[1][105] += 1;
    let r = rows(&slots, Operation::Insert);
    let positions: Vec<_> = r.iter().map(|row| row.position).collect();
    let b = packet(&A, &r);
    for outcome in [Stored, Witnessed] {
        let f = frame(&send(&mut db, &A, &b).unwrap());
        for i in 0..f.len() {
            assert_eq!(receive(Some(&A), &A, &positions, &f[..i]), Ok(None))
        }
        let answer = receive(Some(&A), &A, &positions, &f).unwrap().unwrap();
        assert_eq!(answer[..3], [Some(outcome), Some(Conflict), Some(outcome)]);
        assert_eq!(db.tasks.len(), 3);
        db.proof.extend([1, 3]);
    }
    let mut bad = b.clone();
    bad[HEADER + WIDTH + PREFIX + 127] = 1;
    let f = frame(&send(&mut db, &A, &bad).unwrap());
    assert_eq!(
        receive(Some(&A), &A, &positions, &f).unwrap().unwrap()[..3],
        [Some(Witnessed), Some(Invalid), Some(Witnessed)]
    );
}
#[test]
fn framing_and_access_before_call() {
    let slots = [slot(1)];
    let r = rows(&slots, Operation::Insert);
    let b = packet(&A, &r);
    let mut db = Model::default();
    let mut buf = [0; 512];
    let h = post_header("example.invalid", b.len(), &mut buf).unwrap();
    assert_eq!(h,b"POST /v1/batches HTTP/1.1\r\nHost: example.invalid\r\nContent-Type: application/octet-stream\r\nContent-Length: 304\r\n\r\n");
    assert!(post_header("x\r\n", b.len(), &mut buf).is_none());
    for i in 0..b.len() {
        assert!(send(&mut db, &A, &b[..i]).is_err())
    }
    for offset in [
        0, 24, 48, 72, 96, 104, 112, 120, 121, 122, 123, 124, 172, 173, 174,
    ] {
        let mut bad = b.clone();
        bad[offset] ^= 8;
        assert!(send(&mut db, &A, &bad).is_err());
    }
    assert_eq!(
        post(&mut db, None, "POST", PATH, MIME, &b),
        Err(Failure::Denied)
    );
    assert_eq!(db.calls, 0);
    let pos = [r[0].position];
    let body = send(&mut db, &A, &b).unwrap();
    for extra in [
        "Location: /\r\n",
        "Transfer-Encoding: chunked\r\n",
        "Content-Length: 192\r\n",
        "Content-Encoding: gzip\r\n",
    ] {
        let mut f=format!("HTTP/1.1 200 OK\r\n{extra}Content-Type: application/octet-stream\r\nContent-Length: 192\r\n\r\n").into_bytes();
        f.extend(&body);
        assert_eq!(receive(Some(&A), &A, &pos, &f), Err(Fault::Protocol));
    }
    for (code, err) in [
        (302, Fault::Protocol),
        (400, Fault::BadRequest),
        (403, Fault::Denied),
        (503, Fault::Unavailable),
    ] {
        let f = format!("HTTP/1.1 {code} Error\r\n\r\n");
        assert_eq!(receive(Some(&A), &A, &pos, f.as_bytes()), Err(err));
    }
    assert_eq!(receive(None, &A, &pos, &frame(&body)), Err(Fault::Denied));
}

#[test]
fn loopback_partial_io_and_close_on_unknown_commit() {
    use std::{
        io::{BufReader, Read, Write},
        net::{TcpListener, TcpStream},
        time::Duration,
    };
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let next = Attempt {
        attempt: [13; 24],
        batch_generation: 8,
        ..A
    };
    let timeout = Some(Duration::from_secs(5));
    let server = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        s.set_read_timeout(timeout).unwrap();
        s.set_write_timeout(timeout).unwrap();
        let mut input = BufReader::with_capacity(7, s.try_clone().unwrap());
        let mut db = Model::default();
        assert!(serve_one(&mut input, &mut s, "example.invalid", Some(&A), &mut db).unwrap());
        db.cut = Some(1);
        assert!(!serve_one(&mut input, &mut s, "example.invalid", Some(&next), &mut db).unwrap());
        (db.calls, db.tasks.len())
    });
    let mut s = TcpStream::connect(address).unwrap();
    s.set_read_timeout(timeout).unwrap();
    s.set_write_timeout(timeout).unwrap();
    for (a, seq) in [(A, 1), (next, 2)] {
        let slots = [slot(seq)];
        let r = rows(&slots, Operation::Insert);
        let b = packet(&a, &r);
        let mut buf = [0; OVERHEAD];
        let h = post_header("example.invalid", b.len(), &mut buf).unwrap();
        for c in h.chunks(13).chain(b.chunks(61)) {
            s.write_all(c).unwrap()
        }
        let mut frame = Vec::new();
        loop {
            let n = s.read(&mut buf[..11]).unwrap();
            assert_ne!(n, 0);
            frame.extend_from_slice(&buf[..n]);
            match receive(Some(&a), &a, &[r[0].position], &frame) {
                Ok(None) => continue,
                Ok(Some(result)) => {
                    assert_eq!(seq, 1);
                    assert_eq!(result[0], Some(Stored))
                }
                Err(e) => {
                    assert_eq!(seq, 2);
                    assert_eq!(e, Fault::Unavailable)
                }
            }
            break;
        }
    }
    assert_eq!(s.read(&mut [0; 1]).unwrap(), 0);
    assert_eq!(server.join().unwrap(), (2, 2));
}

#[test]
fn incomplete_request_never_reaches_database() {
    let slots = [slot(1)];
    let b = packet(&A, &rows(&slots, Operation::Insert));
    let mut hdr = [0; OVERHEAD];
    let mut req = post_header("example.invalid", b.len(), &mut hdr)
        .unwrap()
        .to_vec();
    req.extend(&b);
    let mut db = Model::default();
    for i in 0..req.len() {
        let mut out = Vec::new();
        assert!(!matches!(
            serve_one(
                &mut &req[..i],
                &mut out,
                "example.invalid",
                Some(&A),
                &mut db
            ),
            Ok(true)
        ));
        assert!(out.is_empty());
    }
    let mut out = Vec::new();
    assert!(!serve_one(&mut &req[..], &mut out, "other.invalid", Some(&A), &mut db).unwrap());
    assert!(out.starts_with(b"HTTP/1.1 400 "));
    assert_eq!(db.calls, 0)
}

fn backend_frame(kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut b = vec![kind];
    b.extend(((payload.len() + 4) as u32).to_be_bytes());
    b.extend(payload);
    b
}
#[test]
fn extended_query_waits_for_idle_and_rejects_late_errors() {
    use atomfast_core::pg;
    use atomfast_gateway::delivery::direct;
    let rows = [slot(1)];
    let r = Raw::local(&rows[0], 1, 2, Operation::Insert).unwrap();
    let positions = [r.position];
    let response = atomfast_server::ingest::response(&A, &[(r.position, Witnessed)]).unwrap();
    let mut data = vec![0, 1, 0, 0, 0, 192];
    data.extend(response);
    let mut wire = backend_frame(b'2', &[]);
    wire.extend(backend_frame(b'D', &data));
    let call = backend_frame(b'C', b"CALL\0");
    let idle = backend_frame(b'Z', b"I");
    let complete = [wire.clone(), call.clone(), idle.clone()].concat();
    for i in 0..complete.len() {
        assert_eq!(direct(Some(&A), &A, &positions, &complete[..i]), Ok(None))
    }
    assert_eq!(
        direct(Some(&A), &A, &positions, &complete)
            .unwrap()
            .unwrap()[0],
        Some(Witnessed)
    );
    for end in [
        backend_frame(b'Z', b"T"),
        backend_frame(b'Z', b"E"),
        backend_frame(b'E', b"Merror\0\0"),
        backend_frame(b'D', &data),
        backend_frame(b's', &[]),
    ] {
        let bad = [wire.clone(), call.clone(), end].concat();
        assert!(direct(Some(&A), &A, &positions, &bad).is_err())
    }
    assert_eq!(
        pg::reply(
            Some(&A),
            &A,
            1,
            &backend_frame(b'E', b"SERROR\0C42501\0Mclosed\0\0")
        ),
        Err(pg::Error::Grant)
    );
    assert_eq!(
        pg::reply(
            Some(&A),
            &A,
            1,
            &backend_frame(b'E', b"SERROR\0CXX000\0MC42501\0\0")
        ),
        Err(pg::Error::Backend)
    );
    let mut huge = backend_frame(b'N', &[0; 512]);
    huge.extend(&complete);
    assert_eq!(pg::reply(Some(&A), &A, 1, &huge), Err(pg::Error::Budget));
    let mut prep = [0; 128];
    let n = pg::prepare(&mut prep).unwrap();
    assert_eq!(pg::prepare(&mut prep[..n - 1]), None);
    assert!(pg::prepared(&[backend_frame(b'1', &[]), idle].concat()).unwrap());
}

#[cfg(test)]
mod isolated_pg {
    use super::*;
    use atomfast_core::pg;
    use std::{
        io::{self, Read, Write},
        process::{Child, Command, Stdio},
    };

    // Test-only bridge to a peer-authenticated Unix socket in a networkless
    // fixture container. No ports, mount points, passwords or production data.
    const RELAY: &str = r#"use IO::Socket::UNIX; alarm 20;
 my $s=IO::Socket::UNIX->new(Peer=>'/var/run/postgresql/.s.PGSQL.5432') or die;
 sub pump{my($i,$o)=@_;while(sysread($i,my $b,8192)){while(length($b)){my $n=syswrite($o,$b);die unless $n;substr($b,0,$n,'')}}}
 if(fork){pump(*STDIN,$s);shutdown($s,1);wait}else{pump($s,*STDOUT)}"#;
    struct Pipe(Child);
    impl Read for Pipe {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            self.0.stdout.as_mut().unwrap().read(b)
        }
    }
    impl Write for Pipe {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.0.stdin.as_mut().unwrap().write(b)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.0.stdin.as_mut().unwrap().flush()
        }
    }
    impl Drop for Pipe {
        fn drop(&mut self) {
            drop(self.0.stdin.take());
            let _ = self.0.wait();
        }
    }
    fn next(s: &mut Pipe) -> Vec<u8> {
        let mut h = [0; 5];
        s.read_exact(&mut h).unwrap();
        let n = u32::from_be_bytes(h[1..].try_into().unwrap()) as usize;
        assert!((4..=8192).contains(&n));
        let mut b = h.to_vec();
        b.resize(n + 1, 0);
        s.read_exact(&mut b[5..]).unwrap();
        b
    }
    fn relay() -> Pipe {
        let id = std::env::var("AF_TEST_PG_CONTAINER").unwrap();
        assert!(id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()));
        let s = Pipe(
            Command::new("docker")
                .args([
                    "--context",
                    "desktop-linux",
                    "exec",
                    "-i",
                    &id,
                    "perl",
                    "-e",
                    RELAY,
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        s
    }

    #[test]
    #[ignore = "isolated PostgreSQL fixture"]
    fn direct_read_only_probe() {
        use atomfast_core::pg::probe::{self, Phase};
        let mut s = relay();
        let mut buf = [0; 96];
        s.write_all(probe::startup("postgres", "postgres", &mut buf).unwrap())
            .unwrap();
        let mut p = probe::Probe::default();
        loop {
            let m = next(&mut s);
            match p.accept(m[0], &m[5..]).unwrap() {
                Phase::SendQuery => {
                    s.write_all(probe::QUERY).unwrap();
                    assert!(p.sent())
                }
                Phase::Complete => break,
                _ => (),
            }
        }
        s.write_all(probe::TERMINATE).unwrap();
    }
    #[test]
    #[ignore = "fresh isolated PostgreSQL grant fixture, changes authorization"]
    fn current_sender_grant() {
        use atomfast_core::pg::grant::{Lookup, Scope};
        let db = std::env::var("AF_TEST_PG_DATABASE").unwrap();
        assert!(db
            .strip_prefix("af_accept_09_grant_")
            .is_some_and(|x| !x.is_empty() && x.bytes().all(|v| v.is_ascii_digit())));
        fn discover(instance: [u8; 24], challenge: [u8; 24]) -> Result<Scope, pg::Error> {
            let mut pipe = open(true);
            let q = pg::grant::Discovery::new(instance, challenge).unwrap();
            let mut buf = [0; 256];
            pipe.write_all(q.encode(&mut buf).unwrap()).unwrap();
            let mut reply = Vec::new();
            loop {
                let msg = next(&mut pipe);
                reply.extend_from_slice(&msg);
                if msg[0] == b'E' || msg[0] == b'Z' {
                    break;
                }
            }
            for i in 0..reply.len() {
                assert!(q.reply(&reply[..i])?.is_none());
            }
            q.reply(&reply)?.ok_or(pg::Error::Protocol)
        }
        let candidate = discover([9; 24], [71; 24]).unwrap();
        assert_eq!(
            (
                candidate.worker,
                candidate.target,
                candidate.instance,
                candidate.generation,
                candidate.revision
            ),
            (
                0,
                A.target,
                [9; 24],
                A.database_generation,
                A.binding_revision
            )
        );
        assert!(matches!(discover([8; 24], [72; 24]), Err(pg::Error::Grant)));
        let mut pipe = open(true);
        let mut fetch = |q: &Lookup| {
            let mut buf = [0; 256];
            pipe.write_all(q.encode(&mut buf).unwrap()).unwrap();
            let mut result = Vec::new();
            loop {
                let msg = next(&mut pipe);
                assert_ne!(msg[0], b'E');
                result.extend_from_slice(&msg);
                if msg[0] == b'Z' {
                    break;
                }
            }
            result
        };
        let scope = Scope {
            worker: A.worker,
            target: A.target,
            generation: A.database_generation,
            revision: A.binding_revision,
            instance: [9; 24],
        };
        let q = Lookup::new(scope, [42; 24], 1000).unwrap();
        let bytes = fetch(&q);
        for n in 0..bytes.len() {
            assert!(q.reply(1001, &bytes[..n]).unwrap().is_none())
        }
        let g = q.reply(1001, &bytes).unwrap().unwrap();
        assert_eq!(
            g.attempt([9; 24], 1001, A.batch_generation, A.attempt),
            Some(A)
        );
        assert!(g.attempt([8; 24], 1001, 7, A.attempt).is_none());
        assert!(g.attempt([9; 24], g.deadline(), 7, A.attempt).is_none());
        assert!(q.reply(g.deadline(), &bytes).is_err());
        let different = Lookup::new(scope, [43; 24], 1000).unwrap();
        assert!(different.reply(1001, &bytes).is_err());
        let mut dirty = bytes.clone();
        dirty.push(0);
        assert!(q.reply(1001, &dirty).is_err());
        for invalid in [
            Scope {
                target: [8; 24],
                ..scope
            },
            Scope {
                generation: 4,
                ..scope
            },
            Scope {
                revision: 7,
                ..scope
            },
            Scope {
                instance: [8; 24],
                ..scope
            },
        ] {
            let bad = Lookup::new(invalid, [44; 24], 1000).unwrap();
            assert!(matches!(
                bad.reply(1001, &fetch(&bad)),
                Err(pg::Error::Grant)
            ));
        }
        let granted = g.attempt(scope.instance, 1002, 7, A.attempt).unwrap();
        let mut sender = PgConnection::prepared(open(true));
        let slots = [slot(621)];
        let check = rows(&slots, Operation::Verify);
        let before = packet(&granted, &check);
        assert_eq!(sender.call(&granted, &before, &check).unwrap(), [NotFound]);
        let other = Lookup::new(candidate, [45; 24], 1000).unwrap();
        let g = other.reply(1001, &fetch(&other)).unwrap().unwrap();
        assert_eq!(
            g.attempt([9; 24], 1001, 7, A.attempt).unwrap().grant,
            [7; 24]
        );
        let id = std::env::var("AF_TEST_PG_CONTAINER").unwrap();
        let admin = |sql: &str| {
            assert!(Command::new("docker")
                .args([
                    "--context",
                    "desktop-linux",
                    "exec",
                    "--user",
                    "postgres",
                    &id,
                    "psql",
                    "-Xq",
                    "-v",
                    "ON_ERROR_STOP=1",
                    "-d",
                    &db,
                    "-c",
                    sql
                ])
                .status()
                .unwrap()
                .success())
        };
        admin("UPDATE atomfast.admission SET expires=clock_timestamp() WHERE worker=1");
        let unavailable = fetch(&q);
        for n in 0..unavailable.len() {
            assert!(matches!(q.decision(1001, &unavailable[..n]), Ok(None)));
        }
        assert!(matches!(
            q.decision(1001, &unavailable),
            Ok(Some(atomfast_core::pg::grant::Decision::Absent))
        ));
        assert!(matches!(q.reply(1001, &unavailable), Err(pg::Error::Grant)));
        let stale = Attempt {
            attempt: [71; 24],
            batch_generation: 8,
            ..granted
        };
        let insert = rows(&slots, Operation::Insert);
        assert_eq!(
            sender.call(&stale, &packet(&stale, &insert), &insert),
            Err(Failure::Denied)
        );
        let unaffected = g.attempt(scope.instance, 1003, 9, [72; 24]).unwrap();
        let mut other_sender = PgConnection::prepared(open(true));
        assert_eq!(
            other_sender
                .call(&unaffected, &packet(&unaffected, &check), &check)
                .unwrap(),
            [NotFound]
        );
        admin("UPDATE atomfast.admission SET expires=clock_timestamp() WHERE worker=0");
        assert!(matches!(discover([9; 24], [73; 24]), Err(pg::Error::Grant)));
        admin("UPDATE atomfast.admission SET expires=clock_timestamp()+interval '1 hour' WHERE worker=0");
        assert!(discover([9; 24], [74; 24]).is_ok());
        admin("DELETE FROM atomfast.scope WHERE worker=0");
        assert!(matches!(discover([9; 24], [75; 24]), Err(pg::Error::Grant)));
        assert!(matches!(
            other.reply(1001, &fetch(&other)),
            Err(pg::Error::Grant)
        ));
        let removed = Attempt {
            attempt: [73; 24],
            batch_generation: 10,
            ..unaffected
        };
        assert_eq!(
            other_sender.call(&removed, &packet(&removed, &insert), &insert),
            Err(Failure::Denied)
        );
    }
    fn open_session(limited: bool) -> Pipe {
        let db = if limited {
            std::env::var("AF_TEST_PG_DATABASE").unwrap_or_else(|_| "af_accept_09".into())
        } else {
            "af_wire_test".into()
        };
        named_session(limited, &db)
    }
    fn named_session(limited: bool, db: &str) -> Pipe {
        let mut s = relay();
        assert!(
            !limited
                || db.starts_with("af_accept_09")
                    && db.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        );
        let startup = format!("\0\x03\0\0user\0postgres\0database\0{db}\0\0");
        let startup = startup.as_bytes();
        s.write_all(&((startup.len() + 4) as u32).to_be_bytes())
            .unwrap();
        s.write_all(startup).unwrap();
        loop {
            let m = next(&mut s);
            match m[0] {
                b'Z' => {
                    assert_eq!(&m[5..], b"I");
                    break;
                }
                b'R' => assert_eq!(m[5..], [0; 4]),
                b'S' | b'K' => (),
                _ => panic!("unexpected startup message {}", m[0]),
            }
        }
        if limited {
            s.write_all(&backend_frame(
                b'Q',
                b"SET SESSION AUTHORIZATION af_m1_probe\0",
            ))
            .unwrap();
            loop {
                let msg = next(&mut s);
                match msg[0] {
                    b'Z' => break,
                    b'C' | b'S' => (),
                    _ => panic!("role failed"),
                }
            }
        }
        s
    }
    fn open(limited: bool) -> Pipe {
        prepare_pipe(open_session(limited))
    }
    fn prepare_pipe(mut s: Pipe) -> Pipe {
        let mut prep = [0; 128];
        let n = pg::prepare(&mut prep).unwrap();
        s.write_all(&prep[..n]).unwrap();
        let mut buf = Vec::new();
        while !pg::prepared(&buf).unwrap() {
            buf.extend(next(&mut s))
        }
        s
    }
    #[test]
    #[ignore = "requires isolated PostgreSQL 17 and tests/pg_fixture.sql"]
    fn call_via_peer_socket() {
        let mut s = open(false);
        let mut buf = Vec::new();
        let slots = [slot(41)];
        let r = rows(&slots, Operation::Insert);
        let b = packet(&A, &r);
        let mut head = [0; 19];
        for part in pg::bind(&A, &b, &mut head).unwrap() {
            s.write_all(part).unwrap()
        }
        buf.clear();
        loop {
            let m = next(&mut s);
            let tag = m[0];
            buf.extend(m);
            if let Some(v) =
                atomfast_gateway::delivery::direct(Some(&A), &A, &[r[0].position], &buf).unwrap()
            {
                assert_eq!(tag, b'Z');
                assert_eq!(v[0], Some(Stored));
                break;
            }
        }
        println!(
            "direct request overhead {} response overhead {}",
            head.len() + pg::END.len(),
            buf.len() - 192
        );
        let mut db = PgConnection::prepared(s);
        let second = Attempt {
            attempt: [9; 24],
            ..A
        };
        let rep = post(
            &mut db,
            Some(&second),
            "POST",
            PATH,
            MIME,
            &packet(&second, &r),
        )
        .unwrap();
        assert_eq!(rep[HEADER + 58], 1);
        assert!(db.usable());
        let fault = Attempt {
            attempt: [99; 24],
            ..A
        };
        let bad = packet(&fault, &r);
        assert_eq!(
            post(&mut db, Some(&fault), "POST", PATH, MIME, &bad),
            Err(Failure::Unavailable)
        );
        assert!(!db.usable());
        assert_eq!(
            post(&mut db, Some(&fault), "POST", PATH, MIME, &bad),
            Err(Failure::Unavailable)
        );
    }

    #[test]
    #[ignore = "fresh isolated PostgreSQL 17 and temporary loopback PKI"]
    fn receiver_process() {
        use rustls::{
            pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer},
            ClientConfig, ClientConnection, RootCertStore, StreamOwned,
        };
        use std::{
            io::{BufRead, BufReader},
            net::TcpStream,
            time::Duration,
        };
        // Test adapter only. Complete authentication before giving the
        // gateway access to the stream. Reading also drains rustls writes.
        struct Peer<'a>(&'a mut StreamOwned<ClientConnection, TcpStream>);
        impl Read for Peer<'_> {
            fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
                self.0.read(b)
            }
        }
        impl Write for Peer<'_> {
            fn write(&mut self, b: &[u8]) -> io::Result<usize> {
                self.0.write(b)
            }
            fn flush(&mut self) -> io::Result<()> {
                self.0.flush()
            }
        }
        impl atomfast_gateway::batch_socket::Duplex for Peer<'_> {
            fn nonblocking(&mut self) -> io::Result<()> {
                self.0.sock.set_nonblocking(true)
            }
            fn authority(&self) -> Option<&str> {
                Some("fixture.invalid")
            }
        }
        let dir = std::path::PathBuf::from(std::env::var_os("AF_RECEIVER_TEST_PKI").unwrap());
        let cert =
            |name: &str| CertificateDer::from_pem_file(dir.join(format!("{name}.pem"))).unwrap();
        for (name, version) in [
            ("stall", &rustls::version::TLS13),
            ("other", &rustls::version::TLS13),
            ("none", &rustls::version::TLS13),
            ("client", &rustls::version::TLS13),
            ("client", &rustls::version::TLS12),
        ] {
            let mut db = open_session(true);
            let mut child = Command::new(env!("CARGO_BIN_EXE_receiver"))
                .args(["127.0.0.1:0", "fixture.invalid"])
                .arg(&dir)
                .args([
                    "01".repeat(24).as_str(),
                    "5",
                    "6",
                    &"09".repeat(24),
                    "-",
                    "1",
                    if name == "stall" { "1500" } else { "15000" },
                ])
                .stdin(Stdio::from(db.0.stdout.take().unwrap()))
                .stdout(Stdio::from(db.0.stdin.take().unwrap()))
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let mut err = BufReader::new(child.stderr.take().unwrap());
            let mut line = String::new();
            err.read_line(&mut line).unwrap();
            let addr: std::net::SocketAddr = line
                .trim()
                .strip_prefix("ready ")
                .expect(&line)
                .parse()
                .unwrap();
            assert!(addr.ip().is_loopback());
            let socket = TcpStream::connect(addr).unwrap();
            let limit = Some(Duration::from_secs(5));
            socket.set_read_timeout(limit).unwrap();
            socket.set_write_timeout(limit).unwrap();
            if name == "stall" {
                // A peer that has connected but sends no ClientHello.
                let begin = std::time::Instant::now();
                loop {
                    if let Some(status) = child.try_wait().unwrap() {
                        assert_eq!(status.code(), Some(124));
                        break;
                    }
                    if begin.elapsed() > Duration::from_secs(5) {
                        let _ = child.kill();
                        let _ = child.wait();
                        panic!("receiver missed its deadline");
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                drop(socket);
                continue;
            }
            let mut roots = RootCertStore::empty();
            roots.add(cert("root")).unwrap();
            let builder = ClientConfig::builder_with_provider(
                rustls::crypto::aws_lc_rs::default_provider().into(),
            )
            .with_protocol_versions(&[version])
            .unwrap()
            .with_root_certificates(roots);
            let config = if name == "none" {
                builder.with_no_client_auth()
            } else {
                builder
                    .with_client_auth_cert(
                        vec![cert(name)],
                        PrivateKeyDer::from_pem_file(dir.join(format!("{name}.key"))).unwrap(),
                    )
                    .unwrap()
            };
            let tls = ClientConnection::new(config.into(), "fixture.invalid".try_into().unwrap())
                .unwrap();
            let mut peer = StreamOwned::new(tls, socket);
            let result = (|| -> io::Result<()> {
                let base = if version.version == rustls::ProtocolVersion::TLSv1_2 {
                    73u64
                } else {
                    71
                };
                let start = std::time::Instant::now();
                let mut issued = None;
                if name == "client" && version.version == rustls::ProtocolVersion::TLSv1_3 {
                    while peer.conn.is_handshaking() {
                        peer.conn.complete_io(&mut peer.sock)?;
                    }
                    let (_, grant) = atomfast_gateway::batch_socket::service_open(
                        Peer(&mut peer),
                        pg::grant::Scope {
                            target: A.target,
                            worker: 1,
                            generation: 5,
                            revision: 6,
                            instance: [9; 24],
                        },
                        [base as u8; 24],
                        5_000_001,
                        || Some(1 + start.elapsed().as_micros() as u64),
                        || std::thread::sleep(Duration::from_millis(1)),
                    )?;
                    peer.sock.set_nonblocking(false)?;
                    issued = Some(grant);
                } else if name == "client" {
                    let lookup = pg::grant::Lookup::new(
                        pg::grant::Scope {
                            target: A.target,
                            worker: 1,
                            generation: 5,
                            revision: 6,
                            instance: [9; 24],
                        },
                        [base as u8; 24],
                        1,
                    )
                    .unwrap();
                    let mut query = [0; 96];
                    query[..5].copy_from_slice(b"AFG\x01\x01");
                    query[8..32].copy_from_slice(&A.target);
                    query[32..40].copy_from_slice(&5u64.to_le_bytes());
                    query[40..48].copy_from_slice(&6u64.to_le_bytes());
                    query[48..72].fill(9);
                    query[72..].fill(base as u8);
                    assert_eq!(lookup.service_request(), &query);
                    let mut hdr = [0; OVERHEAD];
                    let path = grant_header("fixture.invalid", &mut hdr).unwrap();
                    assert_eq!(path,b"POST /v1/grant HTTP/1.1\r\nHost: fixture.invalid\r\nContent-Type: application/octet-stream\r\nContent-Length: 96\r\n\r\n");
                    peer.write_all(path)?;
                    peer.write_all(lookup.service_request())?;
                    peer.flush()?;
                    let mut header = Vec::new();
                    while !header.ends_with(b"\r\n\r\n") {
                        let mut b = [0];
                        peer.read_exact(&mut b)?;
                        header.push(b[0]);
                        assert!(header.len() <= 512);
                    }
                    assert!(
                        header.starts_with(b"HTTP/1.1 200 "),
                        "{}",
                        String::from_utf8_lossy(&header)
                    );
                    let mut answer = [0; 152];
                    peer.read_exact(&mut answer)?;
                    assert_eq!(answer[..96], query);
                    assert_eq!(answer[96..120], A.session);
                    assert_eq!(answer[120..144], A.grant);
                    assert!(u64::from_le_bytes(answer[144..].try_into().unwrap()) > 0);
                    header.extend_from_slice(&answer);
                    issued = Some(receive_grant(&lookup, 2, &header).unwrap().unwrap());
                }
                for seq in [base, base + 1] {
                    let a = Attempt {
                        attempt: [seq as u8; 24],
                        batch_generation: seq,
                        ..A
                    };
                    let a = if let Some(ref grant) = issued {
                        let authorized = grant
                            .attempt(
                                [9; 24],
                                3 + start.elapsed().as_micros() as u64,
                                seq,
                                [seq as u8; 24],
                            )
                            .unwrap();
                        assert_eq!(authorized, a);
                        authorized
                    } else {
                        a
                    };
                    let slots = [slot(if name == "client" { seq } else { seq + 10 })];
                    let r = rows(&slots, Operation::Insert);
                    let body = packet(&a, &r);
                    let mut temp = [0; OVERHEAD];
                    peer.write_all(post_header("fixture.invalid", body.len(), &mut temp).unwrap())?;
                    peer.write_all(&body)?;
                    peer.flush()?;
                    let mut frame = Vec::new();
                    loop {
                        let n = peer.read(&mut temp)?;
                        if n == 0 {
                            return Err(io::ErrorKind::UnexpectedEof.into());
                        }
                        frame.extend_from_slice(&temp[..n]);
                        assert_eq!(name, "client", "no HTTP data before authentication");
                        if let Some(out) = receive(Some(&a), &a, &[r[0].position], &frame).unwrap()
                        {
                            assert_eq!(out[0], Some(Stored));
                            break;
                        }
                    }
                }
                peer.conn.send_close_notify();
                peer.flush()
            })();
            drop(peer);
            let status = child.wait().unwrap();
            let mut reason = String::new();
            err.read_to_string(&mut reason).unwrap();
            assert_eq!(
                status.success(),
                name == "client",
                "{name} {reason} {result:?}"
            );
            assert_eq!(
                result.is_ok(),
                name == "client",
                "{name} {reason} {result:?}"
            );
            if name == "other" {
                assert!(reason.contains("peer mismatch"), "{reason}");
            }
        }
    }

    #[test]
    #[ignore = "fresh isolated PostgreSQL 17 with sender grant, HTTP loopback only"]
    fn protected_http_session() {
        use std::{
            io::BufReader,
            net::{TcpListener, TcpStream},
            time::Duration,
        };
        let scope = pg::grant::Scope {
            worker: 1,
            target: A.target,
            generation: 5,
            revision: 6,
            instance: [9; 24],
        };
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let timeout = Some(Duration::from_secs(5));
        let server = std::thread::spawn(move || {
            let (mut s, peer) = listener.accept().unwrap();
            assert!(peer.ip().is_loopback());
            s.set_read_timeout(timeout).unwrap();
            s.set_write_timeout(timeout).unwrap();
            let mut reader = BufReader::with_capacity(11, s.try_clone().unwrap());
            let start = std::time::Instant::now();
            let clock = || Some(start.elapsed().as_micros() as u64);
            let session = Session::open(
                PgConnection::prepared(open(true)),
                scope,
                None,
                [34; 24],
                clock,
            )
            .unwrap();
            session
                .serve(&mut reader, &mut s, "fixture.invalid")
                .unwrap();
        });
        let mut stream = TcpStream::connect(addr).unwrap();
        stream.set_read_timeout(timeout).unwrap();
        stream.set_write_timeout(timeout).unwrap();
        for i in 0..4u8 {
            if i == 2 {
                use atomfast_server::{
                    witness::{Controlled, Journal},
                    worker::Queue,
                };
                let db = std::env::var("AF_TEST_PG_DATABASE").unwrap();
                let id = std::env::var("AF_TEST_PG_CONTAINER").unwrap();
                let root =
                    std::path::PathBuf::from(std::env::var_os("AF_WITNESS_TEST_DIR").unwrap());
                let log = root.join("http.afw");
                let head = Journal::create(&log, A.target, [8; 24], 5).unwrap().head();
                let mut c =
                    Controlled::enroll(&root.join("http.pin"), &log, A.target, [8; 24], 5, head)
                        .unwrap();
                let mut q = Queue::start(Command::new("docker").args([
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
                assert_eq!(q.turn(&mut c, A.grant, 1).unwrap(), 2);
            }
            let a = Attempt {
                attempt: [44 + i; 24],
                batch_generation: 7 + u64::from(i),
                grant: if i == 3 { [80; 24] } else { A.grant },
                ..A
            };
            let slots = [slot(if i == 2 { 41 } else { 41 + u64::from(i) })];
            let rows = rows(
                &slots,
                if i == 2 {
                    Operation::Verify
                } else {
                    Operation::Insert
                },
            );
            let body = packet(&a, &rows);
            let mut buf = [0; OVERHEAD];
            let h = post_header("fixture.invalid", body.len(), &mut buf).unwrap();
            for chunk in h.chunks(13).chain(body.chunks(37)) {
                stream.write_all(chunk).unwrap();
            }
            let mut full = Vec::new();
            loop {
                let n = stream.read(&mut buf[..19]).unwrap();
                assert_ne!(n, 0);
                full.extend_from_slice(&buf[..n]);
                match receive(Some(&a), &a, &[rows[0].position], &full) {
                    Ok(None) => continue,
                    Ok(Some(out)) => {
                        assert!(i < 3);
                        assert_eq!(out[0], Some(if i == 2 { Witnessed } else { Stored }));
                    }
                    Err(e) => {
                        assert_eq!(i, 3);
                        assert_eq!(e, Fault::Denied);
                    }
                }
                break;
            }
        }
        assert_eq!(stream.read(&mut [0; 1]).unwrap(), 0);
        server.join().unwrap();

        // Revoke between entry and readback. Even a committed result must
        // not be disclosed. A second request already buffered is discarded.
        let calls = std::cell::Cell::new(None::<u8>);
        let lease = || match calls.get() {
            None => Some(1),
            Some(0) => None,
            Some(n) => {
                calls.set(Some(n - 1));
                Some(2)
            }
        };
        let session = Session::open(
            PgConnection::prepared(open(true)),
            scope,
            None,
            [56; 24],
            lease,
        )
        .unwrap();
        let mut input = Vec::new();
        for seq in [45, 46] {
            let slots = [slot(seq)];
            let body = packet(
                &Attempt {
                    attempt: [seq as u8; 24],
                    batch_generation: seq,
                    ..A
                },
                &rows(&slots, Operation::Insert),
            );
            let mut buf = [0; OVERHEAD];
            input.extend_from_slice(post_header("fixture.invalid", body.len(), &mut buf).unwrap());
            input.extend(body);
        }
        calls.set(Some(1));
        let mut out = Vec::new();
        let mut remaining = input.as_slice();
        session
            .serve(&mut remaining, &mut out, "fixture.invalid")
            .unwrap();
        assert_eq!(remaining.len(), input.len() / 2);
        assert_eq!(
            out,
            b"HTTP/1.1 403 Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        // A different installation cannot acquire this grant. The original
        // session must reject another device even in the last row of a batch.
        assert!(matches!(
            Session::open(
                PgConnection::prepared(open(true)),
                pg::grant::Scope {
                    instance: [10; 24],
                    ..scope
                },
                None,
                [57; 24],
                || Some(1)
            ),
            Err(Failure::Denied)
        ));
        let mut slots = [slot(47), slot(48)];
        slots[1][..24].fill(10);
        let body = packet(
            &Attempt {
                attempt: [59; 24],
                batch_generation: 59,
                ..A
            },
            &rows(&slots, Operation::Insert),
        );
        let mut buf = [0; OVERHEAD];
        let mut frame = post_header("fixture.invalid", body.len(), &mut buf)
            .unwrap()
            .to_vec();
        frame.extend(body);
        let mut denied = Vec::new();
        Session::open(
            PgConnection::prepared(open(true)),
            scope,
            None,
            [58; 24],
            || Some(1),
        )
        .unwrap()
        .serve(&mut frame.as_slice(), &mut denied, "fixture.invalid")
        .unwrap();
        assert_eq!(denied, out);
        let mut check = PgConnection::prepared(open(true));
        let slots = [slot(44), slot(45), slot(46)];
        let records = rows(&slots, Operation::Verify);
        let verify = Attempt {
            attempt: [70; 24],
            batch_generation: 70,
            ..A
        };
        assert_eq!(
            check
                .call(&verify, &packet(&verify, &records), &records)
                .unwrap(),
            [NotFound, Stored, NotFound]
        );
    }

    #[test]
    #[ignore = "isolated PostgreSQL 17, migrations and accept_fixture.sql"]
    fn raw_transactions() {
        let mut s = open(true);
        let hi = 9007199254740992;
        let first = [slot(hi), slot(hi + 1), slot(u64::MAX)];
        let r = rows(&first, Operation::Insert);
        let b = packet(&A, &r);
        let mut head = [0; 19];
        for part in pg::bind(&A, &b, &mut head).unwrap() {
            s.write_all(part).unwrap()
        }
        let mut buf = Vec::new();
        let keys: Vec<_> = r.iter().map(|row| row.position).collect();
        loop {
            let m = next(&mut s);
            buf.extend(m);
            if let Some(v) = atomfast_gateway::delivery::direct(Some(&A), &A, &keys, &buf).unwrap()
            {
                assert_eq!(v[..3], [Some(Stored); 3]);
                break;
            }
        }
        let mut db = PgConnection::prepared(s);
        let mut serial = 10u8;
        let mut check = |records: &[Raw<'_>], expected: &[Outcome]| {
            serial += 1;
            let a = Attempt {
                attempt: [serial; 24],
                batch_generation: serial as u64,
                ..A
            };
            let data = packet(&a, records);
            let pos: Vec<_> = records.iter().map(|r| r.position).collect();
            let response = post(&mut db, Some(&a), "POST", PATH, MIME, &data).unwrap();
            let out =
                atomfast_gateway::delivery::match_reply(Some(&a), &a, &pos, &response).unwrap();
            assert_eq!(
                out[..records.len()],
                expected.iter().copied().map(Some).collect::<Vec<_>>()
            );
        };
        let mut changed = first;
        changed[1][105] += 1;
        check(
            &rows(&changed, Operation::Insert),
            &[Stored, Conflict, Stored],
        );
        check(&rows(&first, Operation::Verify), &[Stored; 3]);
        check(&rows(&[slot(77)], Operation::Verify), &[NotFound]);
        let mut missing = rows(&[first[0]], Operation::Insert)[0].dictionary_revision;
        missing += 2;
        let absent = slot(44);
        check(
            &[Raw::local(&absent, missing, 5, Operation::Insert).unwrap()],
            &[MissingDependency],
        );
        let mut later = first[0];
        later[36] = 2;
        later[88] = 1;
        later[92] = 4;
        later[72..80].copy_from_slice(&1700000000000001i64.to_le_bytes());
        let correction = |s| Raw::local(s, (1u64 << 45) + 4, 5, Operation::CorrectTime).unwrap();
        let mut wrong = later;
        wrong[72] += 1;
        check(&[correction(&wrong)], &[Invalid]);
        check(&[correction(&later)], &[Stored]);
        check(&r, &[Stored; 3]);
        let full: Vec<_> = (101..=164).map(slot).collect();
        let start = std::time::Instant::now();
        check(&rows(&full, Operation::Insert), &[Stored; 64]);
        println!("64 rows on isolated host {:?}", start.elapsed());
        check(&rows(&full, Operation::Verify), &[Stored; 64]);
        let mut foreign = A;
        foreign.grant = [77; 24];
        assert_eq!(
            post(
                &mut db,
                Some(&foreign),
                "POST",
                PATH,
                MIME,
                &packet(&foreign, &r)
            ),
            Err(Failure::Denied)
        );
        assert!(!db.usable());
    }

    #[test]
    #[ignore = "isolated PostgreSQL 17, migrations and accept_fixture.sql"]
    fn cut_at_each_commit() {
        // Dedicated fault injector drains through Sync to inspect server state.
        // Production adapters retire failed connections and never apply these replies.
        let mut writer = open(true);
        let mut reader = PgConnection::prepared(open(true));
        for k in 0..=64 {
            let base = 10000 + 100 * k;
            let slots: Vec<_> = (base..base + 64).map(slot).collect();
            let write = Attempt {
                attempt: [(100 + k) as u8; 24],
                batch_generation: 100 + k,
                ..A
            };
            let data = packet(&write, &rows(&slots, Operation::Insert));
            let mut h = [0; 19];
            for part in pg::bind(&write, &data, &mut h).unwrap() {
                writer.write_all(part).unwrap()
            }
            let mut failed = false;
            loop {
                let m = next(&mut writer);
                match m[0] {
                    b'E' => {
                        assert!(m.windows(11).any(|s| s == b"fixture cut"));
                        failed = true
                    }
                    b'Z' => {
                        assert_eq!(&m[5..], b"I");
                        break;
                    }
                    b'2' | b'D' | b'C' | b'N' => (),
                    _ => panic!("unexpected frame"),
                }
            }
            assert_eq!(failed, k < 64);
            // At k=64 the whole reply was deliberately discarded.
            let verify = Attempt {
                attempt: [(170 + k) as u8; 24],
                batch_generation: 170 + k,
                ..A
            };
            let records = rows(&slots, Operation::Verify);
            let reply = post(
                &mut reader,
                Some(&verify),
                "POST",
                PATH,
                MIME,
                &packet(&verify, &records),
            )
            .unwrap();
            let pos: Vec<_> = records.iter().map(|row| row.position).collect();
            let result =
                atomfast_gateway::delivery::match_reply(Some(&verify), &verify, &pos, &reply)
                    .unwrap();
            for (i, v) in result.iter().enumerate() {
                assert_eq!(
                    *v,
                    Some(if (i as u64) < k { Stored } else { NotFound }),
                    "cut {k}, index {i}"
                )
            }
        }
    }

    #[test]
    #[ignore = "fresh PostgreSQL 17 isolated fixture and external test directory"]
    fn witness_outage_and_retry() {
        let id = std::env::var("AF_TEST_PG_CONTAINER").unwrap();
        let db = std::env::var("AF_TEST_PG_DATABASE").unwrap();
        let mut sender = PgConnection::prepared(open(true));
        let path = std::path::PathBuf::from(std::env::var_os("AF_WITNESS_TEST_DIR").unwrap())
            .join(format!("{db}.afw"));
        let target = "01".repeat(24);
        let book = "08".repeat(24);
        let call = |mode: &str, pin: &str, line: &str| {
            let mut c = Command::new(env!("CARGO_BIN_EXE_witness"))
                .arg(mode)
                .arg(&path)
                .args([&target, &book, pin])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            c.stdin.take().unwrap().write_all(line.as_bytes()).unwrap();
            let output = c.wait_with_output().unwrap();
            assert!(output.status.success());
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        let query = |role: &str, sql: &str| {
            let out = Command::new("docker")
                .args([
                    "--context",
                    "desktop-linux",
                    "exec",
                    &id,
                    "psql",
                    "-XqAt",
                    "-v",
                    "ON_ERROR_STOP=1",
                    "-d",
                    &db,
                    "-c",
                    &format!("SET SESSION AUTHORIZATION {role}; {sql}"),
                ])
                .output()
                .unwrap();
            (
                out.status.success(),
                String::from_utf8(out.stdout).unwrap().trim().to_owned(),
                String::from_utf8(out.stderr).unwrap(),
            )
        };
        let ok = |stmt: &str| {
            let (success, text, err) = query("af_witness_probe", stmt);
            assert!(success, "{err}");
            text
        };
        let mut attempt = 42;
        let mut send = |row: Raw<'_>| {
            attempt += 1;
            let a = Attempt {
                attempt: [attempt; 24],
                batch_generation: u64::from(attempt),
                ..A
            };
            let body = packet(&a, &[row]);
            let reply = post(&mut sender, Some(&a), "POST", PATH, MIME, &body).unwrap();
            atomfast_gateway::delivery::match_reply(Some(&a), &a, &[row.position], &reply).unwrap()
                [0]
            .unwrap()
        };
        let first = slot(41);
        let mut second = first;
        second[36] = 2;
        second[88] = 1;
        second[92] = 4;
        second[72..80].copy_from_slice(&1700000000000001i64.to_le_bytes());
        let v1 = Raw::local(&first, (1 << 45) + 3, 5, Operation::Insert).unwrap();
        let v2 = Raw::local(&second, (1 << 45) + 4, 5, Operation::CorrectTime).unwrap();
        assert_eq!(send(v1), Stored);
        assert_eq!(send(v2), Stored);
        fn verify(mut r: Raw<'_>) -> Raw<'_> {
            r.position.operation = Operation::Verify;
            r
        }
        let (q1, q2) = (verify(v1), verify(v2));
        let args = "decode(repeat('03',24),'hex'),1,decode(repeat('08',24),'hex')";
        let pending=format!("SELECT encode(body,'hex') FROM atomfast.pending({args}) WHERE get_byte(body,56)=41 ORDER BY get_byte(body,52)");
        assert!(!query("af_m1_probe", &pending).0);
        let pending_rows = ok(&pending);
        let jobs: Vec<_> = pending_rows.lines().collect();
        assert_eq!(jobs.len(), 2);
        let pin = call("create", "5", "");
        let registration = call("serve", &pin, &format!("register 5 {}\n", "09".repeat(24)));
        let mut head = registration
            .split_ascii_whitespace()
            .last()
            .unwrap()
            .to_string();
        for (i, job) in jobs.iter().enumerate() {
            assert_eq!(job.len(), 384);
            let line = format!("raw 5 {} {}\n", &job[..352], &job[352..]);
            let first_result = call("serve", &head, &line);
            // Receiver restarted before the state of the SQL job changed.
            let fields: Vec<_> = first_result.split_ascii_whitespace().collect();
            assert_eq!(fields[0].parse::<usize>().unwrap(), 2 + i);
            head = fields[2].into();
            assert_eq!(call("serve", &head, &line), first_result);
            assert_eq!(send(q2), Stored);
            assert_eq!(send(q1), if i == 0 { Stored } else { Witnessed });
            let submit = |body: &str| {
                format!("SELECT atomfast.attest({args},decode(repeat('01',24),'hex'),5,decode('{body}','hex'),{},decode('{head}','hex'))",fields[0])
            };
            let mut altered = job.to_string();
            altered.replace_range(242..244, "ff");
            assert_eq!(ok(&submit(&altered)), "f");
            assert!(!query("af_m1_probe", &submit(job)).0);
            assert_eq!(ok(&submit(job)), "t");
            assert_eq!(ok(&submit(job)), "t");
        }
        assert_eq!(send(q1), Witnessed);
        assert_eq!(send(q2), Witnessed);
        assert!(ok(&pending).is_empty());
        assert_eq!(std::fs::metadata(path).unwrap().len(), 1024);
    }

    #[test]
    #[ignore = "dedicated empty PostgreSQL 17 fixture for the automatic worker"]
    fn automatic_receiver() {
        use atomfast_server::{
            witness::{Controlled, Event, Journal},
            worker::Queue,
        };
        let id = std::env::var("AF_TEST_PG_CONTAINER").unwrap();
        let db = std::env::var("AF_TEST_PG_DATABASE").unwrap();
        let mut sender = PgConnection::prepared(open(true));
        let root = std::path::PathBuf::from(std::env::var_os("AF_WITNESS_TEST_DIR").unwrap());
        let log = root.join(format!("{db}.afw"));
        let pin = root.join(format!("{db}.pins"));
        let initial = Journal::create(&log, A.target, [8; 24], 5).unwrap().head();
        let mut c = Controlled::enroll(&pin, &log, A.target, [8; 24], 5, initial).unwrap();
        let start = || {
            Queue::start(Command::new("docker").args([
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
            .unwrap()
        };
        let mut attempt = 40;
        let mut check = |records: &[Raw<'_>], results: &[Outcome]| {
            attempt += 1;
            let a = Attempt {
                attempt: [attempt; 24],
                batch_generation: u64::from(attempt),
                ..A
            };
            let bytes = packet(&a, records);
            let reply = post(&mut sender, Some(&a), "POST", PATH, MIME, &bytes).unwrap();
            let positions: Vec<_> = records.iter().map(|r| r.position).collect();
            let out =
                atomfast_gateway::delivery::match_reply(Some(&a), &a, &positions, &reply).unwrap();
            assert_eq!(
                out[..records.len()],
                results.iter().copied().map(Some).collect::<Vec<_>>()
            );
        };
        let first: Vec<_> = (1..=64).map(slot).collect();
        let second: Vec<_> = (65..=71).map(slot).collect();
        let insert = rows(&first, Operation::Insert);
        check(&insert, &[Stored; 64]);
        check(&rows(&second, Operation::Insert), &[Stored; 7]);
        let mut changed = first[0];
        changed[36] = 2;
        changed[88] = 1;
        changed[92] = 4;
        changed[72..80].copy_from_slice(&1700000000000001i64.to_le_bytes());
        let v2 = Raw::local(&changed, (1 << 45) + 4, 5, Operation::CorrectTime).unwrap();
        check(&[v2], &[Stored]);
        // Simulate process loss between settling the file and attesting in SQL.
        c.append(Event::Register {
            generation: 5,
            instance: [9; 24],
        })
        .unwrap();
        c.append(Event::RawVersion {
            generation: 5,
            record: packet(&A, &insert)[128..304].try_into().unwrap(),
            clock: [0; 16],
        })
        .unwrap();
        drop(c);
        let reopen = || Controlled::open(&pin, &log, A.target, [8; 24], 5).unwrap();
        let mut c = reopen();
        let mut q = start();
        let grants = [Some([7; 24]), Some(A.grant)];
        assert_eq!(q.round(&mut c, grants).unwrap(), [64, 64]);
        let mut expected = [Witnessed; 64];
        expected[63] = Stored;
        check(&rows(&first, Operation::Verify), &expected);
        drop(q);
        drop(c);
        let mut c = reopen();
        let mut q = start();
        assert_eq!(q.round(&mut c, grants).unwrap(), [8, 8]);
        assert_eq!(q.round(&mut c, grants).unwrap(), [0, 0]);
        check(&rows(&first, Operation::Verify), &[Witnessed; 64]);
        check(&rows(&second, Operation::Verify), &[Witnessed; 7]);
        check(&[v2], &[Witnessed]);
        assert_eq!(std::fs::metadata(&log).unwrap().len(), 74 * 256);
        let old = c.head();
        let status=Command::new("docker").args(["--context","desktop-linux","exec",&id,"psql","-Xq","-v","ON_ERROR_STOP=1","-d",&db,"-c","UPDATE atomfast.attester SET expires=clock_timestamp() WHERE principal='af_witness_probe'"]).status().unwrap();
        assert!(status.success());
        assert_eq!(
            q.turn(&mut c, A.grant, 1).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(c.head(), old);
        check(&rows(&second, Operation::Verify), &[Stored; 7]);
    }

    #[test]
    #[ignore = "fresh PostgreSQL 17 fixture, separate external registry and journal"]
    fn site_transition() {
        transition(None);
    }
    #[test]
    #[ignore = "fresh isolated source and closed snapshot, direct then HTTP"]
    fn snapshot_direct() {
        transition(Some(false));
    }
    #[test]
    #[ignore = "fresh isolated source and closed snapshot, HTTP then direct"]
    fn snapshot_http() {
        transition(Some(true));
    }

    fn transmit(db: &str, http: bool, a: Attempt, rows: &[Raw<'_>], expected: Outcome) {
        let mut backend = PgConnection::prepared(prepare_pipe(named_session(true, db)));
        let body = packet(&a, rows);
        let outcomes = if http {
            let scope = pg::grant::Scope {
                worker: a.worker,
                target: a.target,
                instance: [9; 24],
                generation: a.database_generation,
                revision: a.binding_revision,
            };
            let session = Session::open(backend, scope, None, [77; 24], || Some(1)).unwrap();
            let mut head = [0; OVERHEAD];
            let mut wire = post_header("site.invalid", body.len(), &mut head)
                .unwrap()
                .to_vec();
            wire.extend_from_slice(&body);
            let mut answer = Vec::new();
            session
                .serve(&mut wire.as_slice(), &mut answer, "site.invalid")
                .unwrap();
            let positions: Vec<_> = rows.iter().map(|r| r.position).collect();
            receive(Some(&a), &a, &positions, &answer)
                .unwrap()
                .unwrap()
                .into_iter()
                .take(rows.len())
                .map(Option::unwrap)
                .collect()
        } else {
            backend.call(&a, &body, rows).unwrap()
        };
        assert_eq!(outcomes, vec![expected; rows.len()]);
    }

    fn transition(service: Option<bool>) {
        use atomfast_server::{
            witness::{
                registry::{Fence, Mount, Phase, Registry},
                Controlled, Difference, Event, Journal,
            },
            worker::Queue,
        };
        let id = std::env::var("AF_TEST_PG_CONTAINER").unwrap();
        let db = std::env::var("AF_TEST_PG_DATABASE").unwrap();
        let root = std::path::PathBuf::from(std::env::var_os("AF_WITNESS_TEST_DIR").unwrap());
        let path = |ext: &str| root.join(format!("{db}.{ext}"));
        let mut writer = PgConnection::prepared(open(true));
        let snapshot = format!("{db}_snapshot");
        let current = std::cell::Cell::new(db.as_str());
        let sql = |stmt: &str| {
            let out = Command::new("docker")
                .args([
                    "--context",
                    "desktop-linux",
                    "exec",
                    &id,
                    "psql",
                    "-XqAt",
                    "-v",
                    "ON_ERROR_STOP=1",
                    "-d",
                    current.get(),
                    "-c",
                    stmt,
                ])
                .output()
                .unwrap();
            (
                out.status.success(),
                String::from_utf8(out.stdout).unwrap(),
                String::from_utf8(out.stderr).unwrap(),
            )
        };
        let admin = |stmt: &str| {
            let (success, text, err) = sql(stmt);
            assert!(success, "{err}");
            text
        };
        let queue = || {
            Queue::start(Command::new("docker").args([
                "--context",
                "desktop-linux",
                "exec",
                "-i",
                &id,
                "psql",
                "-d",
                current.get(),
                "-c",
                "SET SESSION AUTHORIZATION af_witness_probe",
            ]))
            .unwrap()
        };
        let mount = Mount {
            target: A.target,
            volume: [10; 24],
            attachment: 7,
            process: [11; 24],
        };
        let fresh = Mount {
            attachment: 8,
            process: [12; 24],
            ..mount
        };
        let book = [8; 24];
        let op = [15; 24];
        let h = Journal::create(&path("journal"), A.target, book, 5)
            .unwrap()
            .head();
        let mut c =
            Controlled::enroll(&path("old"), &path("journal"), A.target, book, 5, h).unwrap();
        let mut reg = Registry::create(&path("registry"), mount, &c).unwrap();
        assert!(reg.permits(mount, 5));
        assert!(!reg.permits(
            Mount {
                volume: [99; 24],
                ..mount
            },
            5
        ));
        let slots = [slot(41), slot(42), slot(43)];
        let body = packet(&A, &rows(&slots, Operation::Insert));
        let closed = || {
            assert_eq!(admin("SELECT (SELECT count(*) FROM atomfast.site)+(SELECT count(*) FROM atomfast.admission)").trim(),"0")
        };
        // Copy only the fixture's data rows. Never copy the active site,
        // permissions, control files, attestations or session identifiers.
        let restore_row = |seq: u64| {
            current.set(&db);
            let mut batch = String::from("BEGIN;");
            for table in ["registration", "raw_version", "witness_job"] {
                let data=admin(&format!("SELECT encode(convert_to(row_to_json(t)::text,'UTF8'),'hex') FROM atomfast.{table} t WHERE seq={seq}"));
                let hex = data.trim();
                assert!(!hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()));
                batch.push_str(&format!("INSERT INTO atomfast.{table} SELECT * FROM json_populate_record(NULL::atomfast.{table},convert_from(decode('{hex}','hex'),'UTF8')::json);"));
            }
            current.set(&snapshot);
            closed();
            batch.push_str("COMMIT;");
            admin(&batch);
        };
        if let Some(http) = service {
            assert!(db
                .strip_prefix("af_accept_09_flow_")
                .is_some_and(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit())));
            transmit(&db, http, A, &rows(&slots[..1], Operation::Insert), Stored);
            assert_eq!(queue().turn(&mut c, A.grant, 1).unwrap(), 1);
            restore_row(41);
            current.set(&db);
            transmit(
                &db,
                http,
                Attempt {
                    attempt: [17; 24],
                    batch_generation: 8,
                    ..A
                },
                &rows(&slots[1..], Operation::Insert),
                Stored,
            );
            assert_eq!(queue().turn(&mut c, A.grant, 1).unwrap(), 2);
        } else {
            let reply = send_via(&mut writer, A, &body).unwrap();
            assert_eq!(reply[HEADER + 58], 1);
            assert_eq!(queue().turn(&mut c, A.grant, 1).unwrap(), 3);
        }
        // Keep a previously authorized HTTP session live while the site
        // closes. Its lease clock never expires in this synthetic test.
        let old_http = service.map(|_| {
            Session::open(
                PgConnection::prepared(open(true)),
                pg::grant::Scope {
                    target: A.target,
                    worker: A.worker,
                    generation: 5,
                    revision: 6,
                    instance: [9; 24],
                },
                None,
                [78; 24],
                || Some(1),
            )
            .unwrap()
        });
        let old_pin = c.head();
        let mut holder = open(true);
        let mut query = |q: &str| {
            let mut bytes = q.as_bytes().to_vec();
            bytes.push(0);
            holder.write_all(&backend_frame(b'Q', &bytes)).unwrap();
            loop {
                let msg = next(&mut holder);
                assert_ne!(msg[0], b'E');
                if msg[0] == b'Z' {
                    return msg[5];
                }
            }
        };
        let hex: String = body.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            query(&format!(
                "BEGIN; SELECT atomfast.check_attempt(decode('{hex}','hex'))"
            )),
            b'T'
        );
        reg.begin(mount, 5, op).unwrap();
        assert!(!reg.permits(mount, 5));
        let close="SET lock_timeout='150ms'; SELECT atomfast.close_site(decode(repeat('01',24),'hex'),5,decode(repeat('0a',24),'hex'),7,decode(repeat('0b',24),'hex'))";
        let (ok, _, err) = sql(close);
        assert!(!ok && err.contains("lock timeout"), "{err}");
        assert_eq!(query("COMMIT"), b'I');
        drop(holder);
        assert_eq!(admin(close).trim(), "t");
        assert_eq!(admin("SELECT count(*) FROM atomfast.admission").trim(), "0");
        assert_eq!(send_via(&mut writer, A, &body), Err(Failure::Denied));
        if let Some(session) = old_http {
            let late = Attempt {
                attempt: [18; 24],
                batch_generation: 10,
                ..A
            };
            let data = packet(&late, &rows(&[slot(44)], Operation::Insert));
            let mut head = [0; OVERHEAD];
            let mut wire = post_header("site.invalid", data.len(), &mut head)
                .unwrap()
                .to_vec();
            wire.extend_from_slice(&data);
            let mut answer = Vec::new();
            session
                .serve(&mut wire.as_slice(), &mut answer, "site.invalid")
                .unwrap();
            assert!(
                answer.starts_with(b"HTTP/1.1 403 "),
                "{}",
                String::from_utf8_lossy(&answer)
            );
            assert_eq!(
                admin("SELECT count(*) FROM atomfast.registration WHERE seq=44").trim(),
                "0"
            );
        }
        assert!(queue().turn(&mut c, A.grant, 1).is_err());
        // Infrastructure-only evidence is synthetic here, not a real VM fence.
        let fence = |blocked| Fence {
            old: mount,
            operation: op,
            receipt: [44; 24],
            sessions_closed: true,
            transactions_drained: true,
            detached: true,
            delayed_write_rejected: blocked,
        };
        assert!(reg.fenced(fence(false), &c).is_err());
        assert_eq!(reg.phase(), Phase::Closing);
        reg.fenced(fence(true), &c).unwrap();
        let checkpoint = reg.head();
        drop(c);
        drop(reg);
        // Crash after journal assigns the next generation but before registry write.
        if service.is_some() {
            let mut old = std::fs::File::open(path("journal")).unwrap();
            let mut copy = std::fs::File::create_new(path("old-generation")).unwrap();
            io::copy(&mut old, &mut copy).unwrap();
            copy.sync_all().unwrap();
        }
        let mut j = Journal::open(&path("journal"), A.target, book, old_pin).unwrap();
        j.append(Event::Restore {
            expected: 5,
            operation: op,
        })
        .unwrap();
        let next_pin = j.head();
        drop(j);
        let mut reg = Registry::open(&path("registry"), checkpoint).unwrap();
        assert!(reg.assign(&path("journal"), [88; 24]).is_err());
        assert_eq!(reg.assign(&path("journal"), op).unwrap(), next_pin);
        assert_eq!(reg.assign(&path("journal"), op).unwrap(), next_pin);
        if service.is_some() {
            let before = reg.head();
            assert!(reg.assign(&path("missing"), op).is_err());
            assert!(reg.assign(&path("old-generation"), op).is_err());
            assert_eq!(reg.head(), before);
            assert_eq!(reg.phase(), Phase::Review);
            assert!(!reg.permits(mount, 5));
            assert_eq!(reg.assign(&path("journal"), op).unwrap(), next_pin);
        }
        assert_eq!(reg.generation(), 6);
        assert!(!reg.permits(fresh, 6));
        assert!(Controlled::open(&path("old"), &path("journal"), A.target, book, 5).is_err());
        let mut c = Controlled::enroll(&path("new"), &path("journal"), A.target, book, 6, next_pin)
            .unwrap();
        let read_versions = || {
            let dump = admin(
                "SELECT encode(body,'hex') FROM atomfast.evidence WHERE generation=5 ORDER BY seq",
            );
            let versions: Vec<([u8; 176], [u8; 16])> = dump
                .lines()
                .map(|v| {
                    let bytes: Vec<u8> = (0..v.len())
                        .step_by(2)
                        .map(|i| u8::from_str_radix(&v[i..i + 2], 16).unwrap())
                        .collect();
                    (
                        bytes[..176].try_into().unwrap(),
                        bytes[176..].try_into().unwrap(),
                    )
                })
                .collect();
            versions
        };
        if service.is_some() {
            current.set(&snapshot);
            let missing = reg.compare(&c, read_versions()).unwrap();
            assert!(
                matches!(missing.as_slice(),[Difference::Missing(a),Difference::Missing(b)] if a[28]==42 && b[28]==43)
            );
            assert!(reg
                .approve(op, fresh, [9; 16], &c, read_versions())
                .is_err());
            restore_row(42);
            assert!(
                matches!(reg.compare(&c,read_versions()).unwrap().as_slice(),[Difference::Missing(k)] if k[28]==43)
            );
            assert!(reg
                .approve(op, fresh, [9; 16], &c, read_versions())
                .is_err());
            assert!(!reg.permits(fresh, 6));
            restore_row(43);
            closed();
        }
        let versions = read_versions();
        assert_eq!(versions.len(), 3);
        assert!(
            matches!(reg.compare(&c,versions[..2].iter().copied()).unwrap().as_slice(),[Difference::Missing(k)] if k[28]==43)
        );
        assert!(reg
            .approve(op, fresh, [9; 16], &c, versions[..2].iter().copied())
            .is_err());
        assert!(reg
            .approve(op, mount, [9; 16], &c, versions.clone())
            .is_err());
        reg.approve(op, fresh, [9; 16], &c, versions).unwrap();
        assert!(reg.permits(fresh, 6));
        assert!(!reg.permits(mount, 5));
        assert!(reg.begin(fresh, 6, op).is_err());
        let pin = reg.head();
        drop(reg);
        assert!(Registry::open(&path("registry"), checkpoint).is_err());
        assert!(Registry::open(&path("registry"), pin)
            .unwrap()
            .permits(fresh, 6));
        admin("BEGIN;
 SELECT atomfast.arm_site(decode(repeat('01',24),'hex'),6,decode(repeat('0a',24),'hex'),8,decode(repeat('0c',24),'hex'));
 INSERT INTO atomfast.admission VALUES('af_m1_probe',1,decode(repeat('01',24),'hex'),6,6,
 decode(repeat('14',24),'hex'),decode(repeat('15',24),'hex'),clock_timestamp()+interval '1 hour');
 INSERT INTO atomfast.scope VALUES('af_m1_probe',1,decode(repeat('09',24),'hex'));
 INSERT INTO atomfast.attester VALUES(decode(repeat('15',24),'hex'),1,decode(repeat('08',24),'hex'),
 'af_witness_probe',clock_timestamp()+interval '1 hour');

 COMMIT");
        assert_eq!(
            send_via(
                &mut PgConnection::prepared(prepare_pipe(named_session(true, current.get()))),
                A,
                &body
            ),
            Err(Failure::Denied)
        );
        let a = Attempt {
            database_generation: 6,
            session: [20; 24],
            grant: [21; 24],
            attempt: [22; 24],
            ..A
        };
        let verify = rows(&slots, Operation::Verify);
        if let Some(http) = service {
            transmit(&snapshot, !http, a, &verify, Stored);
            assert_eq!(queue().turn(&mut c, a.grant, 1).unwrap(), 3);
            transmit(
                &snapshot,
                !http,
                Attempt {
                    attempt: [23; 24],
                    batch_generation: 9,
                    ..a
                },
                &verify,
                Witnessed,
            );
            assert_eq!(queue().turn(&mut c, a.grant, 1).unwrap(), 0);
            current.set(&db);
            closed();
        } else {
            let mut live = PgConnection::prepared(open(true));
            let r = send_via(&mut live, a, &packet(&a, &verify)).unwrap();
            assert_eq!(r[HEADER + 58], 1);
            assert_eq!(queue().turn(&mut c, a.grant, 1).unwrap(), 3);
            let a = Attempt {
                attempt: [23; 24],
                ..a
            };
            let r = send_via(&mut live, a, &packet(&a, &verify)).unwrap();
            assert!(r[HEADER..].chunks_exact(64).all(|r| r[58] == 2));
        }
        fn send_via(db: &mut PgConnection<Pipe>, a: Attempt, b: &[u8]) -> Result<Vec<u8>, Failure> {
            post(db, Some(&a), "POST", PATH, MIME, b)
        }
    }

    #[test]
    #[ignore = "needs fresh isolated PostgreSQL with migrations 1–6 and manifest_fixture"]
    fn raw_manifest() {
        manifest_case(false, false);
    }

    #[test]
    #[ignore = "isolated PostgreSQL 17 with migrations 1–14 and loss fixture"]
    fn event_manifest() {
        manifest_case(true, false);
    }

    #[test]
    #[ignore = "isolated PostgreSQL 17 with migrations 1–14 and loss fixture"]
    fn event_attempt_manifest() {
        manifest_case(true, true);
    }
    fn manifest_case(events: bool, attempted: bool) {
        use atomfast_gateway::{
            afm_store::status::Binding,
            catalog::Source,
            manifest::{Profile, Status, Transfer},
        };
        let binding = Binding {
            target: A.target,
            database_generation: A.database_generation,
            revision: A.binding_revision,
            medium: [3; 16],
        };
        let src = Source {
            device: 0x020000000001,
            source_id: 11,
            config_revision: 4,
            dictionary_revision: 73,
            source_revision: 1,
        };
        let mut ctx = [0u8; 72];
        if attempted {
            ctx[..24].copy_from_slice(&binding.target);
            ctx[24..32].copy_from_slice(&binding.revision.to_le_bytes());
            ctx[32..48].copy_from_slice(&binding.medium);
            ctx[48..56].copy_from_slice(&binding.database_generation.to_le_bytes());
            ctx[56..64].copy_from_slice(&binding.revision.to_le_bytes());
        }
        let profile = Profile {
            accounting_area: events.then_some([21; 24]),
            instance: [9; 24],
            board: [2, 0, 0, 0, 0, 2],
            first: src,
        };
        use atomfast_server::{
            witness::{Controlled, Journal},
            worker::Queue,
        };
        let id = std::env::var("AF_TEST_PG_CONTAINER").unwrap();
        let db = std::env::var("AF_TEST_PG_DATABASE").unwrap();
        let root = std::path::PathBuf::from(std::env::var_os("AF_WITNESS_TEST_DIR").unwrap());
        let log = root.join(format!("{db}.afw"));
        let pin = root.join(format!("{db}.pins"));
        let initial = Journal::create(&log, A.target, [8; 24], 5).unwrap().head();
        let mut c = Controlled::enroll(&pin, &log, A.target, [8; 24], 5, initial).unwrap();
        let start = || {
            Queue::start(Command::new("docker").args([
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
            .unwrap()
        };
        let mut db = PgConnection::prepared(open(true));
        let mut a = A;
        let mut raw = slot(729);
        raw[80] = 4;
        raw[120] = 11;
        let r = [Raw::local(&raw, 73, 1, Operation::Insert).unwrap()];
        assert_eq!(
            db.call(&a, &packet(&a, &r), &r).unwrap(),
            [MissingDependency]
        );
        use atomfast_core::time::{Anchor, Mark, Segment};
        use atomfast_gateway::{
            afm_store::clock_store::Evidence,
            clock::{Binding as TimeBinding, Boundary, Origin, Quality},
        };
        let boundary = Boundary::boot(profile.instance, 1);

        let evidence = |id: u64| Evidence {
            source_index: 1,
            binding: TimeBinding {
                dictionary_revision: 74 + id,
                boundary,
                origin: Origin::Ntp,
                quality: Quality::Ntp,
                confirmed: true,
                anchor: Anchor {
                    id,
                    revision: 0x400000001,
                    at: Mark {
                        mono_us: 50,
                        ..boundary.first
                    },
                    utc_us: -100,
                    valid_from_us: 0,
                    valid_to_us: 100,
                    segment: Some(Segment {
                        start_us: 0,
                        end_us: 100,
                        jump_epoch: 0,
                    }),
                    anchor_error_us: Some(2),
                    drift_ppm: Some(1),
                },
            },
        };
        let mut objects = vec![(7, 1), (8, 1), (10, 1), (10, 0x300000001)];
        if events {
            objects.insert(0, (7, 8));
        }
        let expected_count = 6 + usize::from(events);
        macro_rules! object {
            ($kind:expr,$id:expr,$buf:expr) => {
                if $kind == 7 && $id == 8 {
                    profile.event_source($buf)
                } else if $kind == 10 {
                    profile.clock_object(src, evidence($id), $buf)
                } else {
                    profile.object(src, $kind, $buf)
                }
                .unwrap()
            };
        }
        for &(kind, id) in &objects {
            let mut buf = [0; 1024];
            let object = object!(kind, id, &mut buf);
            assert!(object.count() > 1);
            if (kind == 10 && id == 1) || (kind == 7 && id == 8) {
                // Fresh digest over a malformed description must not reserve the key.
                use atomfast_core::fragment::Object;
                let malformed = Object::new(object.key(), b"{}").unwrap();
                let mut req = vec![0; HEADER];
                a.attempt[0] += 1;
                a.batch_generation += 1;
                let mut t = Transfer::new(binding, malformed);
                let mut tmp = [0; LIMIT];
                t.plan(&a, &mut tmp).unwrap();
                req.copy_from_slice(&tmp[..HEADER]);
                req.extend_from_slice(&malformed.part(0, Operation::Insert).unwrap().encode());
                assert_eq!(db.manifest(&a, &req).unwrap()[HEADER + 58], 7);
            }
            let mut t = Transfer::new(binding, object);
            let mut request = [0; LIMIT];
            for step in 0..3 {
                a.attempt[0] += 1;
                a.batch_generation += 1;
                let n = t.plan(&a, &mut request).unwrap();
                let req = &request[..n];
                let answer = if step == 1 {
                    post(&mut db, Some(&a), "POST", PATH, MIME, req).unwrap()
                } else {
                    db.manifest(&a, req).unwrap()
                };
                let mut bad = answer.clone();
                bad[HEADER + 48] ^= 1;
                assert_eq!(t.accept(Some(&a), &a, req, &bad), None);
                assert_eq!(t.accept(None, &a, req, &answer), None);
                let status = t.accept(Some(&a), &a, req, &answer).unwrap();
                match step {
                    0 => assert_eq!(status, Status::Send),
                    1 => {
                        assert_eq!(status, Status::Waiting);
                        assert!(!t.allows(binding, object));
                        assert_eq!(answer[HEADER + 58], 3);
                        assert_eq!(answer[answer.len() - 6], 1);
                        t.recheck();
                    }
                    _ => {
                        assert_eq!(status, Status::Stored);
                        assert!(t.allows(binding, object));
                        assert!(!t.allows(
                            Binding {
                                database_generation: 6,
                                ..binding
                            },
                            object
                        ));
                        let mut different = req.to_vec();
                        different[HEADER + 104] ^= 1;
                        assert_eq!(db.manifest(&a, &different).unwrap()[HEADER + 58], 4);
                    }
                }
            }
            if kind == 7 {
                assert_eq!(
                    db.call(&a, &packet(&a, &r), &r).unwrap(),
                    [MissingDependency]
                );
            }
        }
        if events {
            use atomfast_core::{
                fragment::{Key, Object},
                loss::{Interval, Role, RESTORE_UNCERTAIN},
            };
            let mut submit = |kind, id, body: &[u8], op, area| {
                let obj = Object::new(
                    Key {
                        instance: [area; 24],
                        kind,
                        id,
                        revision: 3,
                        dictionary: 73,
                        source: 1,
                    },
                    body,
                )
                .unwrap();
                a.attempt[0] += 1;
                a.batch_generation += 1;
                let size = HEADER + 304 * obj.count();
                let mut req = atomfast_core::batch::request_header(&a, obj.count(), size)
                    .unwrap()
                    .to_vec();
                for i in 0..obj.count() {
                    req.extend(obj.part(i as u32, op).unwrap().encode());
                }
                post(&mut db, Some(&a), "POST", PATH, MIME, &req).map(|ans| {
                    ans[HEADER..]
                        .chunks_exact(64)
                        .map(|row| row[58])
                        .collect::<Vec<_>>()
                })
            };
            let row = Interval {
                stream: 1,
                boot: 0,
                start_us: 0,
                end_us: 0,
                first: 1,
                version: 1,
                basis: 11,
                attempt: if attempted { 13 } else { 0 },
                flags: RESTORE_UNCERTAIN,
                role: Role::Independent,
                additional: 0,
            }
            .encode()
            .unwrap();
            let ins = Operation::Insert;
            assert_eq!(submit(17, 1, &ctx, Operation::Verify, 21).unwrap(), [8]);
            assert_eq!(submit(16, 1, &row, ins, 21).unwrap(), [3]);
            assert_eq!(submit(17, 2, &ctx, ins, 21).unwrap(), [7]);
            assert_eq!(submit(17, 1, &ctx, ins, 21).unwrap(), [1]);
            assert_eq!(submit(17, 1, &ctx, Operation::Verify, 21).unwrap(), [1]);
            let mut changed = [1; 72];
            changed[64..].fill(0);
            assert_eq!(submit(17, 1, &changed, ins, 21).unwrap(), [4]);
            assert_eq!(submit(16, 1, &row, ins, 21).unwrap(), [1]);
            let mut summary = [0; 2944];
            summary[..8].copy_from_slice(b"AFQ1\x01\0\0\0");
            summary[8..32].fill(21);
            summary[32] = 3;
            summary[192] = 1;
            summary[56] = 1;
            summary[80] = 1;
            summary[128] = 128;
            summary[132] = 1;
            summary[384] = 1;
            use sha2::{Digest, Sha256};
            let mut catalogue = Sha256::new();
            catalogue.update(1u64.to_le_bytes());
            catalogue.update([9u8; 24]);
            catalogue.update(1u32.to_le_bytes());
            summary[160..192].copy_from_slice(&catalogue.finalize());
            summary[200..232].copy_from_slice(&Sha256::digest(row));
            assert_eq!(submit(15, 1, &summary, ins, 21).unwrap(), [3; 15]);
            assert_eq!(
                submit(15, 1, &summary, Operation::Verify, 21).unwrap(),
                [3; 15]
            );
            assert!(submit(17, 1, &ctx, ins, 9).is_err());
            db = PgConnection::prepared(open(true));
        }
        a.attempt[0] += 1;
        a.batch_generation += 1;
        assert_eq!(db.call(&a, &packet(&a, &r), &r).unwrap(), [Stored]);
        let mut later = raw;
        later[36] = 2;
        later[88] = 1;
        later[92] = 4;
        later[72..80].copy_from_slice(&(-149i64).to_le_bytes());
        let correct = |s| Raw::local(s, 74 + 0x300000001, 1, Operation::CorrectTime).unwrap();
        let mut wrong = later;
        wrong[72] ^= 1;
        for (s, expected) in [(&wrong, Invalid), (&later, Stored)] {
            a.attempt[0] += 1;
            a.batch_generation += 1;
            let rr = [correct(s)];
            assert_eq!(db.call(&a, &packet(&a, &rr), &rr).unwrap(), [expected]);
        }
        let mut q = start();
        assert_eq!(q.turn(&mut c, A.grant, 1).unwrap(), expected_count);
        drop(q);
        drop(c);
        let mut c = Controlled::open(&pin, &log, A.target, [8; 24], 5).unwrap();
        let mut q = start();
        assert_eq!(q.turn(&mut c, A.grant, 1).unwrap(), 0);
        assert_eq!(
            std::fs::metadata(&log).unwrap().len(),
            (expected_count as u64 + 2) * 256
        );
        for (worker, grant, expected) in [
            (1, A.grant, Status::Witnessed),
            (0, [7; 24], Status::Stored),
        ] {
            a.worker = worker;
            a.grant = grant;
            for &(kind, id) in &objects {
                let mut buf = [0; 1024];
                let obj = object!(kind, id, &mut buf);
                let mut t = Transfer::new(binding, obj);
                let mut req = [0; LIMIT];
                a.attempt[0] += 1;
                a.batch_generation += 1;
                let n = t.plan(&a, &mut req).unwrap();
                let answer = post(&mut db, Some(&a), "POST", PATH, MIME, &req[..n]).unwrap();
                assert_eq!(t.accept(Some(&a), &a, &req[..n], &answer), Some(expected));
            }
        }
        assert_eq!(q.turn(&mut c, [7; 24], 0).unwrap(), expected_count);
        assert_eq!(
            std::fs::metadata(&log).unwrap().len(),
            (expected_count as u64 + 2) * 256
        );
        if events {
            use atomfast_server::{afq::Source as Entry, worker::LossRequest};
            let request = LossRequest {
                permit: A.grant,
                worker: 1,
                binding: 6,
                area: [21; 24],
                revision: 3,
            };
            let sources = [Entry {
                index: 1,
                instance: [9; 24],
                stream: 1,
                event: false,
                dependencies: 0,
            }];
            let head = c.head();
            assert!(q
                .read_loss(
                    &c,
                    &LossRequest {
                        binding: 7,
                        ..request
                    },
                    &sources
                )
                .is_err());
            assert!(q
                .read_loss(
                    &c,
                    &request,
                    &[Entry {
                        instance: [10; 24],
                        ..sources[0]
                    }]
                )
                .is_err());
            let snapshot = q.read_loss(&c, &request, &sources).unwrap();
            assert_eq!(c.head(), head);
            assert_eq!(snapshot.intervals()[0].basis, 11);
            assert_eq!(snapshot.contexts(), Some([ctx].as_slice()));
            use atomfast_core::fragment::{Key, Object};
            let verify = |db: &mut PgConnection<Pipe>, a: &mut Attempt, lane: u8| {
                a.worker = lane;
                a.grant = if lane == 1 { A.grant } else { [7; 24] };
                a.attempt[0] += 1;
                a.batch_generation += 1;
                let obj = Object::new(
                    Key {
                        instance: request.area,
                        kind: 15,
                        id: 1,
                        revision: 3,
                        dictionary: 73,
                        source: 1,
                    },
                    snapshot.bytes(),
                )
                .unwrap();
                let mut t = Transfer::new(binding, obj);
                let mut buf = [0; LIMIT];
                let n = t.plan(a, &mut buf).unwrap();
                let reply = post(db, Some(a), "POST", PATH, MIME, &buf[..n]).unwrap();
                t.accept(Some(a), a, &buf[..n], &reply).unwrap()
            };
            assert_eq!(verify(&mut db, &mut a, 1), Status::Waiting);
            assert!(q
                .attest_loss(&mut c, &request, &sources, &[[1; 72]])
                .is_err());
            assert_eq!(head, c.head());
            let mut command = format!(
                "round\nloss 1 6 {} 3 1 1 {}\nsource 1 {} 1 0\ncontext {}\n",
                "15".repeat(24),
                usize::from(attempted),
                "09".repeat(24),
                ctx.iter().map(|b| format!("{b:02x}")).collect::<String>()
            );
            if attempted {
                command.push_str(&format!("attempt 11 {}0d00000000000000\n", "15".repeat(16)));
                let wrong = command.replace("0d00000000000000\n", "0e00000000000000\n");
                assert!(q
                    .supervise(
                        &mut c,
                        [None, Some(A.grant)],
                        wrong.strip_prefix("round\n").unwrap().as_bytes(),
                        Vec::new()
                    )
                    .is_err());
                assert_eq!(head, c.head());
            }
            // The fixture interrupts only the first database receipt.
            assert!(q
                .supervise(
                    &mut c,
                    [None, Some(A.grant)],
                    command.strip_prefix("round\n").unwrap().as_bytes(),
                    Vec::new()
                )
                .is_err());
            assert_ne!(head, c.head());
            assert_eq!(c.snapshots(request.area).unwrap().len(), 1);
            let saved = c.head();
            drop(c);
            let mut c = Controlled::open(&pin, &log, A.target, [8; 24], 5).unwrap();
            assert_eq!(saved, c.head());
            let pin_number = c.record_snapshot(&snapshot).unwrap();
            assert_eq!(saved, c.head());
            assert_eq!(verify(&mut db, &mut a, 1), Status::Waiting);
            let sealed = c.head();
            let mut output = Vec::new();
            assert!(q
                .supervise(
                    &mut c,
                    [Some([7; 24]), None],
                    command.strip_prefix("round\n").unwrap().as_bytes(),
                    &mut output
                )
                .is_err());
            assert!(output.is_empty());
            q.supervise(
                &mut c,
                [Some([7; 24]), Some(A.grant)],
                command.as_bytes(),
                &mut output,
            )
            .unwrap();
            assert_eq!(
                String::from_utf8(output).unwrap(),
                format!("round 0 0\nloss 1 3 {pin_number}\n")
            );
            assert_eq!(verify(&mut db, &mut a, 1), Status::Witnessed);
            assert_eq!(verify(&mut db, &mut a, 0), Status::Waiting);
            let mut repeated = Vec::new();
            q.supervise(
                &mut c,
                [None, Some(A.grant)],
                command.as_bytes(),
                &mut repeated,
            )
            .unwrap();
            assert_eq!(
                String::from_utf8(repeated).unwrap(),
                format!("round 0 0\nloss 1 3 {pin_number}\n")
            );
            // A late extra context cannot change the frozen set, even on the other lane.
            let mut late = [1; 72];
            late[64..].copy_from_slice(&1u64.to_le_bytes());
            let mut req = atomfast_core::batch::request_header(&a, 1, HEADER + 304)
                .unwrap()
                .to_vec();
            let ctx = Object::new(
                Key {
                    instance: request.area,
                    kind: 17,
                    id: 2,
                    revision: 3,
                    dictionary: 73,
                    source: 1,
                },
                &late,
            )
            .unwrap();
            req.extend(ctx.part(0, Operation::Insert).unwrap().encode());
            assert_eq!(db.manifest(&a, &req).unwrap()[HEADER + 58], 4);
            assert_eq!(verify(&mut db, &mut a, 1), Status::Witnessed);
            assert_eq!(sealed, c.head());
            assert_eq!(c.snapshots([21; 24]).unwrap()[0].intervals()[0].first, 1);
        }
    }
    mod journal_flow {
        include!("support/journal_flow.rs");
    }
}
