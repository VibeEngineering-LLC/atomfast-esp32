//! One occupied AFM1-R1 slot, kind 1 (storage.md, af08-capacity.md,
//! af08-transfer.md). The volume reader checks the schema marker and page
//! CRC first. The catalog owner must resolve the local index and verify the
//! source, configuration and any clock evidence before using the record.

use crate::ledger::Reading;

pub const SLOT_SIZE: usize = 192;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Timestamp {
    Unknown,
    Rtc(i64),
    Ntp(i64),
    Browser(i64),
    Derived(i64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Metadata {
    pub instance: [u8; 24],
    /// Local catalog index, never the low bits of dictionary_revision.
    pub dictionary_index: u32,
    pub stream: u32,
    pub version: u32,
    pub seq: u64,
    pub registration_order: u64,
    pub boot: u64,
    pub timestamp: Timestamp,
    pub config_revision: u64,
    pub valid: bool,
    /// Persistent session assigned by the writer, independent of BLE tokens.
    pub session: u64,
    pub source_id: u64,
    pub interval_us: u64,
    pub sample_flags: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RawSlot {
    pub meta: Metadata,
    pub mono_us: u64,
    pub raw: [u8; 13],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Length,
    Kind,
    Padding,
    Dictionary,
    Version,
    Timestamp,
    Validity,
    ReadingMismatch,
}

impl Metadata {
    fn check(&self) -> Result<(), Error> {
        if self.dictionary_index == 0 {
            return Err(Error::Dictionary);
        }
        if self.version == 0 {
            return Err(Error::Version);
        }
        Ok(())
    }
}

impl RawSlot {
    /// Re-decode an archived notification without constructing a live session.
    pub fn sample(&self) -> Option<crate::decoder::Sample> {
        if !self.meta.valid {
            return None;
        }
        crate::decoder::decode_body(self.raw).ok()
    }
    /// Bind the exact payload and ingress time to an already accepted reading.
    /// The caller verifies the mapping of BLE tokens to persistent identifiers.
    pub fn from_reading(meta: Metadata, reading: &Reading) -> Self {
        Self {
            meta,
            mono_us: reading.at_us,
            raw: reading.value.raw,
        }
    }

    pub fn verify_reading(&self, reading: &Reading) -> Result<(), Error> {
        if self.mono_us != reading.at_us || self.raw != reading.value.raw {
            return Err(Error::ReadingMismatch);
        }
        Ok(())
    }

    pub fn encode(&self, reading: &Reading) -> Result<[u8; SLOT_SIZE], Error> {
        self.meta.check()?;
        self.verify_reading(reading)?;
        let m = &self.meta;
        let mut b = [0; SLOT_SIZE];
        b[..24].copy_from_slice(&m.instance);
        b[24] = 1;
        b[28..32].copy_from_slice(&m.dictionary_index.to_le_bytes());
        b[32..36].copy_from_slice(&m.stream.to_le_bytes());
        b[36..40].copy_from_slice(&m.version.to_le_bytes());
        b[40..48].copy_from_slice(&m.seq.to_le_bytes());
        b[48..56].copy_from_slice(&m.registration_order.to_le_bytes());
        b[56..64].copy_from_slice(&m.boot.to_le_bytes());
        b[64..72].copy_from_slice(&reading.at_us.to_le_bytes());
        let (quality, utc) = match m.timestamp {
            Timestamp::Unknown => (0, 0),
            Timestamp::Rtc(t) => (1, t),
            Timestamp::Ntp(t) => (2, t),
            Timestamp::Browser(t) => (3, t),
            Timestamp::Derived(t) => (4, t),
        };
        b[72..80].copy_from_slice(&utc.to_le_bytes());
        b[80..88].copy_from_slice(&m.config_revision.to_le_bytes());
        b[88] = u8::from(quality != 0);
        b[92] = quality;
        b[93] = u8::from(m.valid);
        b[94..96].copy_from_slice(&64u16.to_le_bytes());
        b[96..109].copy_from_slice(&self.raw);
        b[112..120].copy_from_slice(&m.session.to_le_bytes());
        b[120..128].copy_from_slice(&m.source_id.to_le_bytes());
        b[128..136].copy_from_slice(&m.interval_us.to_le_bytes());
        b[136..144].copy_from_slice(&m.sample_flags.to_le_bytes());
        Ok(b)
    }
}

/// Structural validation only. A stored payload is not a fresh BLE event.
pub fn decode(bytes: &[u8]) -> Result<RawSlot, Error> {
    let b: &[u8; SLOT_SIZE] = bytes.try_into().map_err(|_| Error::Length)?;
    if b[24] != 1 {
        return Err(Error::Kind);
    }
    if b[25..28] != [0; 3] || b[109..112] != [0; 3] || b[144..] != [0; 48] {
        return Err(Error::Padding);
    }
    if b[94..96] != 64u16.to_le_bytes() {
        return Err(Error::Length);
    }
    if b[93] > 1 {
        return Err(Error::Validity);
    }
    // All offsets below are fixed and bounded by SLOT_SIZE.
    let word = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    let wide = |i: usize| {
        u64::from_le_bytes([
            b[i],
            b[i + 1],
            b[i + 2],
            b[i + 3],
            b[i + 4],
            b[i + 5],
            b[i + 6],
            b[i + 7],
        ])
    };
    let utc = wide(72) as i64;
    let timestamp = match (word(88), b[92]) {
        (0, 0) if utc == 0 => Timestamp::Unknown,
        (1, 1) => Timestamp::Rtc(utc),
        (1, 2) => Timestamp::Ntp(utc),
        (1, 3) => Timestamp::Browser(utc),
        (1, 4) => Timestamp::Derived(utc),
        _ => return Err(Error::Timestamp),
    };
    let meta = Metadata {
        instance: bytes[..24].try_into().map_err(|_| Error::Length)?,
        dictionary_index: word(28),
        stream: word(32),
        version: word(36),
        seq: wide(40),
        registration_order: wide(48),
        boot: wide(56),
        timestamp,
        config_revision: wide(80),
        valid: b[93] == 1,
        session: wide(112),
        source_id: wide(120),
        interval_us: wide(128),
        sample_flags: wide(136),
    };
    meta.check()?;
    Ok(RawSlot {
        meta,
        mono_us: wide(64),
        raw: b[96..109].try_into().map_err(|_| Error::Length)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decoder::{Sample, Session};

    fn example() -> (RawSlot, Reading) {
        let reading = Reading {
            session: Session {
                device: 5,
                selection: 6,
                connection: 7,
            },
            at_us: 2_000_000,
            value: Sample {
                raw: [0, 0, 0, 128, 63, 0, 0, 0, 63, 8, 0, 80, 254],
                flags: 0,
                dose_msv: 1.0,
                rate_usvh: 0.5,
                pulses_2s: 8,
                cps: 4.0,
                battery_pct: Some(80),
                temp_c: -2,
            },
        };
        let mut instance = [0; 24];
        instance[23] = 1;
        let meta = Metadata {
            instance,
            dictionary_index: 0x04030201,
            stream: 3,
            version: 1,
            seq: 41,
            registration_order: 1,
            boot: 7,
            timestamp: Timestamp::Unknown,
            config_revision: 9,
            valid: true,
            session: 1,
            source_id: 1,
            interval_us: 2_000_000,
            sample_flags: 0,
        };
        (RawSlot::from_reading(meta, &reading), reading)
    }

    #[test]
    fn raw_example_and_time_revision() {
        let (mut slot, reading) = example();
        let mut expected = [0; SLOT_SIZE];
        expected[23..32].copy_from_slice(&[1, 1, 0, 0, 0, 1, 2, 3, 4]);
        expected[32] = 3;
        expected[36] = 1;
        expected[40] = 41;
        expected[48] = 1;
        expected[56] = 7;
        expected[64..67].copy_from_slice(&[128, 132, 30]);
        expected[80] = 9;
        expected[93] = 1;
        expected[94] = 64;
        expected[96..109].copy_from_slice(&reading.value.raw);
        expected[112] = 1;
        expected[120] = 1;
        expected[128..131].copy_from_slice(&[128, 132, 30]);
        assert_eq!(slot.encode(&reading), Ok(expected));
        assert_eq!(decode(&expected), Ok(slot));

        slot.meta.version = 2;
        slot.meta.dictionary_index = 2;
        let utc = 1_700_000_002_000_000i64;
        slot.meta.timestamp = Timestamp::Derived(utc);
        expected[28..32].copy_from_slice(&[2, 0, 0, 0]);
        expected[36] = 2;
        expected[72..80].copy_from_slice(&utc.to_le_bytes());
        expected[88] = 1;
        expected[92] = 4;
        assert_eq!(slot.encode(&reading), Ok(expected));
        assert_eq!(decode(&expected), Ok(slot));
    }

    #[test]
    fn epoch_is_present_and_flags_are_independent() {
        let (mut slot, reading) = example();
        slot.meta.valid = false;
        slot.meta.sample_flags = u64::MAX;
        for (quality, time) in [
            (1, Timestamp::Rtc(0)),
            (2, Timestamp::Ntp(i64::MIN)),
            (3, Timestamp::Browser(i64::MAX)),
        ] {
            slot.meta.timestamp = time;
            let b = slot.encode(&reading).unwrap();
            assert_eq!((b[88], b[92], b[93], b[96]), (1, quality, 0, 0));
            assert_eq!(&b[136..144], &[255; 8]);
            assert_eq!(decode(&b), Ok(slot));
        }
    }

    #[test]
    fn reject_noncanonical_or_truncated_slots() {
        let (mut slot, reading) = example();
        let b = slot.encode(&reading).unwrap();
        for n in 0..SLOT_SIZE {
            assert_eq!(decode(&b[..n]), Err(Error::Length));
        }
        assert_eq!(decode(&[0; SLOT_SIZE + 1]), Err(Error::Length));
        for i in (25..28).chain(109..112).chain(144..192) {
            let mut bad = b;
            bad[i] = 1;
            assert_eq!(decode(&bad), Err(Error::Padding));
        }
        for (i, value, err) in [
            (24, 0, Error::Kind),
            (24, 2, Error::Kind),
            (36, 0, Error::Version),
            (72, 1, Error::Timestamp),
            (88, 1, Error::Timestamp),
            (91, 1, Error::Timestamp),
            (92, 2, Error::Timestamp),
            (92, 5, Error::Timestamp),
            (93, 2, Error::Validity),
            (94, 63, Error::Length),
            (95, 1, Error::Length),
        ] {
            let mut bad = b;
            bad[i] = value;
            assert_eq!(decode(&bad), Err(err));
        }
        let mut old = b;
        old[28..32].fill(0);
        assert_eq!(decode(&old), Err(Error::Dictionary));
        slot.meta.dictionary_index = 0;
        assert_eq!(slot.encode(&reading), Err(Error::Dictionary));
    }

    #[test]
    fn structural_success_does_not_confirm_the_reading() {
        let (slot, reading) = example();
        let b = slot.encode(&reading).unwrap();
        for i in (64..72).chain(96..109) {
            let mut changed = b;
            changed[i] ^= 1;
            let other = decode(&changed).unwrap();
            assert_eq!(other.verify_reading(&reading), Err(Error::ReadingMismatch));
            assert_eq!(other.encode(&reading), Err(Error::ReadingMismatch));
        }
    }
}
