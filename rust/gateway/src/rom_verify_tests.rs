use super::*;

#[test]
fn full_status_and_all_digest_bytes_required() {
    let hash = [0x23; 32];
    assert_eq!(result(0x3a5a5aa5, &hash, hash), Some(hash));
    for bad in [0, 1, 0x7533885e, 0x3a5a5aa4, u32::MAX] {
        assert_eq!(result(bad, &hash, hash), None);
    }
    for i in 0..32 {
        let mut out = hash;
        out[i] = !hash[i];
        assert_eq!(result(0x3a5a5aa5, &hash, out), None);
    }
}

#[test]
fn whole_aligned_region_must_fit_internal_dram() {
    assert!(internal(0x3fc88000, 4096));
    assert!(internal(0x3fcff000, 4096));
    for start in [
        0x3fc87ffc,
        0x3fc88001,
        0x3fc88002,
        0x3fcff004,
        0x3fd00000,
        usize::MAX - 3,
    ] {
        assert!(!internal(start, 4096));
    }
}

struct Fixture;
impl BootPin for Fixture {
    const DIGEST: [u8; 32] = [0x47; 32];
}
struct Missing;
impl Evidence for Missing {
    fn collect(self, _: Candidate<'_>) -> Option<Authenticated> {
        panic!("evidence without a verified signature")
    }
}

#[test]
fn no_rom_no_evidence() {
    let mut sdk = RomSdk::<Fixture, _>::new(Missing);
    assert_eq!(sdk.verify_pinned_v2(&[0; 32], &[0; BLOCK]), None);
    assert!(sdk
        .evidence(
            Session {
                boot: 1,
                client: 2,
                operation: 3
            },
            Slot::Zero,
            69632,
            &[0; 544],
            &[]
        )
        .is_none());
}

#[test]
fn blank_and_measurement_pins_rejected() {
    assert!(!usable(&[0; 32]));
    assert!(!usable(&[255; 32]));
    let mut measurement = [0; 32];
    let m = b"NO M1 RELEASE KEY - SIZE ONLY";
    measurement[..m.len()].copy_from_slice(m);
    assert!(!usable(&measurement));
    assert!(usable(&Fixture::DIGEST));
}
