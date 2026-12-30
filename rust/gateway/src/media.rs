//! S1 flash I/O. The ledger owns allocation, generation selection, recovery and
//! root publication. It must issue writes only to unreferenced destinations and
//! reconcile any failed write before retrying. Use one Media per physical chip.
use core::convert::TryFrom;

pub const PAGE: usize = 4096;
const SECTOR: u32 = PAGE as u32;
pub const CHIP_BYTES: u32 = 32 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bank {
    A,
    B,
}

impl Bank {
    pub const fn other(self) -> Self {
        match self {
            Self::A => Self::B,
            Self::B => Self::A,
        }
    }
}

/// Expected descriptor for an SDK partition of type 0x40. Offsets in Flash
/// calls are relative to this descriptor, including above 0x01000000.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Partition {
    pub label: &'static str,
    pub subtype: u8,
    pub base: u32,
    pub bytes: u32,
}

const fn part(label: &'static str, subtype: u8, start: u32, pages: u32) -> Partition {
    Partition {
        label,
        subtype,
        base: start * SECTOR,
        bytes: pages * SECTOR,
    }
}

const EM_A: Partition = part("em_a", 11, 40, 12);
const EM_B: Partition = part("em_b", 12, 52, 12);
const MEAS: Partition = part("meas", 15, 2624, 256);
const EVENTS: Partition = part("events", 16, 2880, 128);
const AFM: Partition = part("afm1", 17, 3008, 5184);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Region {
    Config(Bank),
    Selector,
    Spare,
    EmergencyData(Bank),
    EmergencyDescriptor(Bank),
    Transaction(Bank),
    Measurements,
    MeasurementStatus,
    MeasurementIndex,
    MeasurementSpare,
    Events,
    EventStatus,
    EventSpare,
    Afm1,
    Protected,
}

impl Region {
    // docs/af08-capacity.md S1, docs/08.md §§52,54. No raw access to
    // boot, SDK, update journal, image slots or another region's reserve.
    const fn layout(self) -> (Partition, u32, u32) {
        use Region::*;
        match self {
            Config(Bank::A) => (part("cfg_a", 6, 19, 7), 0, 7),
            Config(Bank::B) => (part("cfg_b", 7, 26, 7), 0, 7),
            Selector => (part("sel", 8, 33, 2), 0, 2),
            Spare => (part("spare", 10, 38, 2), 0, 2),
            EmergencyData(b) | EmergencyDescriptor(b) | Transaction(b) => {
                let p = match b {
                    Bank::A => EM_A,
                    Bank::B => EM_B,
                };
                match self {
                    EmergencyData(_) => (p, 0, 10),
                    Transaction(_) => (p, 10, 1),
                    _ => (p, 11, 1),
                }
            }
            Measurements => (MEAS, 0, 248),
            MeasurementStatus => (MEAS, 248, 4),
            MeasurementIndex => (MEAS, 252, 2),
            MeasurementSpare => (MEAS, 254, 2),
            Events => (EVENTS, 0, 122),
            EventStatus => (EVENTS, 122, 4),
            EventSpare => (EVENTS, 126, 2),
            Afm1 => (AFM, 0, 4665),
            Protected => (AFM, 4665, 519),
        }
    }

    pub const fn bytes(self) -> u32 {
        self.layout().2 * SECTOR
    }

    fn range(self, offset: u32, len: usize) -> Option<(Partition, u32)> {
        let (p, first, _) = self.layout();
        let n = u32::try_from(len).ok()?;
        if n == 0 || offset.checked_add(n)? > self.bytes() {
            return None;
        }
        let start = first.checked_mul(SECTOR)?.checked_add(offset)?;
        let end = start.checked_add(n)?;
        if end > p.bytes || p.base.checked_add(end)? > CHIP_BYTES {
            return None;
        }
        Some((p, start))
    }
}

/// The SDK binding must check the actual chip and S1 table, including type,
/// flags, non-overlap, 4096-byte independent erase and support for programming
/// the final 64 bytes separately. Reject unsupported geometry. Return success
/// only after the full operation is durable. Reads must reflect the medium.
pub trait Flash {
    type Error;
    fn check_s1(&mut self, chip_bytes: u32, expected: Partition) -> Result<(), Self::Error>;
    fn read(&mut self, p: Partition, offset: u32, dst: &mut [u8]) -> Result<(), Self::Error>;
    fn erase_sector(&mut self, p: Partition, offset: u32) -> Result<(), Self::Error>;
    fn program(&mut self, p: Partition, offset: u32, src: &[u8]) -> Result<(), Self::Error>;
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error<E> {
    Bounds,
    Restricted,
    Verify,
    Padding,
    Io(E),
}

pub struct Media<F>(F);

impl<F: Flash> Media<F> {
    pub fn new(mut flash: F) -> Result<Self, Error<F::Error>> {
        use Region::*;
        for region in [
            Config(Bank::A),
            Config(Bank::B),
            Selector,
            Spare,
            EmergencyData(Bank::A),
            EmergencyData(Bank::B),
            Measurements,
            Events,
            Afm1,
        ] {
            flash
                .check_s1(CHIP_BYTES, region.layout().0)
                .map_err(Error::Io)?;
        }
        Ok(Self(flash))
    }

    pub fn read(
        &mut self,
        region: Region,
        offset: u32,
        dst: &mut [u8],
    ) -> Result<(), Error<F::Error>> {
        let (p, start) = region.range(offset, dst.len()).ok_or(Error::Bounds)?;
        self.0.read(p, start, dst).map_err(Error::Io)
    }

    fn verify(
        &mut self,
        p: Partition,
        start: u32,
        expected: Option<&[u8]>,
    ) -> Result<(), Error<F::Error>> {
        let mut buf = [0; 256];
        let size = expected.map_or(PAGE, <[u8]>::len);
        for i in (0..size).step_by(buf.len()) {
            let n = buf.len().min(size - i);
            self.0
                .read(p, start + i as u32, &mut buf[..n])
                .map_err(Error::Io)?;
            let ok = match expected {
                Some(bytes) => buf[..n] == bytes[i..i + n],
                None => buf[..n].iter().all(|&b| b == 0xff),
            };
            if !ok {
                return Err(Error::Verify);
            }
        }
        Ok(())
    }

    fn erase(&mut self, region: Region, page: u32) -> Result<(), Error<F::Error>> {
        let offset = page.checked_mul(SECTOR).ok_or(Error::Bounds)?;
        let (p, start) = region.range(offset, PAGE).ok_or(Error::Bounds)?;
        self.0.erase_sector(p, start).map_err(Error::Io)?;
        self.verify(p, start, None)
    }

    fn program(&mut self, region: Region, offset: u32, src: &[u8]) -> Result<(), Error<F::Error>> {
        let (p, start) = region.range(offset, src.len()).ok_or(Error::Bounds)?;
        self.0.program(p, start, src).map_err(Error::Io)?;
        self.verify(p, start, Some(src))
    }

    /// Erase and stage exactly one unused sector. No bulk erase or partial
    /// write API. The caller retains the old root until all dependencies verify.
    pub fn stage(
        &mut self,
        region: Region,
        page: u32,
        src: &[u8; PAGE],
    ) -> Result<(), Error<F::Error>> {
        use Region::*;
        match region {
            EmergencyData(_) | EmergencyDescriptor(_) | Transaction(_) => {
                return Err(Error::Restricted)
            }
            _ => {}
        }
        self.replace(region, page, src)
    }

    fn replace(
        &mut self,
        region: Region,
        page: u32,
        src: &[u8; PAGE],
    ) -> Result<(), Error<F::Error>> {
        self.erase(region, page)?;
        self.program(region, page * SECTOR, src)
    }

    /// The ledger supplies both slots in one image and binds the returned
    /// bank, generation and full-page hash to the new root.
    pub fn transaction(&mut self, active: Bank, src: &[u8; PAGE]) -> Result<Bank, Error<F::Error>> {
        if src[64 + 632..].iter().any(|&b| b != 0) {
            return Err(Error::Padding);
        }
        let next = active.other();
        self.replace(Region::Transaction(next), 0, src)?;
        Ok(next)
    }

    /// The ledger validates and serializes the description. The supplied
    /// SHA-256 implementation hashes description followed by all ten pages.
    /// Pass the last verified active bank, independently of Transaction.
    pub fn emergency(
        &mut self,
        active: Bank,
        generation: u64,
        description: &[u8; 4032],
        data: &[[u8; PAGE]; 10],
        sha256: impl FnOnce(&[u8; 4032], &[[u8; PAGE]; 10]) -> Result<[u8; 32], F::Error>,
    ) -> Result<Bank, Error<F::Error>> {
        if data[9][4032..].iter().any(|&b| b != 0) {
            return Err(Error::Padding);
        }
        let next = active.other();
        let desc = Region::EmergencyDescriptor(next);
        let mut seal = [0; 64];
        seal[..4].copy_from_slice(b"EMF1");
        seal[4..12].copy_from_slice(&generation.to_le_bytes());
        seal[12..44].copy_from_slice(&sha256(description, data).map_err(Error::Io)?);
        self.erase(desc, 0)?;
        for (i, page) in data.iter().enumerate() {
            self.replace(Region::EmergencyData(next), i as u32, page)?;
        }
        self.program(desc, 0, description)?;
        let mut tail = [0; 64];
        self.read(desc, 4032, &mut tail)?;
        if tail != [0xff; 64] {
            return Err(Error::Verify);
        }
        self.program(desc, 4032, &seal)?;
        self.verify(desc.layout().0, 11 * SECTOR, Some(description))?;
        Ok(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Region::*;

    struct Mock {
        sectors: std::collections::BTreeMap<u32, [u8; PAGE]>,
        current: u32,
        erased: [u32; 11],
        count: usize,
        programs: usize,
        fail_read: bool,
        bad_write: bool,
        bad_erase: bool,
    }

    impl Mock {
        fn empty() -> Self {
            Self {
                sectors: Default::default(),
                current: 0,
                erased: [0; 11],
                count: 0,
                programs: 0,
                fail_read: false,
                bad_write: false,
                bad_erase: false,
            }
        }
    }

    impl Flash for Mock {
        type Error = ();
        fn check_s1(&mut self, bytes: u32, p: Partition) -> Result<(), ()> {
            assert_eq!(bytes, 0x2000000);
            let csv = include_str!("../partitions.csv");
            let mut fields = csv
                .lines()
                .find(|line| line.split(',').next() == Some(p.label))
                .unwrap()
                .split(',')
                .skip(1);
            assert_eq!(fields.next(), Some("0x40"));
            assert_eq!(fields.next().unwrap().parse::<u8>().unwrap(), p.subtype);
            for expected in [p.base, p.bytes] {
                let actual = fields.next().unwrap().strip_prefix("0x").unwrap();
                assert_eq!(u32::from_str_radix(actual, 16).unwrap(), expected);
            }
            Ok(())
        }
        fn read(&mut self, p: Partition, off: u32, dst: &mut [u8]) -> Result<(), ()> {
            if self.fail_read {
                return Err(());
            }
            self.current = p.base + off;
            for (i, byte) in dst.iter_mut().enumerate() {
                let address = self.current + i as u32;
                *byte = self
                    .sectors
                    .get(&(address / SECTOR))
                    .map_or(0, |s| s[(address % SECTOR) as usize]);
            }
            Ok(())
        }
        fn erase_sector(&mut self, p: Partition, off: u32) -> Result<(), ()> {
            assert_eq!(off % SECTOR, 0);
            assert!(off + SECTOR <= p.bytes);
            self.erased[self.count] = (p.base + off) / SECTOR;
            self.count += 1;
            self.sectors.insert(
                (p.base + off) / SECTOR,
                [if self.bad_erase { 0 } else { 0xff }; PAGE],
            );
            Ok(())
        }
        fn program(&mut self, p: Partition, off: u32, src: &[u8]) -> Result<(), ()> {
            assert!(off + src.len() as u32 <= p.bytes);
            self.programs += 1;
            let i = (off % SECTOR) as usize;
            let sector = self.sectors.get_mut(&((p.base + off) / SECTOR)).ok_or(())?;
            for (dst, value) in sector[i..i + src.len()].iter_mut().zip(src) {
                if *dst & value != *value {
                    return Err(());
                }
                *dst &= *value;
            }
            if self.bad_write {
                sector[i] ^= 1;
            }
            Ok(())
        }
    }

    #[test]
    fn s1_boundaries_and_reserved_sectors() {
        let mut m = Media::new(Mock::empty()).unwrap();
        for (region, first, end) in [
            (Config(Bank::A), 19, 26),
            (Config(Bank::B), 26, 33),
            (Selector, 33, 35),
            (Spare, 38, 40),
            (EmergencyData(Bank::A), 40, 50),
            (Transaction(Bank::A), 50, 51),
            (EmergencyDescriptor(Bank::A), 51, 52),
            (EmergencyData(Bank::B), 52, 62),
            (Transaction(Bank::B), 62, 63),
            (EmergencyDescriptor(Bank::B), 63, 64),
            (Measurements, 2624, 2872),
            (MeasurementStatus, 2872, 2876),
            (MeasurementIndex, 2876, 2878),
            (MeasurementSpare, 2878, 2880),
            (Events, 2880, 3002),
            (EventStatus, 3002, 3006),
            (EventSpare, 3006, 3008),
            (Afm1, 3008, 7673),
            (Protected, 7673, 8192),
        ] {
            m.read(region, 0, &mut [0]).unwrap();
            assert_eq!(m.0.current, first * SECTOR);
            let len = (end - first) * SECTOR;
            m.read(region, len - 1, &mut [0]).unwrap();
            assert_eq!(m.0.current, end * SECTOR - 1);
            assert_eq!(m.read(region, len - 1, &mut [0; 2]), Err(Error::Bounds));
            assert_eq!(m.read(region, u32::MAX, &mut [0]), Err(Error::Bounds));
            assert_eq!(m.read(region, 0, &mut []), Err(Error::Bounds));
            assert_eq!(m.erase(region, end - first), Err(Error::Bounds));
            assert_eq!(m.program(region, len - 1, &[1, 2]), Err(Error::Bounds));
            assert!(m.stage(region, u32::MAX, &[1; PAGE]).is_err());
        }
        assert_eq!((m.0.count, m.0.programs), (0, 0));
    }

    #[test]
    fn addresses_keep_bit_24() {
        let mut m = Media::new(Mock::empty()).unwrap();
        for (i, (r, page, absolute)) in [
            (Afm1, 1087, 0x00fff000),
            (Afm1, 1088, 0x01000000),
            (Protected, 518, 0x01fff000),
            (Spare, 1, 0x27000),
        ]
        .into_iter()
        .enumerate()
        {
            m.stage(r, page, &[i as u8; PAGE]).unwrap();
            assert_eq!(m.0.erased[i] * SECTOR, absolute);
            let mut b = [0];
            m.read(r, page * SECTOR, &mut b).unwrap();
            assert_eq!((m.0.current, b[0]), (absolute, i as u8));
        }
        let mut edge = [9; 2];
        m.read(Afm1, 1088 * SECTOR - 1, &mut edge).unwrap();
        assert_eq!(edge, [0, 1]);
    }

    #[test]
    fn no_program_after_failed_erase_or_read() {
        let mut m = Media::new(Mock::empty()).unwrap();
        m.0.fail_read = true;
        assert_eq!(m.stage(Afm1, 0, &[0; PAGE]), Err(Error::Io(())));
        m.0.fail_read = false;
        m.0.bad_erase = true;
        assert_eq!(m.stage(Afm1, 0, &[0; PAGE]), Err(Error::Verify));
        assert_eq!(m.0.programs, 0);
        m.0.bad_erase = false;
        m.0.bad_write = true;
        assert_eq!(m.stage(Afm1, 0, &[0; PAGE]), Err(Error::Verify));
        assert_eq!(m.0.programs, 1);
    }

    #[test]
    fn emergency_excludes_transaction_and_seals_last() {
        for (active, start) in [(Bank::A, 52), (Bank::B, 40)] {
            let mut m = Media::new(Mock::empty()).unwrap();
            for r in [
                EmergencyData(active),
                EmergencyDescriptor(active),
                Transaction(active),
            ] {
                assert_eq!(m.stage(r, 0, &[0; PAGE]), Err(Error::Restricted));
            }
            let data = [[0; PAGE]; 10];
            let next = m
                .emergency(active, 42, &[1; 4032], &data, |_, _| Ok([3; 32]))
                .unwrap();
            assert_eq!(next, active.other());
            assert_eq!(m.0.erased[0], start + 11);
            for i in 0..10 {
                assert_eq!(m.0.erased[i + 1], start + i as u32);
            }
            assert_eq!(m.0.programs, 12);
            let tail = &m.0.sectors[&(start + 11)][4032..];
            assert_eq!(&tail[..4], b"EMF1");
            assert_eq!(&tail[4..12], &42u64.to_le_bytes());
            assert_eq!(&tail[12..44], &[3; 32]);
            assert_eq!(&tail[44..], &[0; 20]);
            let mut pair = Media::new(Mock::empty()).unwrap();
            assert_eq!(pair.transaction(active, &[0; PAGE]), Ok(next));
            assert_eq!(pair.0.erased[0], start + 10);
        }
    }
}
