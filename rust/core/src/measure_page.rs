//! Internal measurement pages (storage.md 9–19, 305, af08-capacity.md
//! 18, 261–265). The owner verifies record semantics, catalog references,
//! time evidence and status words before publishing a candidate generation.
use crate::{
    afm::{page_crc, Page},
    measure_record::Record,
};

const HEADER: usize = 64;
const SLOTS: usize = 15;
const WIDTH: usize = core::mem::size_of::<Record>();
const TABLE: usize = HEADER + SLOTS * WIDTH;
const PATCH: usize = 12;
const _: () = assert!(TABLE + SLOTS * PATCH + 12 == core::mem::size_of::<Page>());

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Group {
    pub instance: [u8; 24],
    pub dictionary_revision: u64,
    pub kind: u8,
    pub id: u16,
}

impl Group {
    fn flags(self) -> Option<u8> {
        if self.id >= 248 || self.instance == [0; 24] || self.dictionary_revision == 0 {
            return None;
        }
        match self.kind {
            4 => Some(0x80),
            6 => Some(0),
            _ => None,
        }
    }
}

fn seal(p: &mut Page) {
    let crc = page_crc(p);
    p[60..64].copy_from_slice(&crc.to_le_bytes());
}

fn valid(r: &Record, kind: u8) -> bool {
    if r[..4] == [0; 4]
        || r[4..8] == [0; 4]
        || r[8..16] == [0; 8]
        || r[16..24] == [0; 8]
        || r[24..32] == [0; 8]
        || r[48..56] == [0; 8]
        || r[61] > 1
        || r[62..64] != 192u16.to_le_bytes()
    {
        return false;
    }
    let stats = r[56] & !1;
    if r[57..60] != [0; 3] || (kind == 6 && stats != 0) || !matches!(stats, 0 | 14 | 62) {
        return false;
    }
    match (r[56] & 1, r[60]) {
        (0, 0) if r[40..48] == [0; 8] => {}
        (1, 1..=4) => {}
        _ => return false,
    }
    if kind == 6 {
        let n = u32::from_le_bytes([r[108], r[109], r[110], r[111]]);
        return (1..=3).contains(&n) && r[112 + n as usize * 48..].iter().all(|&b| b == 0);
    }
    true
}

pub fn validate(p: &Page, g: Group, limit: u64) -> Option<usize> {
    let used = usize::from(u16::from_le_bytes([p[56], p[57]]));
    let generation = u64::from_le_bytes(p[48..56].try_into().ok()?);
    if &p[..4] != b"AFJ1"
        || p[4..6] != 1u16.to_le_bytes()
        || p[6] != g.kind
        || p[7] != g.flags()?
        || p[8..32] != g.instance
        || p[32..40] != u64::from(g.id).to_le_bytes()
        || p[40..48] != g.dictionary_revision.to_le_bytes()
        || generation == 0
        || generation > limit
        || !(1..=SLOTS).contains(&used)
        || p[58..60] != (WIDTH as u16).to_le_bytes()
        || p[60..64] != page_crc(p).to_le_bytes()
    {
        return None;
    }
    let (occupied, free) = p[HEADER..TABLE].split_at(used * WIDTH);
    if free.iter().any(|&b| b != 0) {
        return None;
    }
    for bytes in occupied.chunks_exact(WIDTH) {
        if !valid(bytes.try_into().ok()?, g.kind) {
            return None;
        }
        if g.kind == 4 && bytes[4..8] != occupied[4..8] {
            return None;
        }
    }
    // Only full R/1 primaries may carry a compact R/2 time correction.
    let count = if g.kind == 4 && occupied[4..8] == 1u32.to_le_bytes() {
        used
    } else {
        0
    };
    let (patches, padding) = p[TABLE..].split_at(count * PATCH);
    for patch in patches.chunks_exact(PATCH) {
        if patch[11] != 0 || (patch[8..11] == [0; 3] && patch[..8] != [0; 8]) {
            return None;
        }
    }
    padding.iter().all(|&b| b == 0).then_some(used)
}

/// Index zero explicitly starts a fresh private image regardless of scratch
/// contents. For an existing page use its validated count as the next index.
pub fn append(p: &mut Page, g: Group, generation: u64, index: usize, r: &Record) -> bool {
    add(p, g, generation, index, r, false)
}
/// Further records in the same private image, before staging the page.
pub fn extend(p: &mut Page, g: Group, generation: u64, index: usize, r: &Record) -> bool {
    if index == 0 || p[48..56] != generation.to_le_bytes() {
        return false;
    }
    add(p, g, generation, index, r, true)
}
fn add(p: &mut Page, g: Group, generation: u64, index: usize, r: &Record, same: bool) -> bool {
    let Some(flags) = g.flags() else { return false };
    if index >= SLOTS || generation == 0 || !valid(r, g.kind) {
        return false;
    }
    if index == 0 {
        p.fill(0);
        p[..4].copy_from_slice(b"AFJ1");
        p[4..6].copy_from_slice(&1u16.to_le_bytes());
        p[6] = g.kind;
        p[7] = flags;
        p[8..32].copy_from_slice(&g.instance);
        p[32..40].copy_from_slice(&u64::from(g.id).to_le_bytes());
        p[40..48].copy_from_slice(&g.dictionary_revision.to_le_bytes());
        p[58..60].copy_from_slice(&(WIDTH as u16).to_le_bytes());
    } else if validate(p, g, generation - u64::from(!same)) != Some(index)
        || (g.kind == 4 && r[4..8] != p[HEADER + 4..HEADER + 8])
    {
        return false;
    }
    let offset = HEADER + index * WIDTH;
    p[offset..offset + WIDTH].copy_from_slice(r);
    p[48..56].copy_from_slice(&generation.to_le_bytes());
    p[56..58].copy_from_slice(&((index + 1) as u16).to_le_bytes());
    seal(p);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const G: Group = Group {
        instance: [1; 24],
        dictionary_revision: 0x0102_0304_0506_0708,
        kind: 4,
        id: 247,
    };

    fn record(n: u8) -> Record {
        let mut r = [0; 256];
        for i in [0, 4, 24, 48] {
            r[i] = 1;
        }
        r[8] = n;
        r[16] = n;
        r[62] = 192;
        r[248] = 1;
        r
    }

    #[test]
    fn dense_page_preserves_records_and_rejects_overflow() {
        let mut p = [255; 4096];
        for i in 0..15 {
            assert!(append(&mut p, G, 1 + i as u64, i, &record(i as u8 + 1)));
        }
        assert_eq!(validate(&p, G, 15), Some(15));
        assert_eq!(validate(&p, G, 14), None);
        assert_eq!(&p[..8], b"AFJ1\x01\x00\x04\x80");
        assert_eq!(p[64..320], record(1));
        assert_eq!(p[3648..3904], record(15));
        assert!(p[3904..].iter().all(|&b| b == 0));
        let before = p;
        assert!(!append(&mut p, G, 16, 15, &record(16)));
        assert_eq!(p, before);
    }

    #[test]
    fn rejection_does_not_change_scratch() {
        let mut p = [255; 4096];
        assert!(!append(&mut p, G, 0, 0, &record(1)));
        assert!(!append(&mut p, Group { id: 248, ..G }, 1, 0, &record(1)));
        assert!(!append(&mut p, Group { kind: 5, ..G }, 1, 0, &record(1)));
        assert_eq!(p, [255; 4096]);
        assert!(append(&mut p, G, 7, 0, &record(1)));
        let before = p;
        for (generation, index) in [(6, 1), (7, 1), (8, 2), (8, usize::MAX)] {
            assert!(!append(&mut p, G, generation, index, &record(2)));
        }
        for g in [
            Group { id: 0, ..G },
            Group {
                instance: [2; 24],
                ..G
            },
            Group {
                dictionary_revision: G.dictionary_revision ^ (1 << 40),
                ..G
            },
        ] {
            assert_eq!(validate(&p, g, 7), None);
            assert!(!append(&mut p, g, 8, 1, &record(2)));
        }
        let mut next = record(2);
        next[4] = 2;
        assert!(!append(&mut p, G, 8, 1, &next));
        assert_eq!(p, before);
    }

    #[test]
    fn compact_time_requires_occupied_primary_and_nonzero_reference() {
        let mut p = [0; 4096];
        assert!(append(&mut p, G, 1, 0, &record(1)));
        p[3914] = 1; // high byte of reference, UTC zero is valid
        assert_eq!(validate(&p, G, 1), None);
        seal(&mut p);
        assert_eq!(validate(&p, G, 1), Some(1));
        for i in [7, 68, 320, 3915, 3916, 4084, 4095] {
            let mut bad = p;
            bad[i] ^= 2;
            seal(&mut bad);
            assert_eq!(validate(&bad, G, 1), None, "offset {i}");
        }
        assert!(append(&mut p, G, 2, 1, &record(2)));
        assert_eq!(p[3914], 1);
        p[3914] = 0;
        p[3904] = 1;
        seal(&mut p);
        assert_eq!(validate(&p, G, 2), None);
    }

    #[test]
    fn continuation_has_ordinary_header_and_zero_padding() {
        let mut p = [255; 4096];
        let g = Group {
            kind: 6,
            id: 0,
            ..G
        };
        let mut r = record(2);
        r[248] = 0;
        r[108] = 1;
        assert!(append(&mut p, g, 1, 0, &r));
        assert_eq!(p[7], 0);
        assert_eq!(validate(&p, g, 1), Some(1));
        r[160] = 1;
        assert!(!append(&mut p, g, 2, 1, &r));
        r[108] = 4;
        assert!(!append(&mut p, g, 2, 1, &r));
        p[TABLE + 8] = 1;
        seal(&mut p);
        assert_eq!(validate(&p, g, 1), None);
    }
}
