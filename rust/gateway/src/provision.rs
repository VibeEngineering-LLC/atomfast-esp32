//! Format of private provisioning data. No credentials in diagnostics.
#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub enum Mode {
    Fresh,
    #[cfg(not(feature = "f1-local"))]
    FreshBound,
    Resume,
}
pub fn mode(s: &str) -> Option<Mode> {
    match s {
        "fresh-v1" => Some(Mode::Fresh),
        #[cfg(not(feature = "f1-local"))]
        "fresh-pg-v1" => Some(Mode::FreshBound),
        "resume-v1" => Some(Mode::Resume),
        _ => None,
    }
}
/// Pre-provisioned target, only for the dedicated installer on blank media.
/// No grant, session, instance or medium can be supplied by this record.
#[cfg(not(feature = "f1-local"))]
pub fn bind_fresh(mut v: crate::volume::Volume, bytes: &[u8]) -> Option<crate::volume::Volume> {
    if v.binding.target != [0; 24]
        || v.binding.database_generation != 0
        || v.binding.revision != 1
        || bytes.len() != 44
        || !bytes.starts_with(b"AFB\x01")
    {
        return None;
    }
    let target = bytes[4..28].try_into().ok()?;
    let generation = u64::from_le_bytes(bytes[28..36].try_into().ok()?);
    let revision = u64::from_le_bytes(bytes[36..44].try_into().ok()?);
    if target == [0; 24] || generation == 0 || revision == 0 {
        return None;
    }
    v.binding.target = target;
    v.binding.database_generation = generation;
    v.binding.revision = revision;
    Some(v)
}
fn token(s: &[u8]) -> bool {
    (20..=63).contains(&s.len())
        && s.iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}
/// Check a canonical Basic value for the installation user, including the
/// password alphabet and padding. No allocation and no password returned.
pub fn valid(name: &str, pass: &str, basic: &str) -> bool {
    let Some(suffix) = name.strip_prefix("AtomFast-") else {
        return false;
    };
    if suffix.len() != 8
        || !suffix.bytes().all(|b| b.is_ascii_hexdigit())
        || !token(pass.as_bytes())
    {
        return false;
    }
    let Some(tail) = basic.strip_prefix("YWRtaW46") else {
        return false;
    };
    if tail.len() % 4 != 0 || tail.len() > 84 {
        return false;
    }
    let text = tail.trim_end_matches('=');
    let padding = tail.len() - text.len();
    if padding > 2 {
        return false;
    }
    let mut decoded = [0u8; 63];
    let (mut acc, mut bits, mut n) = (0u16, 0, 0);
    for c in text.bytes() {
        let value = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => 26 + c - b'a',
            b'0'..=b'9' => 52 + c - b'0',
            b'+' => 62,
            b'/' => 63,
            _ => return false,
        };
        acc = (acc << 6) | u16::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            decoded[n] = (acc >> bits) as u8;
            n += 1;
            acc &= (1 << bits) - 1
        }
    }
    bits == 2 * padding && acc == 0 && token(&decoded[..n]) && decoded[..n] != *pass.as_bytes()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_intent() {
        #[cfg(feature = "f1-local")]
        assert!(mode("fresh-pg-v1").is_none());
        assert_eq!(mode("fresh-v1"), Some(Mode::Fresh));
        assert_eq!(mode("resume-v1"), Some(Mode::Resume));
        for s in ["", "Fresh-v1", "fresh-v1 ", "resume", "fresh-v2"] {
            assert!(mode(s).is_none())
        }
    }
    #[test]
    #[cfg(not(feature = "f1-local"))]
    fn bound_install_requires_explicit_target_and_fresh_medium() {
        assert_eq!(mode("fresh-pg-v1"), Some(Mode::FreshBound));
        let v = crate::volume::Volume {
            accounting_area: Some([21; 24]),
            board: [1; 6],
            instance: [2; 24],
            binding: crate::afm_store::status::Binding {
                target: [0; 24],
                database_generation: 0,
                revision: 1,
                medium: [3; 16],
            },
        };
        let mut data = [0; 44];
        data[..4].copy_from_slice(b"AFB\x01");
        data[4..28].fill(7);
        data[28] = 9;
        data[36] = 8;
        let bound = bind_fresh(v, &data).unwrap();
        assert_eq!(bound.instance, v.instance);
        assert_eq!(bound.binding.medium, v.binding.medium);
        assert_eq!(bound.binding.target, [7; 24]);
        assert_eq!(bound.binding.database_generation, 9);
        assert_eq!(bound.binding.revision, 8);
        assert!(bind_fresh(bound, &data).is_none());
        assert!(bind_fresh(v, &data[..43]).is_none());
        for r in [0..4, 4..28, 28..36, 36..44] {
            let mut bad = data;
            bad[r].fill(0);
            assert!(bind_fresh(v, &bad).is_none());
        }
    }
    #[test]
    fn synthetic_access() {
        let name = "AtomFast-1234abcd";
        let pass = "01234567890123456789";
        let basic = "YWRtaW46YWJjZGVmZ2hpamtsbW5vcHFyc3Q=";
        assert!(valid(name, pass, basic));
        assert!(!valid(name, "abcdefghijklmnopqrst", basic));
        assert!(!valid(name, "short", basic));
        assert!(!valid(name, pass, "YWRtaW46YWJjZGVmZ2hpamtsbW5vcHFyc3R="));
        assert!(!valid(name, pass, &basic[..basic.len() - 1]));
        assert!(!valid(name, pass, "YWRtaW46"));
        assert!(!valid("AtomFast-", pass, basic));
    }
}
