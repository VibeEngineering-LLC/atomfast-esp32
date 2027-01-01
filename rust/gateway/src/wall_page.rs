//! M1WT v1, little-endian. The owner stages the returned page in the bank
//! named by the new link and publishes that link only after durable readback.
//! Header: magic 0, version 4, bank 5, count 6, instance 8, generation 32,
//! dropped 40, zero padding 48..60, CRC32C 60. Rows: boot, mono, tagged UTC,
//! revision. Source occupies bits 62..63 of UTC, which needs only 52 bits.
use atomfast_core::afm::{page_crc, Page};

const HEADER: usize = 64;
const SIZE: usize = 32;
const CAPACITY: usize = 126;
const _: () = assert!(HEADER + SIZE * CAPACITY == core::mem::size_of::<Page>());
const MIN_UTC: i64 = 1_577_836_800_000_000;
const MAX_UTC: i64 = 4_102_444_800_000_000;
const UTC_MASK: u64 = (1u64 << 62) - 1;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Change {
    pub boot: u64,
    pub mono: u64,
    pub utc: i64,
    pub revision: u64,
    pub source: u8,
}

impl Change {
    fn valid(self) -> bool {
        self.boot != 0
            && self.revision != 0
            && (1..=3).contains(&self.source)
            && (MIN_UTC..=MAX_UTC).contains(&self.utc)
    }

    fn follows(self, old: Self) -> bool {
        if self.boot == old.boot {
            self.mono >= old.mono && old.revision.checked_add(1) == Some(self.revision)
        } else {
            self.boot > old.boot && self.revision == 1
        }
    }
}

fn word(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().expect("fixed M1WT field"))
}

fn count(p: &Page) -> usize {
    usize::from(u16::from_le_bytes([p[6], p[7]]))
}

pub fn dropped(p: &Page) -> u64 {
    word(p, 40)
}

/// Iterate a validated page or an all-zero initial image, oldest first.
pub fn rows(p: &Page) -> impl DoubleEndedIterator<Item = Change> + '_ {
    p[HEADER..].chunks_exact(SIZE).take(count(p)).map(|bytes| {
        let tagged = word(bytes, 16);
        Change {
            boot: word(bytes, 0),
            mono: word(bytes, 8),
            utc: (tagged & UTC_MASK) as i64,
            revision: word(bytes, 24),
            source: (tagged >> 62) as u8,
        }
    })
}

pub fn valid_link(link: &[u8]) -> bool {
    link.len() == 10 && (link == [0; 10] || (&link[..4] == b"M1WT" && link[4] == 1 && link[5] <= 1))
}

pub fn validate(
    p: &Page,
    link: &[u8],
    instance: [u8; 24],
    max_generation: u64,
    max_boot: u64,
) -> bool {
    let n = count(p);
    let generation = word(p, 32);
    let lost = dropped(p);
    if !valid_link(link)
        || link == [0; 10]
        || p[..6] != link[..6]
        || p[8..32] != instance
        || generation == 0
        || generation > max_generation
        || !(1..=CAPACITY).contains(&n)
        || (lost != 0 && n != CAPACITY)
        || p[48..60] != [0; 12]
        || p[60..64] != link[6..10]
        || p[60..64] != page_crc(p).to_le_bytes()
        || p[HEADER + n * SIZE..].iter().any(|&b| b != 0)
    {
        return false;
    }
    let mut previous = None;
    for change in rows(p) {
        if !change.valid() || change.boot > max_boot {
            return false;
        }
        if let Some(old) = previous {
            if !change.follows(old) {
                return false;
            }
        } else if change.revision - 1 > lost {
            // A prefix of the oldest retained boot may have been evicted.
            return false;
        }
        previous = Some(change);
    }
    true
}

/// Edit only private buffers. Rejection leaves both page and link untouched.
pub fn append(
    p: &mut Page,
    link: &mut [u8],
    instance: [u8; 24],
    generation: u64,
    c: Change,
) -> bool {
    if generation == 0 || !c.valid() || !valid_link(link) {
        return false;
    }
    let fresh = link[..] == [0; 10];
    let bank = if fresh {
        if c.revision != 1 || p.iter().any(|&b| b != 0) {
            return false;
        }
        0
    } else {
        if !validate(p, link, instance, generation - 1, c.boot)
            || !rows(p).next_back().is_some_and(|old| c.follows(old))
        {
            return false;
        }
        link[5] ^ 1
    };
    let n = count(p);
    let index = if n == CAPACITY {
        let Some(lost) = dropped(p).checked_add(1) else {
            return false;
        };
        p.copy_within(HEADER + SIZE.., HEADER);
        p[40..48].copy_from_slice(&lost.to_le_bytes());
        CAPACITY - 1
    } else {
        n
    };
    p[..4].copy_from_slice(b"M1WT");
    p[4] = 1;
    p[5] = bank;
    p[6..8].copy_from_slice(&((index + 1) as u16).to_le_bytes());
    p[8..32].copy_from_slice(&instance);
    p[32..40].copy_from_slice(&generation.to_le_bytes());
    let start = HEADER + index * SIZE;
    let tagged = c.utc as u64 | (u64::from(c.source) << 62);
    for (dst, field) in p[start..start + SIZE]
        .chunks_exact_mut(8)
        .zip([c.boot, c.mono, tagged, c.revision])
    {
        dst.copy_from_slice(&field.to_le_bytes());
    }
    seal(p, link);
    true
}

fn seal(p: &mut Page, link: &mut [u8]) {
    let crc = page_crc(p).to_le_bytes();
    p[60..64].copy_from_slice(&crc);
    link[..6].copy_from_slice(&p[..6]);
    link[6..].copy_from_slice(&crc);
}

#[cfg(test)]
mod tests {
    use super::*;
    const ID: [u8; 24] = [9; 24];
    const FIRST: Change = Change {
        boot: 2,
        mono: 7,
        utc: MIN_UTC,
        revision: 1,
        source: 1,
    };

    #[test]
    fn empty_then_alternating_banks_and_forward_boot() {
        let mut p = [0; 4096];
        let mut link = [0; 10];
        assert!(valid_link(&link));
        assert!(!valid_link(&link[..9]));
        assert!(rows(&p).next_back().is_none());
        assert_eq!(dropped(&p), 0);
        assert!(!validate(&p, &link, ID, 1, 2));
        assert!(append(&mut p, &mut link, ID, 1, FIRST));
        let old = link;
        assert_eq!(link[5], 0);
        let next = Change {
            revision: 2,
            source: 2,
            utc: MAX_UTC,
            ..FIRST
        };
        assert!(append(&mut p, &mut link, ID, 3, next));
        assert_eq!(link[5], 1);
        assert!(!validate(&p, &old, ID, 3, 2));
        assert!(!validate(&p, &link, ID, 2, 2));
        assert!(!validate(&p, &link, ID, 3, 1));
        assert!(!validate(&p, &link, [8; 24], 3, 2));
        let third = Change {
            boot: 5,
            mono: 0,
            source: 3,
            ..FIRST
        };
        assert!(append(&mut p, &mut link, ID, 4, third));
        assert!(validate(&p, &link, ID, 4, 5));
        assert!(rows(&p).eq([FIRST, next, third]));
    }

    #[test]
    fn invalid_changes_and_stale_generation_preserve_both_buffers() {
        let mut p = [0; 4096];
        let mut link = [0; 10];
        p[4095] = 1;
        assert!(!append(&mut p, &mut link, ID, 1, FIRST));
        p[4095] = 0;
        assert!(append(&mut p, &mut link, ID, 1, FIRST));
        let before = p;
        let old = link;
        let next = Change {
            revision: 2,
            ..FIRST
        };
        assert!(!append(&mut p, &mut link, ID, 1, next));
        for bad in [
            FIRST,
            Change {
                revision: 3,
                ..next
            },
            Change { boot: 1, ..FIRST },
            Change { boot: 3, ..next },
            Change { mono: 6, ..next },
            Change { source: 0, ..next },
            Change { source: 4, ..next },
            Change {
                utc: MIN_UTC - 1,
                ..next
            },
            Change {
                utc: MAX_UTC + 1,
                ..next
            },
        ] {
            assert!(!append(&mut p, &mut link, ID, 2, bad));
            assert_eq!(before, p);
            assert_eq!(old, link);
        }
    }

    #[test]
    fn reject_crc_and_structural_faults() {
        let mut p = [0; 4096];
        let mut link = [0; 10];
        assert!(append(&mut p, &mut link, ID, 1, FIRST));
        p[72] ^= 1;
        assert!(!validate(&p, &link, ID, 1, 2));
        p[72] ^= 1;
        for i in [0, 4, 5, 6, 40, 48, 59, 87, 88, 96, 4095] {
            let mut bad = p;
            bad[i] ^= 4;
            let mut bad_link = link;
            seal(&mut bad, &mut bad_link);
            assert!(!validate(&bad, &bad_link, ID, 1, 2), "offset {i}");
        }
    }

    #[test]
    fn full_page_keeps_latest_rows_and_never_wraps_drop_counter() {
        let mut p = [0; 4096];
        let mut link = [0; 10];
        for revision in 1..=128 {
            let c = Change {
                revision,
                mono: revision,
                ..FIRST
            };
            assert!(append(&mut p, &mut link, ID, revision, c));
        }
        assert!(validate(&p, &link, ID, 128, 2));
        assert_eq!(dropped(&p), 2);
        assert!(rows(&p).map(|r| r.revision).eq(3..=128));
        p[40..48].copy_from_slice(&u64::MAX.to_le_bytes());
        seal(&mut p, &mut link);
        let before = p;
        let old = link;
        assert!(!append(
            &mut p,
            &mut link,
            ID,
            129,
            Change {
                revision: 129,
                mono: 129,
                ..FIRST
            }
        ));
        assert_eq!(p, before);
        assert_eq!(link, old);
    }
}
