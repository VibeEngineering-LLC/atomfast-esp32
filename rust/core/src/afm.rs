//! AFM1-R1 structural checks for a single writer's scratch image.
//! The owner checks the root mapping, record semantics, catalog bindings
//! and eviction eligibility before publishing a new root (08.md §52).

pub type Page = [u8; 4096];
pub type Slot = [u8; 192];
pub const SLOTS: usize = 21;
const HEADER: usize = 64;
const WIDTH: usize = 192;
const _: () = assert!(HEADER + SLOTS * WIDTH == 4096);

/// Expected values from the verified volume schema, never inferred from a page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Format {
    pub afm1_r1: bool,
    pub version: u16,
    pub flags: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub number: u64,
    pub generation: u64,
    pub used: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Insert,
    Replace,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Schema,
    Header,
    Crc,
    Count,
    Index,
    Occupancy,
    Generation,
    Kind,
    Dictionary,
    Version,
    Length,
    Padding,
}

// Reflected CRC32C. The upper 24 bits shift right by one byte;
// only the low byte XOR input contributes to the polynomial term.
const CRC32C_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < table.len() {
        let mut v = i as u32;
        let mut j = 0;
        while j < 8 {
            v = (v >> 1) ^ (0x82f6_3b78 & 0u32.wrapping_sub(v & 1));
            j += 1;
        }
        table[i] = v;
        i += 1;
    }
    table
};

#[inline]
fn crc32c_byte(crc: u32, byte: u8) -> u32 {
    (crc >> 8) ^ CRC32C_TABLE[usize::from((crc as u8) ^ byte)]
}

/// CRC32C of all 4096 bytes with the checksum field treated as zero.
pub fn page_crc(page: &Page) -> u32 {
    let mut crc = u32::MAX;
    for &byte in &page[..60] {
        crc = crc32c_byte(crc, byte);
    }
    for _ in 0..4 {
        crc = crc32c_byte(crc, 0);
    }
    for &byte in &page[64..] {
        crc = crc32c_byte(crc, byte);
    }
    !crc
}

fn seal(page: &mut Page) {
    let crc = page_crc(page);
    page[60..64].copy_from_slice(&crc.to_le_bytes());
}

// Called only on exact WIDTH-byte chunks or a Slot. The catalog owner must
// resolve the full revision and check the binding even for a nonzero index.
fn occupied(slot: &[u8]) -> Result<bool, Error> {
    let body = match slot[24] {
        0 if slot.iter().all(|&b| b == 0) => return Ok(false),
        0 => return Err(Error::Padding),
        1 | 3 => 64,
        2 => 96,
        _ => return Err(Error::Kind),
    };
    if slot[28..32] == [0; 4] {
        return Err(Error::Dictionary);
    }
    if slot[36..40] == [0; 4] {
        return Err(Error::Version);
    }
    if usize::from(u16::from_le_bytes([slot[94], slot[95]])) != body {
        return Err(Error::Length);
    }
    if slot[25..28] != [0; 3]
        || slot[96 + body..].iter().any(|&b| b != 0)
        || (slot[24] == 1 && (slot[109..112] != [0; 3] || slot[144..160] != [0; 16]))
    {
        return Err(Error::Padding);
    }
    Ok(true)
}

impl Format {
    /// Initialize a fresh buffer. Never use this to recover an unreadable page.
    pub fn initialize(self, page: &mut Page, number: u64, generation: u64) -> Result<(), Error> {
        if !self.afm1_r1 {
            return Err(Error::Schema);
        }
        page.fill(0);
        page[..4].copy_from_slice(b"AFM1");
        page[4..6].copy_from_slice(&self.version.to_le_bytes());
        page[7] = self.flags;
        page[32..40].copy_from_slice(&number.to_le_bytes());
        page[48..56].copy_from_slice(&generation.to_le_bytes());
        page[58..60].copy_from_slice(&(WIDTH as u16).to_le_bytes());
        seal(page);
        Ok(())
    }

    pub fn validate(self, page: &Page) -> Result<Header, Error> {
        if !self.afm1_r1 {
            return Err(Error::Schema);
        }
        if &page[..4] != b"AFM1"
            || page[4..6] != self.version.to_le_bytes()
            || page[6] != 0
            || page[7] != self.flags
            || page[8..32] != [0; 24]
            || page[40..48] != [0; 8]
            || page[58..60] != (WIDTH as u16).to_le_bytes()
        {
            return Err(Error::Header);
        }
        if page[60..64] != page_crc(page).to_le_bytes() {
            return Err(Error::Crc);
        }
        let mut used = 0u16;
        for slot in page[HEADER..].chunks_exact(WIDTH) {
            used += u16::from(occupied(slot)?);
        }
        if page[56..58] != used.to_le_bytes() {
            return Err(Error::Count);
        }
        let word = |bytes: &[u8]| {
            let mut value = [0; 8];
            value.copy_from_slice(bytes);
            u64::from_le_bytes(value)
        };
        Ok(Header {
            number: word(&page[32..40]),
            generation: word(&page[48..56]),
            used,
        })
    }

    /// Edit only the scratch copy. Every error leaves all bytes unchanged.
    pub fn update(
        self,
        page: &mut Page,
        index: usize,
        change: Change,
        slot: &Slot,
        generation: u64,
    ) -> Result<Header, Error> {
        let mut header = self.validate(page)?;
        if index >= SLOTS {
            return Err(Error::Index);
        }
        if generation <= header.generation {
            return Err(Error::Generation);
        }
        let offset = HEADER + index * WIDTH;
        let was_used = page[offset + 24] != 0;
        if was_used != (change == Change::Replace) || !occupied(slot)? {
            return Err(Error::Occupancy);
        }
        if !was_used {
            header.used += 1;
        }
        header.generation = generation;
        page[offset..offset + WIDTH].copy_from_slice(slot);
        page[48..56].copy_from_slice(&generation.to_le_bytes());
        page[56..58].copy_from_slice(&header.used.to_le_bytes());
        seal(page);
        Ok(header)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Change::{Insert, Replace};

    const R1: Format = Format {
        afm1_r1: true,
        version: 1,
        flags: 0,
    };

    fn empty() -> Page {
        let mut page = [0xff; 4096];
        R1.initialize(&mut page, 0x1234, 7).unwrap();
        page
    }

    // Structural fixture only. No catalog or sensor data are needed.
    fn record(kind: u8, id: u8) -> Slot {
        let mut slot = [0; 192];
        slot[..24].fill(id);
        slot[24] = kind;
        slot[31] = 1;
        slot[32] = id;
        slot[36] = 1;
        slot[94] = if kind == 2 { 96 } else { 64 };
        slot[96] = id;
        slot
    }

    #[test]
    fn empty_image_and_schema_gate() {
        let mut page = empty();
        // Independent reference using MSB-first polynomial 0x1edc6f41.
        assert_eq!(&page[60..64], &[0x82, 0x36, 0x42, 0x3e]);
        assert!(page[64..].iter().all(|&b| b == 0));
        let legacy = Format {
            afm1_r1: false,
            ..R1
        };
        assert_eq!(legacy.validate(&page), Err(Error::Schema));
        assert_eq!(legacy.initialize(&mut page, 0, 0), Err(Error::Schema));
        assert_eq!(page, empty());
        for i in [0, 4, 6, 7, 8, 31, 40, 47, 58, 59] {
            let mut bad = page;
            bad[i] ^= 1;
            seal(&mut bad);
            assert_eq!(R1.validate(&bad), Err(Error::Header));
        }
        for i in [32, 55, 60, 63, 64, 4095] {
            let mut bad = page;
            bad[i] ^= 1;
            assert_eq!(R1.validate(&bad), Err(Error::Crc));
        }
    }

    #[test]
    fn full_page_preserves_twenty_neighbors() {
        let mut page = empty();
        for i in (0..21).rev() {
            let slot = record(if i == 10 { 1 } else { 3 }, i as u8 + 1);
            let header = R1
                .update(&mut page, i, Insert, &slot, 28 - i as u64)
                .unwrap();
            assert_eq!(header.used, 21 - i as u16);
        }
        let old = page;
        let mut window = record(2, 22);
        window[191] = 0xff;
        let header = R1.update(&mut page, 10, Replace, &window, 29).unwrap();
        assert_eq!(header.number, 0x1234);
        assert_eq!(header.used, 21);
        assert_eq!(header.generation, 29);
        assert_eq!(R1.validate(&page), Ok(header));
        assert_eq!(&page[..48], &old[..48]);
        assert_eq!(&page[64..1984], &old[64..1984]);
        assert_eq!(&page[1984..2176], &window);
        assert_eq!(&page[2176..], &old[2176..]);
    }

    #[test]
    fn resealed_corruption_blocks_edits_even_in_other_slots() {
        let mut page = empty();
        let slot = record(1, 1);
        R1.update(&mut page, 0, Insert, &slot, 8).unwrap();
        for (i, error) in [
            (56, Error::Count),
            (64 + 24, Error::Kind),
            (64 + 25, Error::Padding),
            (64 + 31, Error::Dictionary),
            (64 + 36, Error::Version),
            (64 + 95, Error::Length),
            (64 + 109, Error::Padding),
            (64 + 144, Error::Padding),
            (64 + 160, Error::Padding),
            (4095, Error::Padding),
        ] {
            let mut bad = page;
            bad[i] ^= if i == 88 { 5 } else { 1 };
            seal(&mut bad);
            let before = bad;
            assert_eq!(R1.update(&mut bad, 1, Insert, &slot, 9), Err(error));
            assert_eq!(bad, before);
        }
    }

    #[test]
    fn rejected_edits_leave_image_intact() {
        let mut page = empty();
        let slot = record(3, 1);
        R1.update(&mut page, 20, Insert, &slot, 8).unwrap();
        let before = page;
        for (index, change, generation, error) in [
            (21, Insert, 9, Error::Index),
            (usize::MAX, Replace, 9, Error::Index),
            (20, Insert, 9, Error::Occupancy),
            (0, Replace, 9, Error::Occupancy),
            (20, Replace, 8, Error::Generation),
            (20, Replace, 0, Error::Generation),
        ] {
            assert_eq!(
                R1.update(&mut page, index, change, &slot, generation),
                Err(error)
            );
        }
        assert_eq!(
            R1.update(&mut page, 20, Replace, &[0; 192], 9),
            Err(Error::Occupancy)
        );
        let mut invalid = slot;
        invalid[94] = 96;
        assert_eq!(
            R1.update(&mut page, 20, Replace, &invalid, 9),
            Err(Error::Length)
        );
        assert_eq!(page, before);
    }
}
