//! M1 selection prefix. The caller verifies integrity of the whole settings
//! generation before decoding. A missing or invalid prefix never selects a peer.
//! 0..4 AFSL, 4..6 version LE, 6 presence, 7 address type, 8..16 revision LE,
//! 16..22 address in display order, 22..32 reserved. The tail belongs to callers.

use crate::{config::Selection, gatt::Peer};

pub const SIZE: usize = 32;
const MAGIC: &[u8; 4] = b"AFSL";
const VERSION: u16 = 1;

pub fn decode(bytes: &[u8]) -> Option<(Selection, Option<Peer>)> {
    let b = bytes.get(..SIZE)?;
    if &b[..4] != MAGIC || b[4..6] != VERSION.to_le_bytes() || b[22..] != [0; 10] {
        return None;
    }
    let peer = match b[6] {
        0 if b[7] == 0 && b[16..22] == [0; 6] => None,
        1 if b[7] <= 3 => Some(Peer {
            address: b[16..22].try_into().ok()?,
            address_type: b[7],
        }),
        _ => return None,
    };
    let s = Selection {
        revision: u64::from_le_bytes(b[8..16].try_into().ok()?),
        device: peer.map(Peer::device),
    };
    Some((s, peer))
}

/// Encode into a new candidate buffer. Do not use as migration of unknown data.
#[must_use]
pub fn encode(bytes: &mut [u8], s: Selection, peer: Option<Peer>) -> bool {
    if bytes.len() < SIZE
        || peer.is_some_and(|p| p.address_type > 3)
        || s.device != peer.map(Peer::device)
    {
        return false;
    }
    let mut b = [0; SIZE];
    b[..4].copy_from_slice(MAGIC);
    b[4..6].copy_from_slice(&VERSION.to_le_bytes());
    b[8..16].copy_from_slice(&s.revision.to_le_bytes());
    if let Some(p) = peer {
        b[6] = 1;
        b[7] = p.address_type;
        b[16..22].copy_from_slice(&p.address);
    }
    bytes[..SIZE].copy_from_slice(&b);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const PEER: Peer = Peer {
        address: [1, 2, 3, 4, 5, 6],
        address_type: 3,
    };
    const BOUND: Selection = Selection {
        revision: 0x0807_0605_0403_0201,
        device: Some(0x0102_0304_0506),
    };
    const EMPTY: Selection = Selection {
        revision: u64::MAX,
        device: None,
    };

    #[test]
    fn fixed_vector_then_unbind_preserves_tail() {
        let mut b = [0xa5; SIZE + 3];
        assert!(encode(&mut b, BOUND, Some(PEER)));
        assert_eq!(&b[..8], b"AFSL\x01\x00\x01\x03");
        assert_eq!(b[8..16], [1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(b[16..22], PEER.address);
        assert_eq!(b[22..SIZE], [0; 10]);
        assert_eq!(b[SIZE..], [0xa5; 3]);
        assert!(decode(&b) == Some((BOUND, Some(PEER))));
        assert!(encode(&mut b, EMPTY, None));
        assert!(decode(&b) == Some((EMPTY, None)));
        assert_eq!(b[SIZE..], [0xa5; 3]);
    }

    #[test]
    fn every_address_type_round_trips_with_revision_zero() {
        for address_type in 0..=3 {
            let p = Peer {
                address_type,
                ..PEER
            };
            let s = Selection {
                revision: 0,
                ..BOUND
            };
            let mut b = [0; SIZE];
            assert!(encode(&mut b, s, Some(p)));
            assert!(decode(&b) == Some((s, Some(p))));
        }
    }

    #[test]
    fn reject_noncanonical_and_unknown_prefixes() {
        let mut b = [0; SIZE];
        assert!(decode(&b).is_none());
        assert!(encode(&mut b, EMPTY, None));
        for i in (0..6).chain(7..8).chain(16..SIZE) {
            let mut bad = b;
            bad[i] ^= 1;
            assert!(decode(&bad).is_none());
        }
        assert!(encode(&mut b, BOUND, Some(PEER)));
        for (i, value) in [(6, 0), (6, 2), (7, 4), (31, 1)] {
            let mut bad = b;
            bad[i] = value;
            assert!(decode(&bad).is_none());
        }
    }

    #[test]
    fn invalid_inputs_never_modify_output() {
        let mut b = [0xa5; SIZE + 1];
        let before = b;
        for n in 0..SIZE {
            assert!(!encode(&mut b[..n], BOUND, Some(PEER)));
            assert_eq!(b, before);
        }
        let bad_type = Peer {
            address_type: 4,
            ..PEER
        };
        let other = Selection {
            device: Some(7),
            ..BOUND
        };
        for (s, peer) in [
            (BOUND, None),
            (EMPTY, Some(PEER)),
            (BOUND, Some(bad_type)),
            (other, Some(PEER)),
        ] {
            assert!(!encode(&mut b, s, peer));
            assert_eq!(b, before);
        }
        assert!(encode(&mut b, BOUND, Some(PEER)));
        for n in 0..SIZE {
            assert!(decode(&b[..n]).is_none());
        }
    }
}
