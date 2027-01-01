//! Read-only PostgreSQL 17 connection test. The transport must verify
//! the peer before sending startup. No downgrade and no password messages.
pub const SSL_REQUEST: [u8; 8] = [0, 0, 0, 8, 4, 210, 22, 47];
pub const QUERY: &[u8] = b"Q\0\0\0\x0dSELECT 1\0";
pub const TERMINATE: &[u8] = b"X\0\0\0\x04";
pub fn startup<'a>(user: &str, db: &str, out: &'a mut [u8]) -> Option<&'a [u8]> {
    if [user, db]
        .iter()
        .any(|s| s.is_empty() || s.len() > 31 || !s.as_bytes().iter().all(u8::is_ascii_graphic))
    {
        return None;
    }
    let mut n = 4;
    for part in [
        b"\0\x03\0\0user\0".as_slice(),
        user.as_bytes(),
        b"\0database\0",
        db.as_bytes(),
        b"\0\0",
    ] {
        out.get_mut(n..n + part.len())?.copy_from_slice(part);
        n += part.len();
    }
    out[..4].copy_from_slice(&(n as u32).to_be_bytes());
    Some(&out[..n])
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    Login,
    Parameters,
    SendQuery,
    Describe,
    Row,
    Command,
    Idle,
    Complete,
    Failed,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fault {
    Protocol,
    Server,
    Unsupported,
}
pub struct Probe {
    phase: Phase,
    remaining: u8,
}
impl Default for Probe {
    fn default() -> Self {
        Self {
            phase: Phase::Login,
            remaining: 64,
        }
    }
}
impl Probe {
    pub fn sent(&mut self) -> bool {
        if self.phase != Phase::SendQuery {
            self.phase = Phase::Failed;
            return false;
        }
        self.phase = Phase::Describe;
        true
    }
    /// Supply one complete backend message without its length word.
    pub fn accept(&mut self, tag: u8, b: &[u8]) -> Result<Phase, Fault> {
        use Phase::*;
        let prior = core::mem::replace(&mut self.phase, Failed);
        self.remaining = self.remaining.checked_sub(1).ok_or(Fault::Protocol)?;
        self.phase = match (prior, tag) {
            (Complete | Failed | SendQuery, _) => return Err(Fault::Protocol),
            (_, b'E') => return Err(Fault::Server),
            (Login, b'R') if b == [0; 4] => Parameters,
            (Login, b'R') if b.len() >= 4 => return Err(Fault::Unsupported),
            (Parameters, b'S')
                if b.last() == Some(&0) && b.iter().filter(|&&x| x == 0).count() == 2 =>
            {
                Parameters
            }
            (Parameters, b'K') if b.len() == 8 => Parameters,
            (Parameters, b'Z') if b == b"I" => SendQuery,
            (Describe, b'T')
                if b.starts_with(&[0, 1])
                    && b.len() >= 21
                    && b[2..].iter().position(|&x| x == 0) == Some(b.len() - 21)
                    && b[b.len() - 12..] == [0, 0, 0, 23, 0, 4, 255, 255, 255, 255, 0, 0] =>
            {
                Row
            }
            (Row, b'D') if b == b"\0\x01\0\0\0\x011" => Command,
            (Command, b'C') if b == b"SELECT 1\0" => Idle,
            (Idle, b'Z') if b == b"I" => Complete,
            _ => return Err(Fault::Protocol),
        };
        Ok(self.phase)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    const ROW: &[u8] = b"\0\x01x\0\0\0\0\0\0\0\0\0\0\x17\0\x04\xff\xff\xff\xff\0\0";
    #[test]
    fn refuses_partial_and_wrong_results() {
        let mut out = [0; 96];
        assert!(startup("test\0bad", "db", &mut out).is_none());
        assert!(startup("test", "db", &mut out[..8]).is_none());
        assert_eq!(
            u32::from_be_bytes(SSL_REQUEST[4..].try_into().unwrap()),
            80877103
        );
        for (tag, b) in [
            (b'D', b"\0\x01\0\0\0\x012".as_slice()),
            (b'Z', b"I"),
            (b'E', b""),
            (b'R', &[0; 4]),
        ] {
            let mut p = Probe::default();
            assert_eq!(p.accept(b'R', &[0; 4]), Ok(Phase::Parameters));
            assert_eq!(p.accept(b'Z', b"I"), Ok(Phase::SendQuery));
            assert!(p.sent());
            assert_eq!(p.accept(b'T', ROW), Ok(Phase::Row));
            assert!(p.accept(tag, b).is_err());
            assert!(p.accept(b'D', b"\0\x01\0\0\0\x011").is_err());
        }
        let mut p = Probe::default();
        assert_eq!(p.accept(b'R', &[0, 0, 0, 10]), Err(Fault::Unsupported));
    }
}
