//! M1ID v3, with v2 read and recovery support. Immutable first-install identity, one page per catalog bank.
//! The volume owner checks agreement of both banks before using the identity.
use crate::{afm_store::status::Binding, volume::Volume};
use atomfast_core::afm::{page_crc, Page};

fn valid(v: &Volume) -> bool {
    v.board != [0; 6]
        && v.board != [255; 6]
        && v.instance != [0; 24]
        && v.instance != [0xff; 24]
        && v.accounting_area.is_none_or(|a| {
            a != [0; 24] && a != [255; 24] && a != v.instance && a != v.binding.target
        })
        && v.binding.medium != [0; 16]
        && v.binding.medium != [0xff; 16]
        && v.binding.revision != 0
        && (v.binding.target == [0; 24]) == (v.binding.database_generation == 0)
}

fn seal(p: &mut Page) {
    let crc = page_crc(p);
    p[60..64].copy_from_slice(&crc.to_le_bytes());
}

/// Encode a fresh scratch image. Invalid input leaves the page untouched.
pub fn encode(v: Volume, bank: u8, p: &mut Page) -> bool {
    if bank > 1 || !valid(&v) {
        return false;
    }
    p.fill(0);
    p[..4].copy_from_slice(b"M1ID");
    p[5] = bank;
    let size = if let Some(area) = v.accounting_area {
        p[4] = 3;
        p[192..216].copy_from_slice(&area);
        216u16
    } else {
        p[4] = 2;
        192u16
    };
    p[6..8].copy_from_slice(&size.to_le_bytes());
    p[8..16].copy_from_slice(&1u64.to_le_bytes());
    p[64..88].copy_from_slice(&v.instance);
    // First node only (af08-capacity.md, line 148). No predecessor.
    p[112..120].copy_from_slice(&1u64.to_le_bytes());
    p[120] = 1;
    p[128..152].copy_from_slice(&v.binding.target);
    p[152..160].copy_from_slice(&v.binding.database_generation.to_le_bytes());
    p[160..168].copy_from_slice(&v.binding.revision.to_le_bytes());
    p[168..184].copy_from_slice(&v.binding.medium);
    p[184] = 1; // factory
    p[185..191].copy_from_slice(&v.board);
    seal(p);
    true
}

pub fn decode(bank: u8, p: &Page) -> Option<Volume> {
    let size = match p[4] {
        2 => 192,
        3 => 216,
        _ => return None,
    };
    if bank > 1
        || &p[..4] != b"M1ID"
        || p[5] != bank
        || p[6..8] != (size as u16).to_le_bytes()
        || p[8..16] != 1u64.to_le_bytes()
        || p[16..60] != [0; 44]
        || p[60..64] != page_crc(p).to_le_bytes()
        || p[88..112] != [0; 24]
        || p[112..120] != 1u64.to_le_bytes()
        || p[120] != 1
        || p[121..128] != [0; 7]
        || p[184] != 1
        || p[191] != 0
        || p[size..].iter().any(|&b| b != 0)
    {
        return None;
    }
    let v = Volume {
        accounting_area: if p[4] == 3 {
            Some(p[192..216].try_into().ok()?)
        } else {
            None
        },
        board: p[185..191].try_into().ok()?,
        instance: p[64..88].try_into().ok()?,
        binding: Binding {
            target: p[128..152].try_into().ok()?,
            database_generation: u64::from_le_bytes(p[152..160].try_into().ok()?),
            revision: u64::from_le_bytes(p[160..168].try_into().ok()?),
            medium: p[168..184].try_into().ok()?,
        },
    };
    valid(&v).then_some(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    const V: Volume = Volume {
        accounting_area: None,
        board: [2, 1, 2, 3, 4, 5],
        instance: [5; 24],
        binding: Binding {
            target: [7; 24],
            database_generation: 0x0807_0605_0403_0201,
            revision: 0x100f_0e0d_0c0b_0a09,
            medium: [3; 16],
        },
    };

    #[test]
    fn both_banks_encode_the_first_node_and_full_width_binding() {
        for bank in 0..=1 {
            let mut p = [0xff; 4096];
            assert!(encode(V, bank, &mut p));
            assert_eq!(&p[..4], b"M1ID");
            assert_eq!(p[4..8], [2, bank, 192, 0]);
            assert_eq!(p[64..88], V.instance);
            assert_eq!(p[88..112], [0; 24]);
            assert_eq!(
                p[112..128],
                [1, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0]
            );
            assert_eq!(
                p[152..168],
                [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]
            );
            assert_eq!(&p[184..191], &[1, 2, 1, 2, 3, 4, 5]);
            assert!(p[191..].iter().all(|&b| b == 0));
            assert!(decode(bank, &p) == Some(V));
            assert!(decode(bank ^ 1, &p).is_none());
            p[64] ^= 1;
            assert!(decode(bank, &p).is_none());
        }
    }

    #[test]
    fn detached_destination_requires_both_fields_empty() {
        let mut v = V;
        v.binding.target = [0; 24];
        v.binding.database_generation = 0;
        let mut p = [0; 4096];
        assert!(encode(v, 0, &mut p));
        assert!(decode(0, &p) == Some(v));
    }

    #[test]
    fn reject_invalid_inputs_before_writing_and_after_resealing() {
        let mut p = [0; 4096];
        assert!(encode(V, 0, &mut p));
        let initial = p;
        assert!(!encode(V, 2, &mut p));
        assert_eq!(p, initial);
        for (range, byte) in [
            (64..88, 0),
            (64..88, 255),
            (168..184, 0),
            (168..184, 255),
            (128..152, 0),
            (152..160, 0),
            (160..168, 0),
        ] {
            let mut invalid = V;
            match range.start {
                64 => invalid.instance.fill(byte),
                168 => invalid.binding.medium.fill(byte),
                128 => invalid.binding.target.fill(byte),
                152 => invalid.binding.database_generation = 0,
                160 => invalid.binding.revision = 0,
                _ => unreachable!(),
            }
            assert!(!encode(invalid, 0, &mut p));
            assert_eq!(p, initial);
            let mut bad = initial;
            bad[range].fill(byte);
            seal(&mut bad);
            assert!(decode(0, &bad).is_none());
        }
    }

    #[test]
    fn checksum_does_not_override_header_node_or_reserved_bytes() {
        let mut initial = [0; 4096];
        assert!(encode(V, 0, &mut initial));
        for i in [
            0, 4, 5, 6, 7, 8, 15, 16, 59, 88, 111, 112, 119, 120, 121, 127, 184, 191, 192, 4095,
        ] {
            let mut bad = initial;
            bad[i] ^= 1;
            seal(&mut bad);
            assert!(decode(0, &bad).is_none(), "offset {i}");
        }
        initial[5] = 2;
        seal(&mut initial);
        assert!(decode(2, &initial).is_none());
    }

    #[test]
    fn legacy_or_missing_origin_is_not_adopted() {
        let mut p = [0; 4096];
        assert!(encode(V, 0, &mut p));
        p[4] = 1;
        p[184..191].fill(0);
        seal(&mut p);
        assert!(decode(0, &p).is_none());
        for x in [0, 255] {
            let before = p;
            assert!(!encode(Volume { board: [x; 6], ..V }, 0, &mut p));
            assert_eq!(p, before);
            p[4] = 2;
            p[184] = 1;
            p[185..191].fill(x);
            seal(&mut p);
            assert!(decode(0, &p).is_none());
        }
    }

    #[test]
    fn area_is_canonical_and_cannot_be_downgraded_by_changing_the_tag() {
        let mut p = [0; 4096];
        let v = Volume {
            accounting_area: Some([9; 24]),
            ..V
        };
        for bank in [0, 1] {
            assert!(encode(v, bank, &mut p));
            assert_eq!(p[4..8], [3, bank, 216, 0]);
            assert_eq!(p[192..216], [9; 24]);
            assert!(decode(bank, &p) == Some(v));
            for bad in [[0; 24], [255; 24], V.instance, V.binding.target] {
                assert!(!encode(
                    Volume {
                        accounting_area: Some(bad),
                        ..v
                    },
                    bank,
                    &mut p
                ));
                let mut other = p;
                other[192..216].copy_from_slice(&bad);
                seal(&mut other);
                assert!(decode(bank, &other).is_none());
            }
            for offset in [191, 216, 4095] {
                let mut other = p;
                other[offset] = 1;
                seal(&mut other);
                assert!(decode(bank, &other).is_none());
            }
            p[4] = 2;
            p[6] = 192;
            seal(&mut p);
            assert!(decode(bank, &p).is_none());
        }
    }
}
