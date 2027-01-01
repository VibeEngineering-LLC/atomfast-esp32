use atomfast_gateway::{
    signed_stream::{Segment, SignedStream, TrustedSdk},
    update::{upload::*, Image, Slot},
};
use sha2::{Digest, Sha256};

const ID: Session = Session {
    boot: 1,
    client: 2,
    operation: 3,
};
const FORMATS: [u8; 12] = if cfg!(feature = "f1") {
    [1, 1, 1, 0, 1, 1, 2, 1, 0, 1, 0, 0]
} else {
    [1; 12]
};
const BODY: usize = 65536;
const FILE: usize = BODY + BLOCK;
type Hash = [u8; 32];

// Structural fixture. The SDK double models separate signature and target decisions.
struct Probe {
    expected: Hash,
    pin: Hash,
    fail: bool,
}
impl TrustedSdk for Probe {
    fn verify_pinned_v2(&mut self, digest: &Hash, sector: &[u8; BLOCK]) -> Option<Hash> {
        if self.fail || sector[812] != 42 {
            return None;
        }
        assert_eq!(digest, &self.expected);
        let mut verified = self.expected;
        verified[0] ^= sector[813];
        Some(verified)
    }
    fn evidence(
        self,
        id: Session,
        slot: Slot,
        bytes: usize,
        prefix: &[u8; 544],
        segments: &[Segment],
    ) -> Option<Authenticated> {
        if id != ID
            || slot != Slot::One
            || bytes != FILE
            || prefix[15] != 1
            || segments[0].address != 0x3c000020
        {
            return None;
        }
        assert_eq!(segments.len(), 2);
        assert_eq!(segments[1].offset, 4100);
        let mut w = *prefix;
        w[296] = 1;
        Some(Authenticated {
            pinned_sha256: self.pin,
            working: Image {
                slot,
                sha256: [7; 32],
            },
            working_bytes: bytes,
            working_prefix: w,
            observed: FORMATS.map(|mask| Some(mask.into())),
            database: Some(!cfg!(feature = "f1")),
            service: Some(!cfg!(feature = "f1")),
            modes: Some(true),
            rollback: Some(true),
        })
    }
}
fn fixture(end: usize) -> Vec<u8> {
    let mut b = vec![0; FILE];
    b[0] = 0xe9;
    b[1] = 2;
    b[12] = 9;
    b[15] = 1;
    b[23] = 1;
    b[24..28].copy_from_slice(&0x3c000020u32.to_le_bytes());
    // Ordinary payload, not a zero-address secure-padding segment.
    b[4092..4096].copy_from_slice(&0x40374000u32.to_le_bytes());
    // Split second segment header across blocks.
    b[28..32].copy_from_slice(&4060u32.to_le_bytes());
    b[32..36].copy_from_slice(&0xabcd5432u32.to_le_bytes());
    b[80..92].copy_from_slice(PROFILE.as_bytes());
    b[288..296].copy_from_slice(b"M1CP\x01\0\0\x01");
    if cfg!(feature = "f1") {
        b[288] = b'F';
    }
    b[296..392].fill(2);
    b[392] = 1;
    b[396] = 12;
    for i in 0..12 {
        b[400 + i * 8] = FORMATS[i];
        b[404 + i * 8] = FORMATS[i];
    }
    b[4096..4100].copy_from_slice(&((end - 4100) as u32).to_le_bytes());
    b[4100..end].fill(17);
    let checksum = (end + 16) / 16 * 16 - 1;
    b[checksum] = b[32..4092]
        .iter()
        .chain(&b[4100..end])
        .fold(0xef, |x, y| x ^ y);
    let sha = Sha256::digest(&b[..=checksum]);
    b[checksum + 1..checksum + 33].copy_from_slice(&sha);
    b[checksum + 33..BODY].fill(255);
    b[BODY + 812] = 42;
    b
}
fn probe(b: &[u8]) -> Probe {
    Probe {
        expected: Sha256::digest(&b[..BODY]).into(),
        pin: Sha256::digest(b).into(),
        fail: false,
    }
}
fn first(b: &[u8], sdk: Probe) -> Result<(), Error> {
    let mut table = [[0; 32]; 33];
    let mut pass = First::new(
        ID,
        Slot::One,
        b.len(),
        &mut table,
        SignedStream::new(b.len(), sdk).unwrap(),
    )?;
    for (n, chunk) in b.chunks_exact(BLOCK).enumerate() {
        pass.accept(ID, n, chunk)?;
    }
    pass.finish().map(|_| ())
}
#[test]
fn crossing_blocks_and_exact_body_boundary() {
    for end in [4100, 8192 - 20, 8192 - 4, BODY - 36] {
        let b = fixture(end);
        assert_eq!(first(&b, probe(&b)), Ok(()));
    }
}
#[test]
fn reject_malformed_even_when_sdk_double_accepts_digest() {
    let b = fixture(4104);
    for offset in [
        0,
        1,
        12,
        13,
        23,
        28,
        31,
        4096,
        4099,
        4100,
        4111,
        4112,
        4143,
        4144,
        BODY - 1,
    ] {
        let mut bad = b.clone();
        bad[offset] ^= 1;
        assert_eq!(
            first(&bad, probe(&bad)),
            Err(Error::Verification),
            "offset {offset}"
        );
    }
    let mut bad = b.clone();
    bad[4111] ^= 1;
    let hash = Sha256::digest(&bad[..4112]);
    bad[4112..4144].copy_from_slice(&hash);
    assert_eq!(first(&bad, probe(&bad)), Err(Error::Verification));
    let mut long = b.clone();
    long.splice(BODY..BODY, vec![255; BODY]);
    let mut s = SignedStream::new(long.len(), probe(&long)).unwrap();
    assert!(long
        .chunks_exact(BLOCK)
        .take(32)
        .enumerate()
        .any(|(n, c)| !s.feed(n, c.try_into().unwrap())));
}
#[test]
fn signature_verified_digest_target_and_revision_are_mandatory() {
    let b = fixture(4104);
    let mut sdk = probe(&b);
    sdk.fail = true;
    assert_eq!(first(&b, sdk), Err(Error::Verification));
    for offset in [BODY + 812, BODY + 813, 15, 24] {
        let mut bad = b.clone();
        bad[offset] ^= 1;
        let hash = Sha256::digest(&bad[..4112]);
        bad[4112..4144].copy_from_slice(&hash);
        assert_eq!(first(&bad, probe(&bad)), Err(Error::Verification));
    }
}
#[test]
fn sequence_failure_is_terminal_and_length_is_bounded() {
    let b = fixture(4104);
    for size in [
        0,
        BLOCK,
        FILE - 1,
        FILE + 1,
        MAX_BLOCKS * BLOCK + BODY,
        usize::MAX,
    ] {
        assert!(SignedStream::new(size, probe(&b)).is_none());
    }
    assert!(SignedStream::new(MAX_BLOCKS * BLOCK, probe(&b)).is_some());
    for stop in [0, 1, 16, 17] {
        let mut s = SignedStream::new(FILE, probe(&b)).unwrap();
        for (n, c) in b.chunks_exact(BLOCK).take(stop).enumerate() {
            assert!(s.feed(n, c.try_into().unwrap()));
        }
        let block = b[..BLOCK].try_into().unwrap();
        assert!(!s.feed(if stop == 0 { 1 } else { 0 }, block));
        assert!(!s.feed(stop, block));
        assert!(s.authenticate(ID, Slot::One).is_none());
    }
    let mut s = SignedStream::new(FILE, probe(&b)).unwrap();
    for (n, c) in b.chunks_exact(BLOCK).take(16).enumerate() {
        assert!(s.feed(n, c.try_into().unwrap()));
    }
    assert!(s.authenticate(ID, Slot::One).is_none());
    println!(
        "stream with probe {} probe {}",
        size_of::<SignedStream<Probe>>(),
        size_of::<Probe>()
    );
}

#[test]
fn reject_overflowing_load_range_before_sdk() {
    let mut b = fixture(4104);
    b[4092..4096].copy_from_slice(&0xfffffffcu32.to_le_bytes());
    let hash = Sha256::digest(&b[..4112]);
    b[4112..4144].copy_from_slice(&hash);
    assert_eq!(first(&b, probe(&b)), Err(Error::Verification));
}

#[test]
fn interrupted_sdk_call_does_not_grant_authentication() {
    let b = fixture(4104);
    let mut sdk = probe(&b);
    sdk.expected[0] ^= 1; // trigger the probe's digest assertion
    let mut s = SignedStream::new(FILE, sdk).unwrap();
    for (n, c) in b.chunks_exact(BLOCK).take(16).enumerate() {
        assert!(s.feed(n, c.try_into().unwrap()));
    }
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        s.feed(16, b[BODY..].try_into().unwrap())
    }))
    .is_err());
    assert!(s.authenticate(ID, Slot::One).is_none());
}
#[test]
fn secure_pad_v2_checks_all_payload_bytes_before_the_sdk() {
    let end = BODY - 48;
    let mut b = fixture(end);
    b[4092..4096].fill(0);
    b[4100..end].fill(0);
    let seal = |b: &mut [u8]| {
        b[BODY - 33] = b[32..4092].iter().chain(&b[4100..end]).fold(0xef, |x, y| x ^ y);
        let sha = Sha256::digest(&b[..BODY - 32]);
        b[BODY - 32..BODY].copy_from_slice(&sha);
    };
    seal(&mut b);
    assert_eq!(first(&b, probe(&b)), Ok(()));
    for offset in [4100, 8191, 8192, 32768, end - 1] {
        let mut bad = b.clone();
        bad[offset] = 1;
        seal(&mut bad);
        assert_eq!(first(&bad, probe(&bad)), Err(Error::Verification), "{offset}");
    }
    // A shorter segment is not the unique secure-pad-v2 length. Rehash it too.
    b[4096..4100].copy_from_slice(&((end - 4104) as u32).to_le_bytes());
    seal(&mut b);
    assert_eq!(first(&b, probe(&b)), Err(Error::Verification));
}
