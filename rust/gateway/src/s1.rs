//! Runtime validation of S1. A chip size from the image header alone is insufficient.
use crate::media::{Partition, CHIP_BYTES, PAGE};

pub const COUNT: usize = 15;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    pub label: &'static str,
    pub kind: u32,
    pub subtype: u32,
    pub base: u32,
    pub bytes: u32,
}

fn number(s: &str) -> Option<u32> {
    match s.strip_prefix("0x") {
        Some(hex) => u32::from_str_radix(hex, 16).ok(),
        None => s.parse().ok(),
    }
}
fn parse(line: &'static str) -> Option<Entry> {
    let mut c = line.split(',');
    let label = c.next()?;
    let kind = match c.next()? {
        "app" => 0,
        "data" => 1,
        "0x40" => 64,
        _ => return None,
    };
    let subtype = match (kind, c.next()?) {
        (0, "ota_0") => 16,
        (0, "ota_1") => 17,
        (1, "ota") => 0,
        (1, "phy") => 1,
        (1, "nvs") => 2,
        (1, "nvs_keys") => 4,
        (64, s) => number(s)?,
        _ => return None,
    };
    let base = number(c.next()?)?;
    let bytes = number(c.next()?)?;
    if c.next() != Some("") || c.next().is_some() {
        return None;
    }
    Some(Entry {
        label,
        kind,
        subtype,
        base,
        bytes,
    })
}

pub fn expected(index: usize) -> Option<Entry> {
    parse(include_str!("../partitions.csv").lines().nth(index)?)
}

impl Entry {
    pub fn matches(&self, label: &[u8], kind: u32, subtype: u32, base: u32, bytes: u32) -> bool {
        label == self.label.as_bytes()
            && kind == self.kind
            && subtype == self.subtype
            && base == self.base
            && bytes == self.bytes
    }
    pub fn permits(&self, p: Partition, offset: u32, len: usize) -> bool {
        self.matches(p.label.as_bytes(), 64, p.subtype.into(), p.base, p.bytes)
            && len > 0
            && u32::try_from(len)
                .ok()
                .and_then(|n| offset.checked_add(n))
                .is_some_and(|end| end <= self.bytes)
    }
}

pub fn validate(configured: u32, physical: u32) -> bool {
    if configured != CHIP_BYTES || physical != CHIP_BYTES {
        return false;
    }
    let mut next = 9 * PAGE as u32;
    for i in 0..COUNT {
        let Some(p) = expected(i) else { return false };
        if i == 7 {
            if next != crate::update::log::BASE {
                return false;
            }
            next = crate::update::log::END;
        }
        if p.base != next || p.bytes == 0 || p.bytes % PAGE as u32 != 0 {
            return false;
        }
        let Some(end) = p.base.checked_add(p.bytes) else {
            return false;
        };
        next = end;
    }
    next == CHIP_BYTES && include_str!("../partitions.csv").lines().count() == COUNT
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn two_sizes_and_exact_user_partition_required() {
        assert!(validate(CHIP_BYTES, CHIP_BYTES));
        assert!(!validate(CHIP_BYTES, CHIP_BYTES / 2));
        assert!(!validate(CHIP_BYTES / 2, CHIP_BYTES));
        let p = Partition {
            label: "afm1",
            subtype: 17,
            base: 0xbc0000,
            bytes: 0x1440000,
        };
        let last = expected(14).unwrap();
        assert!(last.permits(p, p.bytes - 1, 1));
        assert!(!last.permits(p, p.bytes - 1, 2));
        assert!(!last.permits(p, u32::MAX, 1));
        assert!(!last.permits(Partition { base: 0x40000, ..p }, 0, 1));
        assert!(!last.permits(Partition { subtype: 16, ..p }, 0, 1));
        assert!(!last.permits(
            Partition {
                label: "events",
                ..p
            },
            0,
            1
        ));
        assert!(!expected(10).unwrap().permits(
            Partition {
                label: "ota_0",
                subtype: 16,
                base: 0x40000,
                bytes: 0x500000
            },
            0,
            1
        ));
    }
}
