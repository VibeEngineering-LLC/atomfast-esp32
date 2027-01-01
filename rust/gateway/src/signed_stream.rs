//! Bounded ESP32-S3 framing for both M1 upload passes (docs/08.md §§05, 16).
//! The upload owner independently hashes the complete file, checks the pin,
//! and applies the profile and compatibility policy before acting on evidence.
use crate::stream_hash::StreamHash;
use crate::update::{
    upload::{Authenticated, Pass, Proposal, Session, Verifier, BLOCK, MAX_BLOCKS},
    Slot,
};

type Hash = [u8; 32];
const PAGE: usize = 65536;
const MAX_SEGMENTS: usize = 16;
const PREFIX: usize = 24 + 8 + 256 + 256;

/// Offsets refer to the signed file. Addresses are untrusted until SDK validation.
#[derive(Clone, Copy, Default)]
pub struct Segment {
    pub address: u32,
    pub offset: usize,
    pub bytes: usize,
    // Set only by the streaming parser, after checking the complete payload.
    zero_pad: bool,
}

impl Segment {
    // esptool 4.14 bin_image.py, secure_pad == "2": one final dummy
    // segment, followed by the aligned 16-byte checksum area and SHA-256.
    fn pad_shape(self, body: usize) -> bool {
        self.address == 0
            && (1..PAGE).contains(&self.bytes)
            && self.bytes % 4 == 0
            && self.offset.checked_add(self.bytes).and_then(|n| n.checked_add(48)) == Some(body)
    }

    pub(crate) fn verified_pad(self, body: usize) -> bool {
        self.zero_pad && self.pad_shape(body)
    }
}

/// A fresh, trusted platform implementation is required for every pass.
/// Never implement this with evidence or key material supplied by the uploader.
pub trait TrustedSdk {
    /// Synchronously check the V2 sector with the independently pinned M1
    /// key digest. Return the SDK verified digest only on SB_SUCCESS. Reject
    /// malformed sectors and buffers unsuitable for the platform ABI.
    fn verify_pinned_v2(&mut self, digest: &Hash, sector: &[u8; BLOCK]) -> Option<Hash>;

    /// Called by upload with the actual full-file hash and pass before evidence.
    fn bind_upload(&mut self, _proposal: &Proposal, _pass: Pass) {}

    /// Bind this verified candidate to the authenticated selection and current
    /// session. Check the installed S1 layout, loader, target, chip revision,
    /// segment placement and entry point from the signed header and segments.
    /// Reauthenticate W under the same key, check the executing slot and journal,
    /// and supply fresh evidence for both images. Reject any ambiguity.
    fn evidence(
        self,
        session: Session,
        working: Slot,
        bytes: usize,
        prefix: &[u8; PREFIX],
        segments: &[Segment],
    ) -> Option<Authenticated>;
}

pub struct SignedStream<S> {
    sdk: S,
    body: usize,
    next: usize,
    sha: StreamHash,
    prefix: [u8; PREFIX],
    segments: [Segment; MAX_SEGMENTS],
    count: usize,
    checksum: u8,
    phase: Phase,
}

#[derive(Clone, Copy)]
enum Phase {
    Header(usize),
    Length(usize),
    Data(usize),
    Checksum(usize),
    Digest(usize, Hash),
    Padding,
    Verified,
    Failed,
}

pub const fn valid_size(bytes: usize) -> bool {
    bytes >= PAGE + BLOCK && bytes <= MAX_BLOCKS * BLOCK && bytes % PAGE == BLOCK
}

impl<S: TrustedSdk> SignedStream<S> {
    pub fn new(bytes: usize, sdk: S) -> Option<Self> {
        if !valid_size(bytes) {
            return None;
        }
        Some(Self {
            sdk,
            body: bytes - BLOCK,
            next: 0,
            sha: StreamHash::new()?,
            prefix: [0; PREFIX],
            segments: [Segment::default(); MAX_SEGMENTS],
            count: 0,
            checksum: 0xef,
            phase: Phase::Header(0),
        })
    }

    /// F02 authenticates the installed W directly before A exists.
    #[cfg(feature = "f1-install")]
    pub fn verified_install(&self, chip: crate::target_s3::Chip) -> Option<Hash> {
        let (prefix, segments) = self.verified_parts()?;
        crate::target_s3::check(chip, Slot::Zero, self.body + BLOCK, prefix, segments)?;
        self.verified_hash()
    }

    pub(crate) fn verified_hash(&self) -> Option<Hash> {
        if matches!(self.phase, Phase::Verified) {
            self.sha.snapshot()
        } else {
            None
        }
    }
    pub(crate) fn verified_parts(&self) -> Option<(&[u8; PREFIX], &[Segment])> {
        matches!(self.phase, Phase::Verified).then(|| (&self.prefix, &self.segments[..self.count]))
    }

    // ESP-IDF v5.5.7 esp_app_format.h and esp_image_format.c. Headers
    // and payloads are word-aligned. An 8-byte header can straddle blocks.
    fn parse(&mut self, block: &[u8; BLOCK]) -> Option<()> {
        let base = self.next * BLOCK;
        let mut at = 0;
        if base == 0 {
            self.count = usize::from(block[1]);
            if block[0] != 0xe9
                || !(1..=MAX_SEGMENTS).contains(&self.count)
                || block[12..14] != 9u16.to_le_bytes()
                || block[23] != 1
            {
                return None;
            }
            self.prefix.copy_from_slice(&block[..PREFIX]);
            at = 24;
        }
        let mut hashed = 0;
        while at < BLOCK {
            let pos = base + at;
            let word = || Some(u32::from_le_bytes(block.get(at..at + 4)?.try_into().ok()?));
            match self.phase {
                Phase::Header(i) => {
                    self.segments[i].address = word()?;
                    at += 4;
                    self.phase = Phase::Length(i);
                }
                Phase::Length(i) => {
                    let length = word()?;
                    self.segments[i].address.checked_add(length)?;
                    let bytes = length as usize;
                    let offset = pos + 4;
                    if bytes % 4 != 0
                        || bytes > self.body - offset
                        || (i == 0 && bytes < PREFIX - 32)
                    {
                        return None;
                    }
                    self.segments[i].offset = offset;
                    self.segments[i].bytes = bytes;
                    let segment = self.segments[i];
                    if segment.address == 0
                        && (i == 0 || i + 1 != self.count || !segment.pad_shape(self.body))
                    {
                        return None;
                    }
                    at += 4;
                    self.phase = Phase::Data(i);
                }
                Phase::Data(i) => {
                    let segment = self.segments[i];
                    let end = segment.offset + segment.bytes;
                    let stop = (end - base).min(BLOCK);
                    for b in &block[at..stop] {
                        if segment.address == 0 && *b != 0 {
                            return None;
                        }
                        self.checksum ^= *b;
                    }
                    at = stop;
                    if base + at == end {
                        self.segments[i].zero_pad = segment.address == 0;
                        if i + 1 < self.count {
                            self.phase = Phase::Header(i + 1);
                        } else {
                            let after = (end + 1).next_multiple_of(16);
                            if (after + 32).next_multiple_of(PAGE) != self.body {
                                return None;
                            }
                            self.phase = Phase::Checksum(after);
                        }
                    }
                }
                Phase::Checksum(after) => {
                    // The checksum and the end of each block align to 16 bytes.
                    if self.segments[self.count - 1].zero_pad
                        && block[at..after - base - 1].iter().any(|&b| b != 0)
                    {
                        return None;
                    }
                    at = after - base;
                    if block[at - 1] != self.checksum {
                        return None;
                    }
                    self.sha.push(&block[..at])?;
                    hashed = at;
                    self.phase = Phase::Digest(0, self.sha.snapshot()?);
                }
                Phase::Digest(done, expected) => {
                    let take = (32 - done).min(BLOCK - at);
                    if block[at..at + take] != expected[done..done + take] {
                        return None;
                    }
                    at += take;
                    self.phase = if done + take == 32 {
                        Phase::Padding
                    } else {
                        Phase::Digest(done + take, expected)
                    };
                }
                Phase::Padding => {
                    if block[at..].iter().any(|&v| v != 0xff) {
                        return None;
                    }
                    break;
                }
                Phase::Verified | Phase::Failed => return None,
            }
        }
        self.sha.push(&block[hashed..])
    }
}

impl<S: TrustedSdk> Verifier for SignedStream<S> {
    fn feed(&mut self, index: usize, block: &[u8; BLOCK]) -> bool {
        let ok = if index != self.next || matches!(self.phase, Phase::Failed | Phase::Verified) {
            false
        } else if index < self.body / BLOCK {
            self.parse(block).is_some()
        } else if matches!(self.phase, Phase::Padding) {
            self.phase = Phase::Failed;
            let Some(digest) = self.sha.snapshot() else {
                return false;
            };
            if self.sdk.verify_pinned_v2(&digest, block) != Some(digest)
                || self.sha.push(block).is_none()
            {
                return false;
            }
            self.phase = Phase::Verified;
            true
        } else {
            false
        };
        if ok {
            self.next += 1;
        } else {
            self.phase = Phase::Failed;
        }
        ok
    }
    fn authenticate_upload(mut self, p: &Proposal, pass: Pass) -> Option<Authenticated> {
        if self.verified_hash()? != p.candidate.sha256 || p.bytes != self.body + BLOCK {
            return None;
        }
        self.sdk.bind_upload(p, pass);
        self.authenticate(p.session, p.working)
    }
    fn authenticate(self, session: Session, working: Slot) -> Option<Authenticated> {
        if !matches!(self.phase, Phase::Verified) {
            return None;
        }
        self.sdk.evidence(
            session,
            working,
            self.body + BLOCK,
            &self.prefix,
            &self.segments[..self.count],
        )
    }
}
