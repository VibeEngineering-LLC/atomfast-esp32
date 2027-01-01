use super::*;
use crate::{
    batch_socket::{Duplex, Prepared},
    pg_bridge::{self, Reply},
    update_owner::tests::{binding, SOURCES},
};
use atomfast_core::{
    exchange::{Kind, Operation},
    pg::grant::{Lookup, Scope},
};
use std::{
    io::{self, Read, Write},
    vec::Vec,
};

struct Stream(Vec<u8>, Option<&'static str>);
impl Read for Stream {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let n = self.0.len();
        out[..n].copy_from_slice(&self.0);
        self.0.clear();
        Ok(n)
    }
}
impl Write for Stream {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl Duplex for Stream {
    fn nonblocking(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn authority(&self) -> Option<&str> {
        self.1
    }
}

const S: Scope = Scope {
    target: [1; 24],
    generation: 3,
    revision: 2,
    instance: [5; 24],
    worker: 0,
};
fn grant() -> pg::grant::Grant {
    let q = Lookup::new(S, [6; 24], 1).unwrap();
    let mut buf = b"1\0\0\0\x042\0\0\0\x04D\0\0\0\xa2\0\x01\0\0\0\x98".to_vec();
    buf.extend(q.service_request());
    buf.extend([7; 48]);
    buf.extend(99u64.to_le_bytes());
    buf.extend(b"C\0\0\0\x0dSELECT 1\0Z\0\0\0\x05I");
    q.reply(2, &buf).unwrap().unwrap()
}
fn mailbox() -> (Mailbox, pg_bridge::Worker<Prepared<Stream>>) {
    let stream = Stream(b"1\0\0\0\x04Z\0\0\0\x05I".to_vec(), None);
    let prepared = Prepared::open(stream, || true, || panic!()).unwrap();
    pg_bridge::pair(prepared, grant(), S.instance, None, 80)
}
fn service() -> (Mailbox, pg_bridge::Worker<Stream>) {
    let q = Lookup::new(S, [8; 24], 3).unwrap();
    let mut buf =
        b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 152\r\n\r\n"
            .to_vec();
    buf.extend(grant().service_reply(3, q.service_request()).unwrap());
    pg_bridge::service_pair(
        Stream(buf, Some("example.test")),
        S,
        [8; 24],
        None,
        110,
        || Some(3),
        || panic!(),
    )
    .unwrap()
}
#[test]
fn leases_are_independent_and_do_not_prove_contracts() {
    let b = binding(SOURCES[0]);
    let (db, worker) = mailbox();
    let (http, _server) = service();
    let inspect = |now, selected, scope| {
        Evidence::new(
            b,
            now,
            Some(Channel::grant(&db)),
            Some(Channel::grant(&http)),
        )
        .inspect(selected, Some(scope))
    };
    assert_eq!(inspect(5, b, S), [State::GrantOnly; 2]);
    let report = crate::inventory::tests::installed();
    let paths = Evidence::new(b, 5, Some(Channel::grant(&db)), Some(Channel::grant(&http)));
    assert_eq!(report.contracts(b, &paths), [State::GrantOnly; 2]);
    assert!(report
        .finish(
            b,
            crate::inventory::Checks {
                contracts: paths,
                modes: true,
                rollback: true,
            }
        )
        .is_none());
    assert_eq!(inspect(80, b, S), [State::Unavailable, State::GrantOnly]);
    assert_eq!(inspect(100, b, S), [State::Unavailable; 2]);
    for scope in [
        Scope { generation: 4, ..S },
        Scope {
            target: [9; 24],
            ..S
        },
        Scope {
            instance: [9; 24],
            ..S
        },
        Scope { revision: 3, ..S },
    ] {
        assert_eq!(inspect(5, b, scope), [State::Rejected; 2]);
    }
    for n in 0..4 {
        let mut other = b;
        match n {
            0 => other.epoch += 1,
            1 => other.pin.selected_at.working.sha256[0] ^= 1,
            2 => other.pin.selection.candidate.sha256[0] ^= 1,
            _ => other.pin.selection.session.operation += 1,
        }
        assert_eq!(inspect(5, other, S), [State::Rejected; 2]);
    }
    assert_eq!(
        Evidence::new(b, 5, Some(Channel::grant(&http)), None).inspect(b, Some(S)),
        [State::Rejected, State::Unavailable]
    );
    drop(worker);
    assert_eq!(inspect(5, b, S), [State::Unavailable, State::GrantOnly]);
}
#[test]
fn only_an_exact_raw_reply_reports_the_envelope_version() {
    let b = binding(SOURCES[0]);
    let (db, _w) = mailbox();
    let (http, _h) = service();
    let pos = Position {
        instance: S.instance,
        stream: 1,
        seq: 1,
        version: 1,
        source_revision: 1,
        kind: Kind::Raw,
        operation: Operation::Insert,
    };
    for (i, m) in [&db, &http].into_iter().enumerate() {
        let sent = m.attempt(5, 1).unwrap();
        let mut envelope = if i == 0 {
            b"2\0\0\0\x04D\0\0\0\xca\0\x01\0\0\0\xc0".to_vec()
        } else {
            b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 192\r\n\r\n".to_vec()
        };
        let off = envelope.len();
        envelope.extend(sent.response_header(1).unwrap());
        envelope.extend(pos.identity());
        envelope.extend([1, 0, 0, 0, 0, 0]);
        if i == 0 {
            envelope.extend(b"C\0\0\0\x09CALL\0Z\0\0\0\x05I");
        }
        let mut r = Reply { sent, envelope };
        let inspect = |reply: &Reply| {
            let mut paths = [None, None];
            paths[i] = Some(Channel::raw(m, reply, core::slice::from_ref(&pos)));
            let [d, s] = paths;
            Evidence::new(b, 5, d, s).inspect(b, Some(S))[i]
        };
        assert_eq!(inspect(&r), State::RawEnvelope(2));
        assert_eq!(inspect(&r).mask(), None);
        for index in [0, 24, 48, 72, 96, 104, 112, 120, 128, 128 + 56, 128 + 58] {
            r.envelope[off + index] ^= 1;
            assert_eq!(inspect(&r), State::Rejected);
            r.envelope[off + index] ^= 1;
        }
        r.sent.session[0] ^= 1;
        assert_eq!(inspect(&r), State::Rejected);
        r.sent.session[0] ^= 1;
        r.envelope.pop();
        assert_eq!(inspect(&r), State::Rejected);
    }
}
