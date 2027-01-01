//! Streaming M1 update protocol. One exclusive owner drives both passes.
//! The network adapter supplies complete blocks and checks end-of-stream
//! before finish. Dropping a pass cancels it; B alone never authorizes boot.
use super::{Image, Slot};
#[cfg(not(all(feature = "f1-local", any(target_os = "espidf", target_os = "none"))))]
use crate::compatibility::Descriptor;
#[cfg(not(all(feature = "f1-local", any(target_os = "espidf", target_os = "none"))))]
use sha2::{Digest, Sha256};
pub const BLOCK: usize = 4096;
pub const MAX_BLOCKS: usize = 79 * 16 + 1;
#[cfg(any(feature = "f1", feature = "f1-install", feature = "f1-fixture"))]
pub const PROFILE: &str = "af-f1-s1-n32";
#[cfg(not(any(feature = "f1", feature = "f1-install", feature = "f1-fixture")))]
pub const PROFILE: &str = "af-m1-s1-n32";
const _: () = assert!(PROFILE.len() < 32);
type Hash = [u8; 32];
type Block = [u8; BLOCK];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Session {
    pub boot: u64,
    /// Unique authenticated local session, invalidated on credential changes.
    pub client: u64,
    pub operation: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Proposal {
    pub session: Session,
    pub working: Slot,
    pub candidate: Image,
    pub bytes: usize,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Size,
    Session,
    Sequence,
    Verification,
    Denied,
    Journal,
    Storage,
    Selection,
}

// ESP-IDF 5.5.7 image and first segment headers, esp_app_desc_t, M1CP.
const DATA: usize = 24 + 8;
const M1CP: usize = DATA + 256;
const PREFIX: usize = M1CP + 256;
type Prefix = [u8; PREFIX];

/// Evidence from the trusted SDK adapter, never deserialized from the client.
/// The pin covers the chosen file including its signature sector and must be
/// fixed independently of this pass. W is the authenticated active image.
pub struct Authenticated {
    pub pinned_sha256: Hash,
    pub working: Image,
    pub working_bytes: usize,
    pub working_prefix: Prefix,
    /// Actual version masks in Р’В§16 order. None for unknown or unmapped
    /// formats (including M1ID/M1ST v3 without an established mapping).
    pub observed: [Option<u32>; 12],
    /// Positive evidence for both images and pending operations, not merely
    /// connectivity. None means unknown. F1 requires proven absence of both.
    pub database: Option<bool>,
    pub service: Option<bool>,
    pub modes: Option<bool>,
    /// Two readable states, same mandatory semantics, reversible access
    /// without destructive migration, including interrupted operations.
    pub rollback: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pass {
    First,
    Readback,
}

/// Fresh trusted SDK adapter for each full pass. Authenticate the complete
/// streamed candidate and W under the pinned key, including length, padding,
/// chip, revision, target, installed S1 layout and loader, and signed segment
/// placement. Return None on any failure or ambiguity. Bind all evidence to
/// this session and these exact images. No implementation is assumed here.
pub trait Verifier {
    fn feed(&mut self, index: usize, block: &Block) -> bool;
    fn authenticate(self, session: Session, working: Slot) -> Option<Authenticated>;
    fn authenticate_upload(self, p: &Proposal, _pass: Pass) -> Option<Authenticated>
    where
        Self: Sized,
    {
        self.authenticate(p.session, p.working)
    }
}
/// Each successful publication includes a durable predecessor check and
/// readback. Failures with unknown effect require reconciliation on the
/// device, never retries using the same confirmation.
#[cfg(not(all(feature = "f1-local", any(target_os = "espidf", target_os = "none"))))]
pub trait Destination {
    /// Revalidate local authorization, expiry, Wi-Fi replay capability, current
    /// working image, selection, power and resources. Consume approval once.
    fn authorize_once(&mut self, p: &Proposal) -> bool;
    /// Recheck the live source against the pinned selection (including
    /// repository/release/asset, name, length and hash where applicable),
    /// consent validity, unchanged W and preflight conditions under the
    /// same exclusive ownership immediately before B. Reject unknowns.
    fn replay_matches(&mut self, p: &Proposal, working: Image) -> bool;
    fn publish_started(&mut self, p: &Proposal) -> bool;
    fn erase(&mut self, inactive: Slot) -> bool;
    fn write(&mut self, inactive: Slot, index: usize, block: &Block) -> bool;
    fn read(&mut self, inactive: Slot, index: usize, block: &mut Block) -> bool;
    fn publish_ready(&mut self, p: &Proposal) -> bool;
    fn select_new(&mut self, p: &Proposal) -> bool;
}
#[cfg(not(all(feature = "f1-local", any(target_os = "espidf", target_os = "none"))))]
fn digest(b: &Block) -> Hash {
    Sha256::digest(b).into()
}
#[cfg(not(all(feature = "f1-local", any(target_os = "espidf", target_os = "none"))))]
fn valid_size(bytes: usize) -> bool {
    (17 * BLOCK..=MAX_BLOCKS * BLOCK).contains(&bytes) && bytes % 65536 == BLOCK
}
#[cfg(not(all(feature = "f1-local", any(target_os = "espidf", target_os = "none"))))]
pub(crate) fn descriptor(b: &Prefix, bytes: usize) -> Result<Descriptor, Error> {
    let size = u32::from_le_bytes([b[28], b[29], b[30], b[31]]) as usize;
    let field = &b[80..112];
    if !valid_size(bytes)
        || b[0] != 0xe9
        || b[1] == 0
        || !(PREFIX - DATA..=bytes - BLOCK - DATA).contains(&size)
        || size % 4 != 0
        || b[32..36] != 0xabcd5432u32.to_le_bytes()
        || !field.starts_with(PROFILE.as_bytes())
        || field[PROFILE.len()..].iter().any(|v| *v != 0)
    {
        return Err(Error::Verification);
    }
    #[cfg(feature = "f1")]
    let result = Descriptor::parse_f1(&b[M1CP..]);
    #[cfg(not(feature = "f1"))]
    let result = Descriptor::parse(&b[M1CP..]);
    result.map_err(|_| Error::Verification)
}
#[cfg(not(all(feature = "f1-local", any(target_os = "espidf", target_os = "none"))))]
fn preflight(
    pass: Pass,
    verify: impl Verifier,
    p: &Proposal,
    prefix: &Prefix,
) -> Result<(Image, [Option<u32>; 12]), Error> {
    let facts = verify
        .authenticate_upload(p, pass)
        .ok_or(Error::Verification)?;
    if facts.pinned_sha256 != p.candidate.sha256
        || facts.working.slot != p.working
        || [facts.database, facts.service] != [Some(!cfg!(feature = "f1")); 2]
        || [facts.modes, facts.rollback] != [Some(true); 2]
    {
        return Err(Error::Verification);
    }
    let working = descriptor(&facts.working_prefix, facts.working_bytes)?;
    let candidate = descriptor(prefix, p.bytes)?;
    working
        .check_pair(&candidate, &facts.observed)
        .map_err(|_| Error::Verification)?;
    Ok((facts.working, facts.observed))
}
#[cfg(not(all(feature = "f1-local", any(target_os = "espidf", target_os = "none"))))]
struct Cursor {
    session: Session,
    next: usize,
    failed: bool,
}
#[cfg(not(all(feature = "f1-local", any(target_os = "espidf", target_os = "none"))))]
impl Cursor {
    fn new(session: Session) -> Self {
        Self {
            session,
            next: 0,
            failed: false,
        }
    }
    fn take<'a>(
        &mut self,
        id: Session,
        index: usize,
        count: usize,
        bytes: &'a [u8],
    ) -> Result<&'a Block, Error> {
        if self.failed {
            return Err(Error::Sequence);
        }
        self.failed = true;
        if id != self.session {
            return Err(Error::Session);
        }
        if index != self.next || index >= count {
            return Err(Error::Sequence);
        }
        bytes.try_into().map_err(|_| Error::Size)
    }
    fn commit(&mut self) {
        self.next += 1;
        self.failed = false
    }
    fn complete(self, n: usize) -> Result<(), Error> {
        if self.failed || self.next != n {
            return Err(Error::Sequence);
        }
        Ok(())
    }
}
#[cfg(not(all(feature = "f1-local", any(target_os = "espidf", target_os = "none"))))]
pub struct First<'a, V> {
    cursor: Cursor,
    working: Slot,
    table: &'a mut [Hash],
    whole: Sha256,
    prefix: Prefix,
    verify: V,
}
#[cfg(not(all(feature = "f1-local", any(target_os = "espidf", target_os = "none"))))]
impl<'a, V: Verifier> First<'a, V> {
    pub fn new(
        id: Session,
        working: Slot,
        bytes: usize,
        table: &'a mut [Hash],
        verify: V,
    ) -> Result<Self, Error> {
        if [id.boot, id.client, id.operation].contains(&0) {
            return Err(Error::Session);
        }
        if !valid_size(bytes) {
            return Err(Error::Size);
        }
        let table = table.get_mut(..bytes / BLOCK).ok_or(Error::Size)?;
        Ok(Self {
            cursor: Cursor::new(id),
            working,
            table,
            whole: Sha256::new(),
            prefix: [0; PREFIX],
            verify,
        })
    }
    pub fn accept(&mut self, id: Session, n: usize, bytes: &[u8]) -> Result<(), Error> {
        let b = self.cursor.take(id, n, self.table.len(), bytes)?;
        if !self.verify.feed(n, b) {
            return Err(Error::Verification);
        }
        if n == 0 {
            self.prefix.copy_from_slice(&b[..PREFIX]);
        }
        self.table[n] = digest(b);
        self.whole.update(b);
        self.cursor.commit();
        Ok(())
    }
    pub fn finish(self) -> Result<Checked<'a>, Error> {
        let session = self.cursor.session;
        self.cursor.complete(self.table.len())?;
        let slot = match self.working {
            Slot::Zero => Slot::One,
            Slot::One => Slot::Zero,
        };
        let proposal = Proposal {
            session,
            working: self.working,
            candidate: Image {
                slot,
                sha256: self.whole.finalize().into(),
            },
            bytes: self.table.len() * BLOCK,
        };
        let (working, observed) = preflight(Pass::First, self.verify, &proposal, &self.prefix)?;
        Ok(Checked {
            proposal,
            working,
            observed,
            table: self.table,
        })
    }
}
#[cfg(not(all(feature = "f1-local", any(target_os = "espidf", target_os = "none"))))]
pub struct Checked<'a> {
    proposal: Proposal,
    working: Image,
    observed: [Option<u32>; 12],
    table: &'a [Hash],
}
#[cfg(not(all(feature = "f1-local", any(target_os = "espidf", target_os = "none"))))]
impl<'a> Checked<'a> {
    /// Authenticated W and inventory used by the first compatibility check.
    pub fn baseline(&self) -> (Image, [Option<u32>; 12]) {
        (self.working, self.observed)
    }
    pub fn proposal(&self) -> Proposal {
        self.proposal
    }
    pub fn confirm<'d, D: Destination>(
        self,
        claim: Proposal,
        dest: &'d mut D,
    ) -> Result<Second<'a, 'd, D>, Error> {
        if claim != self.proposal || !dest.authorize_once(&claim) {
            return Err(Error::Denied);
        }
        Ok(Second {
            cursor: Cursor::new(claim.session),
            checked: self,
            dest,
        })
    }
}
#[cfg(not(all(feature = "f1-local", any(target_os = "espidf", target_os = "none"))))]
pub struct Second<'a, 'd, D> {
    cursor: Cursor,
    checked: Checked<'a>,
    dest: &'d mut D,
}
#[cfg(not(all(feature = "f1-local", any(target_os = "espidf", target_os = "none"))))]
impl<'d, D: Destination> Second<'_, 'd, D> {
    pub fn accept(&mut self, id: Session, n: usize, bytes: &[u8]) -> Result<(), Error> {
        let b = self.cursor.take(id, n, self.checked.table.len(), bytes)?;
        if digest(b) != self.checked.table[n] {
            return Err(Error::Verification);
        }
        let p = &self.checked.proposal;
        if n == 0 {
            if !self.dest.replay_matches(p, self.checked.working) {
                return Err(Error::Denied);
            }
            if !self.dest.publish_started(p) {
                return Err(Error::Journal);
            }
            if !self.dest.erase(p.candidate.slot) {
                return Err(Error::Storage);
            }
        }
        if !self.dest.write(p.candidate.slot, n, b) {
            return Err(Error::Storage);
        }
        self.cursor.commit();
        Ok(())
    }
    pub fn finish(self, verify: impl Verifier, scratch: &mut Block) -> Result<(), Error> {
        self.verify(verify, scratch)?.publish()
    }
    pub(crate) fn verify(
        self,
        mut verify: impl Verifier,
        scratch: &mut Block,
    ) -> Result<Prepared<'d, D>, Error> {
        let p = &self.checked.proposal;
        self.cursor.complete(self.checked.table.len())?;
        let mut whole = Sha256::new();
        let mut prefix = [0; PREFIX];
        for (n, expected) in self.checked.table.iter().enumerate() {
            if !self.dest.read(p.candidate.slot, n, scratch) {
                return Err(Error::Storage);
            }
            if digest(scratch) != *expected || !verify.feed(n, scratch) {
                return Err(Error::Verification);
            }
            whole.update(&scratch[..]);
            if n == 0 {
                prefix.copy_from_slice(&scratch[..PREFIX]);
            }
        }
        if Hash::from(whole.finalize()) != p.candidate.sha256
            || preflight(Pass::Readback, verify, p, &prefix)?.0 != self.checked.working
        {
            return Err(Error::Verification);
        }
        Ok(Prepared {
            dest: self.dest,
            proposal: *p,
        })
    }
}
// Drop the exclusive flash reader before publishing R and changing otadata.
#[cfg(not(all(feature = "f1-local", any(target_os = "espidf", target_os = "none"))))]
pub(crate) struct Prepared<'d, D> {
    dest: &'d mut D,
    proposal: Proposal,
}
#[cfg(not(all(feature = "f1-local", any(target_os = "espidf", target_os = "none"))))]
impl<D: Destination> Prepared<'_, D> {
    pub(crate) fn publish(self) -> Result<(), Error> {
        let p = &self.proposal;
        if !self.dest.publish_ready(p) {
            return Err(Error::Journal);
        }
        if !self.dest.select_new(p) {
            return Err(Error::Selection);
        }
        Ok(())
    }
}
