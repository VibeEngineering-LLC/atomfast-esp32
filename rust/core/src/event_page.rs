//! AFE1, M1 event pages only (af08-capacity.md 175–177, storage.md 9–19).
//! IDs are logical data page numbers. The volume owner verifies the mapping,
//! status references, catalog and event semantics before publishing a page.

use crate::afm::{page_crc, Page, Slot, SLOTS};

const PAGES: u16 = 122;
const HEADER: usize = 64;
const WIDTH: usize = core::mem::size_of::<Slot>();
const _: () = assert!(HEADER + SLOTS * WIDTH == core::mem::size_of::<Page>());

fn seal(p: &mut Page) {
    let crc = page_crc(p);
    p[60..64].copy_from_slice(&crc.to_le_bytes());
}

/// Initialize fresh scratch storage, never repair an unreadable page in place.
pub fn initialize(p: &mut Page, id: u16) {
    p.fill(0);
    p[..4].copy_from_slice(b"AFE1");
    p[4..6].copy_from_slice(&1u16.to_le_bytes());
    p[6] = 5;
    p[32..40].copy_from_slice(&u64::from(id).to_le_bytes());
    p[58..60].copy_from_slice(&(WIDTH as u16).to_le_bytes());
    seal(p);
}

/// Kind 5 has a 64-byte record header followed by a full 128-byte payload.
pub fn valid(body: &Slot) -> bool {
    if body[..4] == [0; 4]
        || body[4..8] == [0; 4]
        || body[8..16] == [0; 8]
        || body[16..24] == [0; 8]
        || body[24..32] == [0; 8]
        || body[61] > 1
        || body[62..64] != 128u16.to_le_bytes()
    {
        return false;
    }
    match (&body[56..60], body[60]) {
        ([0, 0, 0, 0], 0) => body[40..48] == [0; 8],
        ([1, 0, 0, 0], 1..=4) => true,
        _ => false,
    }
}

/// Accept only a dense prefix and a page generation covered by the root.
pub fn validate(p: &Page, id: u16, limit: u64) -> Option<usize> {
    let generation = u64::from_le_bytes(p[48..56].try_into().ok()?);
    let used = usize::from(u16::from_le_bytes([p[56], p[57]]));
    if id >= PAGES
        || &p[..4] != b"AFE1"
        || p[4..6] != 1u16.to_le_bytes()
        || p[6] != 5
        || p[7..32] != [0; 25]
        || p[32..40] != u64::from(id).to_le_bytes()
        || p[40..48] != [0; 8]
        || generation > limit
        || (generation == 0 && used != 0)
        || used > SLOTS
        || p[58..60] != (WIDTH as u16).to_le_bytes()
        || p[60..64] != page_crc(p).to_le_bytes()
    {
        return None;
    }
    let (occupied, free) = p[HEADER..].split_at(used * WIDTH);
    for bytes in occupied.chunks_exact(WIDTH) {
        if !valid(bytes.try_into().ok()?) {
            return None;
        }
    }
    free.iter().all(|&b| b == 0).then_some(used)
}

/// Append or replace exactly one slot. Reject before editing any bytes.
pub fn write(p: &mut Page, id: u16, generation: u64, index: usize, body: &Slot) -> bool {
    if index >= SLOTS || generation == 0 || !valid(body) {
        return false;
    }
    let Some(used) = validate(p, id, generation - 1) else {
        return false;
    };
    if index > used {
        return false;
    }
    let off = HEADER + index * WIDTH;
    p[off..off + WIDTH].copy_from_slice(body);
    p[48..56].copy_from_slice(&generation.to_le_bytes());
    if index == used {
        p[56..58].copy_from_slice(&((used + 1) as u16).to_le_bytes());
    }
    seal(p);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(n: u8) -> Slot {
        let mut s = [0; WIDTH];
        s[0] = 4;
        s[4] = 1;
        s[8] = n;
        s[16] = n;
        s[24] = 7;
        s[62] = 128;
        s[191] = n;
        s
    }

    #[test]
    fn full_page_allows_replacement_but_no_extra_slot() {
        let mut page = [0xff; 4096];
        initialize(&mut page, 121);
        assert_eq!(validate(&page, 121, 0), Some(0));
        assert_eq!(validate(&page, 120, 0), None);
        for i in 0..21 {
            assert!(write(&mut page, 121, i as u64 + 1, i, &event(i as u8 + 1)));
        }
        assert_eq!(validate(&page, 121, 20), None);
        assert_eq!(validate(&page, 121, 21), Some(21));
        let before = page;
        assert!(!write(&mut page, 121, 22, 21, &event(22)));
        assert_eq!(page, before);
        assert!(write(&mut page, 121, u64::MAX, 20, &event(22)));
        assert_eq!(validate(&page, 121, u64::MAX), Some(21));
        assert_eq!(page[64..3904], before[64..3904]);
        assert_eq!(page[3904..], event(22));
    }

    #[test]
    fn rejects_gaps_invalid_slots_and_nonincreasing_generations_without_mutation() {
        let mut page = [0; 4096];
        initialize(&mut page, 0);
        assert!(write(&mut page, 0, 9, 0, &event(1)));
        let before = page;
        for (id, generation, index, n) in [
            (0, 0, 0, 2),
            (0, 8, 0, 2),
            (0, 9, 1, 2),
            (0, 10, 2, 2),
            (1, 10, 1, 2),
            (0, 10, usize::MAX, 2),
            (0, 10, 1, 0),
        ] {
            assert!(!write(&mut page, id, generation, index, &event(n)));
            assert_eq!(page, before);
        }
    }

    #[test]
    fn crc_and_structure_are_checked_independently() {
        let mut page = [0; 4096];
        initialize(&mut page, 0);
        assert!(write(&mut page, 0, 1, 0, &event(1)));
        let mut corrupted = page;
        corrupted[191] ^= 1;
        assert_eq!(validate(&corrupted, 0, 1), None);
        assert!(!write(&mut corrupted, 0, 2, 0, &event(2)));
        for i in [0, 4, 6, 7, 8, 40, 48, 56, 58, 64, 4095] {
            let mut bad = page;
            bad[i] ^= if i == 64 { 4 } else { 1 };
            seal(&mut bad);
            assert_eq!(validate(&bad, 0, 1), None, "offset {i}");
        }
        page.copy_within(64..256, 256);
        page[64..256].fill(0);
        seal(&mut page);
        assert_eq!(validate(&page, 0, 1), None);
    }

    #[test]
    fn required_fields_and_time_quality() {
        for (i, value) in [
            (0, 0),
            (4, 0),
            (8, 0),
            (16, 0),
            (24, 0),
            (40, 1),
            (56, 1),
            (57, 1),
            (60, 1),
            (61, 2),
            (62, 0),
            (63, 1),
        ] {
            let mut s = event(1);
            s[i] = value;
            assert!(!valid(&s), "offset {i}");
        }
        let mut s = event(1);
        s[56] = 1;
        s[61] = 1;
        for quality in 1..=4 {
            s[60] = quality;
            assert!(valid(&s));
            s[40..48].copy_from_slice(&(-1i64).to_le_bytes());
            assert!(valid(&s));
            s[40..48].fill(0);
        }
        s[60] = 5;
        assert!(!valid(&s));
    }
}
