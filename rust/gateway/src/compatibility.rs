//! Necessary M1CP and F1CP compatibility checks, not installation authorization.
//! Caller must authenticate both complete images, targets and the descriptor
//! offsets first. Server capabilities and migration checks remain mandatory.
const COMPONENTS: usize = 12;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Header,
    Identity,
    Reserved,
    Versions(usize),
    Layout,
    Loader,
    Rollback(usize),
    Existing(usize),
}

#[derive(Clone, Copy, Debug)]
struct Formats {
    read: u32,
    write: u32,
}

#[derive(Debug)]
pub struct Descriptor {
    build: [u8; 32],
    layout: [u8; 32],
    loader: [u8; 32],
    components: [Formats; COMPONENTS],
}

impl Descriptor {
    pub fn build_id(&self) -> [u8; 32] {
        self.build
    }

    pub fn parse(bytes: &[u8]) -> Result<Self, Error> {
        Self::decode(bytes, false)
    }

    #[cfg(feature = "f1")]
    pub fn parse_f1(bytes: &[u8]) -> Result<Self, Error> {
        Self::decode(bytes, true)
    }

    fn decode(bytes: &[u8], local: bool) -> Result<Self, Error> {
        let b: &[u8; 256] = bytes.try_into().map_err(|_| Error::Header)?;
        let magic = if local {
            b"F1CP\x01\x00\x00\x01"
        } else {
            b"M1CP\x01\x00\x00\x01"
        };
        if &b[..8] != magic
            || b[104..108] != 1u32.to_le_bytes()
            || b[108..112] != 12u32.to_le_bytes()
        {
            return Err(Error::Header);
        }
        if b[208..].iter().any(|&v| v != 0) {
            return Err(Error::Reserved);
        }
        let field = |start: usize| -> Result<[u8; 32], Error> {
            let value = b[start..start + 32]
                .try_into()
                .map_err(|_| Error::Identity)?;
            if value == [0; 32] {
                return Err(Error::Identity);
            }
            Ok(value)
        };
        let mut components = [Formats { read: 0, write: 0 }; COMPONENTS];
        for (i, pair) in b[112..208].chunks_exact(8).enumerate() {
            let read = u32::from_le_bytes([pair[0], pair[1], pair[2], pair[3]]);
            let write = u32::from_le_bytes([pair[4], pair[5], pair[6], pair[7]]);
            if local {
                let expected = match i {
                    3 | 8 | 10 | 11 => 0,
                    6 => 2,
                    _ => 1,
                };
                if read != expected || write != expected {
                    return Err(Error::Versions(i));
                }
            } else if read & !3 != 0 || !matches!(write, 1 | 2) || read & write != write {
                return Err(Error::Versions(i));
            }
            components[i] = Formats { read, write };
        }
        Ok(Self {
            build: field(8)?,
            layout: field(40)?,
            loader: field(72)?,
            components,
        })
    }

    /// A known empty component has mask zero. None means no trustworthy inventory.
    pub fn check_pair(
        &self,
        candidate: &Self,
        observed: &[Option<u32>; COMPONENTS],
    ) -> Result<(), Error> {
        if self.layout != candidate.layout {
            return Err(Error::Layout);
        }
        if self.loader != candidate.loader {
            return Err(Error::Loader);
        }
        for (i, ((w, c), actual)) in self
            .components
            .iter()
            .zip(&candidate.components)
            .zip(observed)
            .enumerate()
        {
            if w.write & !c.read != 0 || c.write & !w.read != 0 {
                return Err(Error::Rollback(i));
            }
            let present = actual.ok_or(Error::Existing(i))?;
            if present & !(w.read & c.read) != 0 {
                return Err(Error::Existing(i));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(build: u8) -> [u8; 256] {
        let mut b = [0; 256];
        b[..8].copy_from_slice(&[77, 49, 67, 80, 1, 0, 0, 1]);
        b[8..40].fill(build);
        b[40..72].fill(41);
        b[72..104].fill(51);
        b[104] = 1;
        b[108] = 12;
        for i in 0..12 {
            let v = if matches!(i, 6 | 10 | 11) { 2 } else { 1 };
            b[112 + 8 * i] = v;
            b[116 + 8 * i] = v;
        }
        b
    }

    #[test]
    fn reject_one_way_compatibility_in_every_component() {
        let w = Descriptor::parse(&fixture(1)).unwrap();
        let existing = core::array::from_fn(|i| Some(w.components[i].write));
        let c = Descriptor::parse(&fixture(2)).unwrap();
        assert_eq!(w.check_pair(&c, &existing), Ok(()));
        for i in 0..12 {
            let mut raw = fixture(2);
            raw[112 + 8 * i] = 3;
            raw[116 + 8 * i] ^= 3;
            let c = Descriptor::parse(&raw).unwrap();
            assert_eq!(w.check_pair(&c, &existing), Err(Error::Rollback(i)));
            assert_eq!(c.check_pair(&w, &existing), Err(Error::Rollback(i)));
            raw[112 + 8 * i] |= 4;
            assert_eq!(Descriptor::parse(&raw).unwrap_err(), Error::Versions(i));
            for mask in [None, Some(4), Some(3)] {
                let mut actual = existing;
                actual[i] = mask;
                assert_eq!(w.check_pair(&w, &actual), Err(Error::Existing(i)));
            }
        }
    }

    #[test]
    fn framing_and_identity() {
        let raw = fixture(1);
        let w = Descriptor::parse(&raw).unwrap();
        for n in 0..256 {
            assert!(Descriptor::parse(&raw[..n]).is_err());
        }
        assert!(Descriptor::parse(&[0; 257]).is_err());
        for offset in (0..8).chain(104..112).chain(208..256) {
            let mut b = raw;
            b[offset] ^= 1;
            assert!(Descriptor::parse(&b).is_err());
        }
        for offset in [8, 40, 72] {
            let mut b = raw;
            b[offset..offset + 32].fill(0);
            assert_eq!(Descriptor::parse(&b).unwrap_err(), Error::Identity);
        }
        for (offset, error) in [(40, Error::Layout), (72, Error::Loader)] {
            let mut b = raw;
            b[offset] ^= 1;
            assert_eq!(
                w.check_pair(&Descriptor::parse(&b).unwrap(), &[Some(0); 12]),
                Err(error)
            );
        }
    }
}
