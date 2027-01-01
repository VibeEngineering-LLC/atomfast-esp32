//! Bounded WPA2 passphrases and nonempty SSIDs for the ESP-IDF boundary.
//! Never format, serialize or log credentials.
pub struct Credentials<'a> {
    ssid: &'a [u8],
    pass: &'a [u8],
}
impl<'a> Credentials<'a> {
    pub fn new(ssid: &'a [u8], pass: &'a [u8]) -> Option<Self> {
        if !(1..=32).contains(&ssid.len())
            || ssid.contains(&0)
            || !(8..=63).contains(&pass.len())
            || !pass.iter().all(|b| (32..=126).contains(b))
        {
            return None;
        }
        Some(Self { ssid, pass })
    }
    pub(crate) fn copy_to(&self, ssid: &mut [u8; 32], password: &mut [u8; 64]) -> u8 {
        ssid.fill(0);
        password.fill(0);
        ssid[..self.ssid.len()].copy_from_slice(self.ssid);
        password[..self.pass.len()].copy_from_slice(self.pass);
        self.ssid.len() as u8
    }
    pub fn ssid(&self) -> &[u8] {
        self.ssid
    }
    pub fn passphrase_len(&self) -> usize {
        self.pass.len()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounds() {
        for bad in [&b""[..], b"x\0y", &[1; 33]] {
            assert!(Credentials::new(bad, &[b'x'; 8]).is_none())
        }
        for bad in [&b""[..], &[b'x'; 7], &[b'x'; 64], &[0; 8]] {
            assert!(Credentials::new(b"ssid", bad).is_none())
        }
        let mut name = [1; 32];
        let mut pass = [1; 64];
        assert_eq!(
            Credentials::new(&[b'a'; 32], &[b'z'; 63])
                .unwrap()
                .copy_to(&mut name, &mut pass),
            32
        );
        assert_eq!(name, [b'a'; 32]);
        assert_eq!(pass[63], 0);
        assert_eq!(
            Credentials::new(b"a", &[b'z'; 8])
                .unwrap()
                .copy_to(&mut name, &mut pass),
            1
        );
        assert_eq!(name[1..], [0; 31]);
        assert_eq!(pass[8..], [0; 56]);
    }
}

/// Station only. An explicitly open upstream network must never weaken
/// the device's own WPA2 setup access point.
pub struct Station<'a>(Credentials<'a>);
impl<'a> Station<'a> {
    #[cfg(target_os = "espidf")]
    pub(crate) fn duplicate(&self) -> Self {
        Self(Credentials {
            ssid: self.0.ssid,
            pass: self.0.pass,
        })
    }

    pub fn new(ssid: &'a [u8], pass: &'a [u8]) -> Option<Self> {
        if !ssid.is_empty()
            && ssid.len() <= 32
            && !ssid.contains(&0)
            && (pass.is_empty() || (pass.len() == 64 && pass.iter().all(u8::is_ascii_hexdigit)))
        {
            return Some(Self(Credentials { ssid, pass }));
        }
        Credentials::new(ssid, pass).map(Self)
    }
    pub fn ssid(&self) -> &[u8] {
        self.0.ssid()
    }
    pub fn passphrase_len(&self) -> usize {
        self.0.passphrase_len()
    }
    pub(crate) fn copy_to(&self, ssid: &mut [u8; 32], password: &mut [u8; 64]) -> u8 {
        self.0.copy_to(ssid, password)
    }
}
