//! Build inputs from the verified installation manifest. No private keys.
pub const WORK: [u8; 32] = parse(env!("AF_F1_WORK_PIN"));
pub const INSTALL: [u8; 32] = parse(env!("AF_F1_INSTALL_PIN"));

const fn equal(a: &[u8; 32], prefix: &[u8]) -> bool {
    let mut i = 0;
    while i < prefix.len() {
        if a[i] != prefix[i] {
            return false;
        }
        i += 1;
    }
    true
}

const _: () = assert!(
    !equal(&WORK, &INSTALL),
    "F1 requires distinct trust anchors"
);

pub const fn parse(hex: &str) -> [u8; 32] {
    const fn digit(c: u8) -> u8 {
        match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'f' => c - b'a' + 10,
            b'A'..=b'F' => c - b'A' + 10,
            _ => panic!("expected a hexadecimal F1 digest"),
        }
    }
    let bytes = hex.as_bytes();
    assert!(bytes.len() == 64, "expected exactly 64 F1 digest digits");
    let mut out = [0; 32];
    let mut i = 0;
    while i < 32 {
        out[i] = digit(bytes[2 * i]) << 4 | digit(bytes[2 * i + 1]);
        i += 1;
    }
    assert!(
        !equal(&out, &[0; 32])
            && !equal(&out, &[255; 32])
            && !equal(&out, b"NO M1 RELEASE KEY - SIZE ONLY"),
        "invalid F1 digest placeholder"
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_placeholders_and_bad_encoding() {
        for raw in [
            "00".repeat(32),
            "ff".repeat(32),
            "ab".repeat(31),
            "AB".repeat(33),
            "GG".repeat(32),
            "4e4f204d312052454c45415345204b4559202d2053495a45204f4e4c59000000".into(),
        ] {
            assert!(std::panic::catch_unwind(|| parse(&raw)).is_err());
        }
        assert_eq!(parse(&"aB".repeat(32)), [0xab; 32]);
        assert_ne!(WORK, INSTALL);
    }
}
