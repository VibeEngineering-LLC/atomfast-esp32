//! One manual search generation. The caller scopes tokens to the generation
//! and supplies monotonic timestamps. Observation never changes the binding.

use crate::gatt::Peer;
use atomfast_core::decoder::SERVICE;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Family,
    AtomFast,
    AtomSwift,
}

#[derive(Default)]
struct Name([u8; 15]);

impl Name {
    fn new(input: &[u8]) -> Self {
        let mut name = Self::default();
        for (out, &byte) in name.0.iter_mut().zip(input) {
            if byte == 0 {
                break;
            }
            *out = if byte.is_ascii_control() { b'?' } else { byte };
        }
        name
    }

    fn text(&self) -> &str {
        let bytes = self.0.split(|&b| b == 0).next().unwrap_or_default();
        // A 15-byte prefix may cut through a UTF-8 code point.
        let valid = match core::str::from_utf8(bytes) {
            Ok(s) => s,
            Err(e) => core::str::from_utf8(&bytes[..e.valid_up_to()]).unwrap_or_default(),
        };
        valid.split(char::is_control).next().unwrap_or_default()
    }

    fn kind(&self) -> Kind {
        if self.0[..8].eq_ignore_ascii_case(b"atomfast") {
            Kind::AtomFast
        } else if self.0[..9].eq_ignore_ascii_case(b"atomswift") {
            Kind::AtomSwift
        } else {
            Kind::Family
        }
    }
}

#[derive(Default)]
struct Fields<'a> {
    complete: Option<&'a [u8]>,
    short: Option<&'a [u8]>,
    service: bool,
}

impl<'a> Fields<'a> {
    fn parse(mut bytes: &'a [u8]) -> Option<Self> {
        if bytes.len() > 31 {
            return None;
        }
        let mut fields = Self::default();
        while let Some((&len, rest)) = bytes.split_first() {
            if len == 0 {
                return rest.iter().all(|&b| b == 0).then_some(fields);
            }
            let (tag, data) = rest.get(..usize::from(len))?.split_first()?;
            match *tag {
                0x06 | 0x07 => {
                    let mut ids = data.chunks_exact(16);
                    if !ids.remainder().is_empty() {
                        return None;
                    }
                    fields.service |= ids.any(|id| id == SERVICE.to_le_bytes());
                }
                0x08 if fields.short.is_none() => fields.short = Some(data),
                0x09 if fields.complete.is_none() => fields.complete = Some(data),
                _ => {}
            }
            bytes = &rest[usize::from(len)..];
        }
        Some(fields)
    }
}

struct Entry {
    peer: Peer,
    token: u8,
    rssi: i8,
    at_us: u64,
    name: Name,
}

#[derive(Default)]
pub struct Candidates {
    slots: [Option<Entry>; 8],
    last_token: u8,
}

pub struct View<'a> {
    pub token: u8,
    pub rssi: i8,
    pub at_us: u64,
    pub kind: Kind,
    /// Untrusted text. Escape for the output format and render as text only.
    pub name: &'a str,
    mask: [u8; 17],
}

impl View<'_> {
    pub fn masked_address(&self) -> &str {
        core::str::from_utf8(&self.mask).unwrap_or_default()
    }
}

impl Candidates {
    pub fn observe(
        &mut self,
        peer: Peer,
        rssi: i8,
        at_us: u64,
        adv: &[u8],
        response: &[u8],
    ) -> bool {
        if peer.address_type > 3 {
            return false;
        }
        let (Some(a), Some(r)) = (Fields::parse(adv), Fields::parse(response)) else {
            return false;
        };
        let name = Name::new(
            a.complete
                .or(r.complete)
                .or(a.short)
                .or(r.short)
                .unwrap_or_default(),
        );
        self.insert(peer, rssi, at_us, name, a.service || r.service)
    }
    pub(crate) fn manual(&mut self, peer: Peer, now: u64) -> Option<u8> {
        if peer.address_type > 1 || !self.insert(peer, -60, now, Name::new(b"manual"), true) {
            return None;
        }
        self.entries().find(|v| v.peer == peer).map(|v| v.token)
    }
    fn insert(&mut self, peer: Peer, rssi: i8, at_us: u64, name: Name, service: bool) -> bool {
        if let Some(entry) = self.slots.iter_mut().flatten().find(|e| e.peer == peer) {
            entry.rssi = rssi;
            entry.at_us = at_us;
            if !name.text().is_empty() {
                entry.name = name;
            }
            return true;
        }
        if !service && name.kind() == Kind::Family {
            return false;
        }
        let Some(token) = self.last_token.checked_add(1) else {
            return false;
        };
        // None sorts first. On equal timestamps min_by_key keeps the first slot.
        let Some(slot) = self
            .slots
            .iter_mut()
            .min_by_key(|slot| slot.as_ref().map(|e| e.at_us))
        else {
            return false;
        };
        *slot = Some(Entry {
            peer,
            token,
            rssi,
            at_us,
            name,
        });
        self.last_token = token;
        true
    }

    fn entries(&self) -> impl Iterator<Item = &Entry> {
        self.slots.iter().flatten()
    }

    pub fn peer(&self, token: u8) -> Option<Peer> {
        self.entries().find(|e| e.token == token).map(|e| e.peer)
    }

    pub fn len(&self) -> usize {
        self.entries().count()
    }

    pub fn is_empty(&self) -> bool {
        self.entries().next().is_none()
    }

    pub fn iter(&self) -> impl Iterator<Item = View<'_>> {
        self.entries().map(move |e| {
            let addr = e.peer.address;
            let wide = self.entries().any(|other| {
                let b = other.peer.address;
                other.token != e.token && b[..2] == addr[..2] && b[5] == addr[5]
            });
            let mut mask = *b"**:**:**:**:**:**";
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            for i in [0, 1, 4, 5] {
                if i != 4 || wide {
                    mask[3 * i] = HEX[usize::from(addr[i] >> 4)];
                    mask[3 * i + 1] = HEX[usize::from(addr[i] & 15)];
                }
            }
            View {
                token: e.token,
                rssi: e.rssi,
                at_us: e.at_us,
                kind: e.name.kind(),
                name: e.name.text(),
                mask,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAST: &[u8] = b"\x09\x08aToMfAsT";
    const SWIFT: &[u8] = b"\x0a\x09ATOMswift";

    fn peer(n: u8) -> Peer {
        Peer {
            address: [0xab, 0x0c, 2, 3, 0xfe, n],
            address_type: 0,
        }
    }

    #[test]
    fn complete_name_wins_and_missing_name_keeps_previous() {
        let mut c = Candidates::default();
        assert!(c.observe(peer(1), -42, 1, FAST, SWIFT));
        assert!(c.observe(peer(1), -61, 2, &[], &[]));
        assert_eq!(c.len(), 1);
        let v = c.iter().next().unwrap();
        assert_eq!((v.token, v.name, v.kind), (1, "ATOMswift", Kind::AtomSwift));
        assert_eq!((v.rssi, v.at_us), (-61, 2));
        assert_eq!(v.masked_address(), "AB:0C:**:**:**:01");
        assert!(c.observe(
            Peer {
                address_type: 1,
                ..peer(1)
            },
            -10,
            3,
            FAST,
            &[]
        ));
        assert_eq!(c.len(), 2);
        assert!(c.iter().all(|v| v.masked_address() == "AB:0C:**:**:FE:01"));
        assert!(c.peer(0).is_none());
        assert_eq!(c.peer(2).unwrap().address_type, 1);
    }

    #[test]
    fn uuid_lists_use_little_endian_and_do_not_require_name() {
        let mut c = Candidates::default();
        let mut b = [0; 20];
        b[..2].copy_from_slice(&[17, 6]);
        b[2..18].copy_from_slice(&SERVICE.to_be_bytes());
        assert!(!c.observe(peer(1), 0, 0, &b, &[]));
        b[2..18].copy_from_slice(&SERVICE.to_le_bytes());
        assert!(c.observe(peer(1), 0, 0, &[], &b));
        assert_eq!(c.iter().next().unwrap().kind, Kind::Family);
        b[1] = 7;
        assert!(c.observe(peer(2), 0, 0, &b, &[]));
        assert_eq!(c.len(), 2);
    }

    #[test]
    fn malformed_fields_cannot_cross_packet_boundary_or_mutate_slots() {
        let mut c = Candidates::default();
        assert!(!c.observe(peer(1), 0, 0, &FAST[..4], &FAST[4..]));
        assert!(!c.observe(
            Peer {
                address_type: 4,
                ..peer(1)
            },
            0,
            0,
            FAST,
            &[]
        ));
        assert!(c.is_empty());
        assert!(c.observe(peer(1), -40, 5, FAST, &[]));
        for bad in [&[0; 32][..], &[2], &[3, 7, 0, 0], &[0, 1]] {
            assert!(!c.observe(peer(1), 0, 6, bad, SWIFT));
            assert!(!c.observe(peer(1), 0, 6, SWIFT, bad));
        }
        let v = c.iter().next().unwrap();
        assert_eq!((v.rssi, v.at_us, v.kind), (-40, 5, Kind::AtomFast));
    }

    #[test]
    fn names_end_on_utf8_boundary_and_ignore_nul_suffix() {
        let mut c = Candidates::default();
        assert!(c.observe(peer(1), 0, 0, b"\x11\x09AtomFast123456\xc3\xa9", &[]));
        assert_eq!(c.iter().next().unwrap().name, "AtomFast123456");
        assert!(c.observe(peer(1), 0, 1, b"\x05\x09A\n\0B", &[]));
        assert_eq!(c.iter().next().unwrap().name, "A?");
    }

    #[test]
    fn eviction_uses_oldest_then_first_and_tokens_never_wrap() {
        let mut c = Candidates::default();
        for n in 1..=8 {
            assert!(c.observe(peer(n), 0, 1, FAST, &[]));
        }
        assert!(c.observe(peer(1), 0, 2, &[], &[]));
        assert!(c.observe(peer(9), 0, 3, FAST, &[]));
        assert!(c.peer(1) == Some(peer(1)));
        assert!(c.peer(2).is_none());
        for n in 10..=255 {
            assert!(c.observe(peer(n), 0, u64::from(n), FAST, &[]));
        }
        assert!(!c.observe(peer(0), 0, 256, FAST, &[]));
        assert!(c.observe(peer(255), -55, 257, &[], &[]));
        assert_eq!(c.len(), 8);
        assert!(c.peer(255) == Some(peer(255)));
    }
}
