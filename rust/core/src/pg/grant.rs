//! PostgreSQL binary discovery of a pre-existing site grant. The request
//! contains only public identities. No payload is sent at this point.
use super::END;
use crate::exchange::Attempt;
const SQL: &[u8] = b"SELECT atomfast.current_grant($1::bytea)\0";
pub const REQUEST: usize = 96;
pub const ANSWER: usize = REQUEST + 56;
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Scope {
    pub worker: u8,
    pub target: [u8; 24],
    pub generation: u64,
    pub revision: u64,
    pub instance: [u8; 24],
}
pub struct Lookup {
    scope: Scope,
    request: [u8; REQUEST],
    start: u64,
}
pub enum Decision {
    Absent,
    Issued(Grant),
}
pub struct Grant {
    scope: Scope,
    session: [u8; 24],
    permit: [u8; 24],
    start: u64,
    until: u64,
}
impl Grant {
    /// Echo only a matching authenticated peer's challenge. No renewal:
    /// the service deducts time spent since the original database lookup.
    pub fn service_reply(&self, now: u64, request: &[u8]) -> Option<[u8; ANSWER]> {
        if request.len() != REQUEST {
            return None;
        }
        let challenge = request[72..].try_into().ok()?;
        let expected = Lookup::new(self.live_scope(now)?, challenge, now)?;
        if request != expected.request {
            return None;
        }
        let mut out = [0; ANSWER];
        out[..REQUEST].copy_from_slice(request);
        out[96..120].copy_from_slice(&self.session);
        out[120..144].copy_from_slice(&self.permit);
        out[144..].copy_from_slice(&(self.until - now).to_le_bytes());
        Some(out)
    }
    /// Identity only. The caller must still own the live issuing session.
    pub fn live_scope(&self, now: u64) -> Option<Scope> {
        (self.start <= now && now < self.until).then_some(self.scope)
    }
    pub fn deadline(&self) -> u64 {
        self.until
    }
    /// Also require the live connection and the external supervisor at
    /// each use. A cached deadline alone is not evidence of continued access.
    pub fn attempt(
        &self,
        instance: [u8; 24],
        now: u64,
        number: u64,
        nonce: [u8; 24],
    ) -> Option<Attempt> {
        if instance != self.scope.instance
            || now < self.start
            || now >= self.until
            || number == 0
            || nonce == [0; 24]
        {
            return None;
        }
        Some(Attempt {
            target: self.scope.target,
            worker: self.scope.worker,
            session: self.session,
            grant: self.permit,
            attempt: nonce,
            database_generation: self.scope.generation,
            binding_revision: self.scope.revision,
            batch_generation: number,
        })
    }
}
impl Lookup {
    pub fn new(scope: Scope, challenge: [u8; 24], start: u64) -> Option<Self> {
        if scope.worker > 1 || challenge == [0; 24] {
            return None;
        }
        let mut b = [0; REQUEST];
        b[..4].copy_from_slice(b"AFG\x01");
        b[4] = scope.worker;
        b[8..32].copy_from_slice(&scope.target);
        b[32..40].copy_from_slice(&scope.generation.to_le_bytes());
        b[40..48].copy_from_slice(&scope.revision.to_le_bytes());
        b[48..72].copy_from_slice(&scope.instance);
        b[72..].copy_from_slice(&challenge);
        Some(Self {
            scope,
            request: b,
            start,
        })
    }
    /// Unnamed statement, unnamed portal. Leave the named batch CALL intact.
    pub fn encode<'a>(&self, out: &'a mut [u8]) -> Option<&'a [u8]> {
        query(SQL, &self.request, out)
    }
    /// Cumulative response. No authority before the idle ReadyForQuery.
    pub fn reply(&self, now: u64, b: &[u8]) -> Result<Option<Grant>, super::Error> {
        match self.decision(now, b)? {
            None => Ok(None),
            Some(Decision::Absent) => Err(super::Error::Grant),
            Some(Decision::Issued(grant)) => Ok(Some(grant)),
        }
    }
    /// Only a complete SQL NULL can indicate an unenrolled secondary.
    /// Invalid echoes, expired grants and malformed replies remain errors.
    pub fn decision(&self, now: u64, b: &[u8]) -> Result<Option<Decision>, super::Error> {
        use super::Error::*;
        if now < self.start {
            return Err(Budget);
        }
        scalar(b, ANSWER, |row| {
            let Some(data) = row else {
                return Ok(Decision::Absent);
            };
            self.service_grant(now, data).map(Decision::Issued)
        })
    }

    pub fn service_request(&self) -> &[u8; REQUEST] {
        &self.request
    }

    /// Called only with a complete binary reply on the same authenticated stream.
    pub fn service_grant(&self, now: u64, data: &[u8]) -> Result<Grant, super::Error> {
        use super::Error::{Budget, Protocol};
        if now < self.start {
            return Err(Budget);
        }
        if data.len() != ANSWER {
            return Err(Protocol);
        }
        if data[..REQUEST] != self.request {
            return Err(super::Error::Grant);
        }
        let session = data[96..120].try_into().unwrap();
        let permit = data[120..144].try_into().unwrap();
        // Charge the full round trip against the server lifetime.
        let until = self
            .start
            .checked_add(u64::from_le_bytes(data[144..].try_into().unwrap()))
            .ok_or(Budget)?;
        if now >= until || session == [0; 24] || permit == [0; 24] {
            return Err(super::Error::Grant);
        }
        Ok(self::Grant {
            scope: self.scope,
            session,
            permit,
            start: self.start,
            until,
        })
    }
}

fn query<'a>(sql: &[u8], request: &[u8], out: &'a mut [u8]) -> Option<&'a [u8]> {
    let parse = 4 + 1 + sql.len() + 6;
    let n = 1 + parse + 17 + request.len() + END.len();
    let b = out.get_mut(..n)?;
    b[0] = b'P';
    b[1..5].copy_from_slice(&(parse as u32).to_be_bytes());
    b[5] = 0;
    b[6..6 + sql.len()].copy_from_slice(sql);
    b[parse - 5..=parse].copy_from_slice(&[0, 1, 0, 0, 0, 17]);
    let bind = &mut b[parse + 1..];
    bind[0] = b'B';
    bind[1..5].copy_from_slice(&((20 + request.len()) as u32).to_be_bytes());
    bind[5..13].copy_from_slice(&[0, 0, 0, 1, 0, 1, 0, 1]);
    bind[13..17].copy_from_slice(&(request.len() as u32).to_be_bytes());
    bind[17..17 + request.len()].copy_from_slice(request);
    bind[17 + request.len()..].copy_from_slice(END);
    Some(b)
}

fn scalar<T>(
    mut b: &[u8],
    size: usize,
    decode: impl FnOnce(Option<&[u8]>) -> Result<T, super::Error>,
) -> Result<Option<T>, super::Error> {
    use super::Error::*;
    if b.len() > super::EXTRA {
        return Err(Budget);
    }
    let mut row = None;
    for tag in b"12DCZ" {
        if b.len() < 5 {
            return Ok(None);
        }
        let n = super::number(&b[1..5]);
        if b[0] == b'E' {
            return Err(Backend);
        }
        if b[0] != *tag || !(4..super::EXTRA).contains(&n) {
            return Err(Protocol);
        }
        if b.len() <= n {
            return Ok(None);
        }
        let v = &b[5..=n];
        b = &b[n + 1..];
        match *tag {
            b'1' | b'2' if v.is_empty() => (),
            b'D' if v == [0, 1, 255, 255, 255, 255] => (),
            b'D' if v.len() == 6 + size && v[..2] == [0, 1] && super::number(&v[2..]) == size => {
                row = Some(&v[6..])
            }
            b'C' if v == b"SELECT 1\0" => (),
            b'Z' if v == b"I" && b.is_empty() => (),
            _ => return Err(Protocol),
        }
    }
    decode(row).map(Some)
}

/// A candidate is only an address for a subsequent grant lookup. Neither a
/// permit nor a command to change durable state can be obtained here.
pub struct Discovery([u8; 56]);
impl Discovery {
    pub fn new(instance: [u8; 24], challenge: [u8; 24]) -> Option<Self> {
        if instance == [0; 24] || instance == [255; 24] || challenge == [0; 24] {
            return None;
        }
        let mut request = [0; 56];
        request[..4].copy_from_slice(b"AFD\x01");
        request[8..32].copy_from_slice(&instance);
        request[32..].copy_from_slice(&challenge);
        Some(Self(request))
    }
    pub fn encode<'a>(&self, out: &'a mut [u8]) -> Option<&'a [u8]> {
        query(
            b"SELECT atomfast.current_destination($1::bytea)\0",
            &self.0,
            out,
        )
    }
    /// Compare with the persisted primary without adopting a different recipient.
    pub fn confirm(&self, expected: Scope, b: &[u8]) -> Result<Option<()>, super::Error> {
        match self.reply(b)? {
            None => Ok(None),
            Some(actual) if actual == expected => Ok(Some(())),
            Some(_) => Err(super::Error::Destination),
        }
    }
    pub fn reply(&self, b: &[u8]) -> Result<Option<Scope>, super::Error> {
        scalar(b, 96, |row| {
            let data = row.ok_or(super::Error::Grant)?;
            let target = data[56..80].try_into().unwrap();
            let generation = u64::from_le_bytes(data[80..88].try_into().unwrap());
            let revision = u64::from_le_bytes(data[88..96].try_into().unwrap());
            if data[..56] != self.0 || target == [0; 24] || generation == 0 || revision == 0 {
                return Err(super::Error::Grant);
            }
            Ok(Scope {
                worker: 0,
                instance: self.0[8..32].try_into().unwrap(),
                target,
                generation,
                revision,
            })
        })
    }
}

#[test]
fn optional_worker_requires_complete_null_response() {
    let scope = Scope {
        worker: 1,
        target: [1; 24],
        generation: 2,
        revision: 3,
        instance: [4; 24],
    };
    let request = Lookup::new(scope, [8; 24], 1).unwrap();
    let full =
        b"1\0\0\0\x042\0\0\0\x04D\0\0\0\x0a\0\x01\xff\xff\xff\xffC\0\0\0\x0dSELECT 1\0Z\0\0\0\x05I";
    for n in 0..full.len() {
        assert!(matches!(request.decision(2, &full[..n]), Ok(None)));
    }
    assert!(matches!(
        request.decision(2, full),
        Ok(Some(Decision::Absent))
    ));
    assert!(matches!(request.reply(2, full), Err(super::Error::Grant)));
    let mut invalid = *full;
    *invalid.last_mut().unwrap() = b'T';
    assert!(matches!(
        request.decision(2, &invalid),
        Err(super::Error::Protocol)
    ));
}

#[test]
fn destination_requires_an_exact_echo_and_complete_idle_reply() {
    use super::Error;
    let instance = [9; 24];
    assert!(Discovery::new([0; 24], [1; 24]).is_none());
    assert!(Discovery::new(instance, [0; 24]).is_none());
    let q = Discovery::new(instance, [8; 24]).unwrap();
    let mut buf = [0; 256];
    let wire = q.encode(&mut buf).unwrap();
    let mut request = [0; 56];
    request[..4].copy_from_slice(b"AFD\x01");
    request[8..32].fill(9);
    request[32..].fill(8);
    assert!(wire.ends_with(END));
    assert_eq!(
        &wire[wire.len() - END.len() - 56..wire.len() - END.len()],
        request
    );
    let mut b = [0; 137];
    b[..21].copy_from_slice(b"1\0\0\0\x042\0\0\0\x04D\0\0\0\x6a\0\x01\0\0\0\x60");
    b[21..77].copy_from_slice(&request);
    b[77..101].fill(3);
    b[101..109].copy_from_slice(&5u64.to_le_bytes());
    b[109..117].copy_from_slice(&6u64.to_le_bytes());
    b[117..].copy_from_slice(b"C\0\0\0\x0dSELECT 1\0Z\0\0\0\x05I");
    for i in 0..b.len() {
        assert!(q.reply(&b[..i]).unwrap().is_none());
    }
    let scope = q.reply(&b).unwrap().unwrap();
    assert_eq!(
        (
            scope.target,
            scope.generation,
            scope.revision,
            scope.worker,
            scope.instance
        ),
        ([3; 24], 5, 6, 0, instance)
    );
    for n in 0..b.len() {
        assert!(q.confirm(scope, &b[..n]).unwrap().is_none());
    }
    assert_eq!(q.confirm(scope, &b).unwrap(), Some(()));
    for mismatch in [
        Scope {
            target: [4; 24],
            ..scope
        },
        Scope { worker: 1, ..scope },
        Scope {
            revision: 7,
            ..scope
        },
        Scope {
            generation: 7,
            ..scope
        },
        Scope {
            instance: [5; 24],
            ..scope
        },
    ] {
        assert!(matches!(q.confirm(mismatch, &b), Err(Error::Destination)));
    }
    for r in [21..22, 29..30, 53..54, 77..101, 101..109, 109..117] {
        let mut bad = b;
        bad[r].fill(0);
        assert!(matches!(q.reply(&bad), Err(Error::Grant)));
    }
    let mut dirty = b;
    *dirty.last_mut().unwrap() = b'T';
    assert!(matches!(q.reply(&dirty), Err(Error::Protocol)));
    let null =
        b"1\0\0\0\x042\0\0\0\x04D\0\0\0\x0a\0\x01\xff\xff\xff\xffC\0\0\0\x0dSELECT 1\0Z\0\0\0\x05I";
    assert!(matches!(q.reply(null), Err(Error::Grant)));
    assert!(matches!(q.confirm(scope, null), Err(Error::Grant)));
    for n in 0..null.len() {
        assert!(q.reply(&null[..n]).unwrap().is_none());
    }
}
