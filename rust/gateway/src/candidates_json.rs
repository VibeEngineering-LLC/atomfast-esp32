//! C2 GET /api/ble/cands. Serialize an immutable snapshot without allocation.

use crate::{
    candidates::{Candidates, Kind},
    gatt::Peer,
};
use core::fmt::{self, Write};

pub struct Snapshot<'a> {
    pub state: &'static str,
    pub epoch: u32,
    pub elapsed_ms: u32,
    pub now_us: u64,
    pub target: Option<Peer>,
    pub connected: Option<Peer>,
    pub list: Option<&'a Candidates>,
    pub error: Option<&'static str>,
    pub note: Option<&'static str>,
    pub lost_s: u32,
}

struct Output<'a> {
    dst: Option<&'a mut [u8]>,
    len: usize,
}

impl Write for Output<'_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let end = self.len.checked_add(text.len()).ok_or(fmt::Error)?;
        if let Some(dst) = &mut self.dst {
            dst.get_mut(self.len..end)
                .ok_or(fmt::Error)?
                .copy_from_slice(text.as_bytes());
        }
        self.len = end;
        Ok(())
    }
}

fn string(out: &mut Output<'_>, value: Option<&str>) -> fmt::Result {
    let Some(text) = value else {
        return out.write_str("null");
    };
    out.write_char('"')?;
    for c in text.chars() {
        match c {
            '"' => out.write_str("\\\"")?,
            '\\' => out.write_str("\\\\")?,
            '\0'..='\x1f' => out.write_char('?')?,
            _ => out.write_char(c)?,
        }
    }
    out.write_char('"')
}

fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Family => "family",
        Kind::AtomFast => "atomfast",
        Kind::AtomSwift => "atomswift",
    }
}

fn device(out: &mut Output<'_>, peer: Option<Peer>, list: Option<&Candidates>) -> fmt::Result {
    let Some(peer) = peer else {
        return out.write_str("null");
    };
    let (name, kind) = list
        .and_then(|table| table.iter().find(|v| table.peer(v.token) == Some(peer)))
        .map(|v| (v.name, v.kind))
        .unwrap_or(("", Kind::Family));
    let a = peer.address;
    write!(
        out,
        "{{\"addr\":\"{:02X}:{:02X}:**:**:**:{:02X}\",\"name\":",
        a[0], a[1], a[5]
    )?;
    string(out, Some(name))?;
    write!(out, ",\"kind\":\"{}\"}}", kind_name(kind))
}

fn serialize(s: &Snapshot<'_>, out: &mut Output<'_>) -> fmt::Result {
    let active = s.state == "scan";
    let elapsed = if active { s.elapsed_ms } else { 0 };
    let lost = if s.state == "wait" { s.lost_s } else { 0 };
    out.write_str("{\"state\":")?;
    string(out, Some(s.state))?;
    write!(out, ",\"gen\":{},\"max\":8,\"scan\":{{\"active\":{active},\"elapsed_ms\":{elapsed},\"limit_ms\":20000}},\"tgt\":", s.epoch)?;
    device(out, s.target, s.list)?;
    out.write_str(",\"conn\":")?;
    device(out, s.connected, s.list)?;
    out.write_str(",\"cands\":[")?;
    if let Some(table) = s.list {
        for (index, v) in table.iter().enumerate() {
            if index != 0 {
                out.write_char(',')?;
            }
            // C2 compares the six address bytes for this display flag only.
            let peer = table.peer(v.token).ok_or(fmt::Error)?;
            let is_target = s.target.is_some_and(|t| t.address == peer.address);
            let age = (s.now_us / 1000)
                .saturating_sub(v.at_us / 1000)
                .min(u64::from(u32::MAX));
            write!(out, "{{\"tok\":{},\"name\":", v.token)?;
            string(out, Some(v.name))?;
            write!(out, ",\"kind\":\"{}\",\"rssi\":{},\"addr\":\"{}\",\"age_ms\":{age},\"is_tgt\":{is_target}}}", kind_name(v.kind), v.rssi, v.masked_address())?;
        }
    }
    out.write_str("],\"err\":")?;
    string(out, s.error)?;
    out.write_str(",\"note\":")?;
    string(out, s.note)?;
    write!(out, ",\"lost_s\":{lost}}}")
}

/// Returns the exact UTF-8 length without a terminator. On insufficient space
/// leave the caller's buffer untouched, even if the last character did not fit.
pub fn render(s: &Snapshot<'_>, dst: &mut [u8]) -> Option<usize> {
    let mut count = Output { dst: None, len: 0 };
    serialize(s, &mut count).ok()?;
    let mut out = Output {
        dst: Some(dst.get_mut(..count.len)?),
        len: 0,
    };
    serialize(s, &mut out).ok()?;
    Some(out.len)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PEER: Peer = Peer {
        address: [0xab, 1, 2, 3, 0xcd, 5],
        address_type: 1,
    };
    const EMPTY: Snapshot<'static> = Snapshot {
        state: "scan",
        epoch: 7,
        elapsed_ms: 123,
        now_us: 3000,
        target: None,
        connected: None,
        list: None,
        error: None,
        note: None,
        lost_s: 98,
    };

    #[test]
    fn exact_fit_and_no_partial_response() {
        let expected = br#"{"state":"scan","gen":7,"max":8,"scan":{"active":true,"elapsed_ms":123,"limit_ms":20000},"tgt":null,"conn":null,"cands":[],"err":null,"note":null,"lost_s":0}"#;
        let mut buf = [0xa5; 256];
        for n in [0, 1, expected.len() - 1] {
            assert_eq!(render(&EMPTY, &mut buf[..n]), None);
            assert_eq!(buf, [0xa5; 256]);
        }
        assert_eq!(
            render(&EMPTY, &mut buf[..expected.len()]),
            Some(expected.len())
        );
        assert_eq!(&buf[..expected.len()], expected);
        assert_eq!(buf[expected.len()], 0xa5);
    }

    #[test]
    fn wait_uses_only_masked_addresses_and_escapes_text() {
        let mut table = Candidates::default();
        assert!(table.observe(PEER, -50, 1999, b"\x0b\x09AtomFast\"\\", &[]));
        let other = Peer {
            address: [0xab, 1, 2, 4, 0xef, 5],
            ..PEER
        };
        assert!(table.observe(other, -60, 3000, b"\x0a\x08AtomSwift", &[]));
        let s = Snapshot {
            state: "wait",
            target: Some(PEER),
            connected: Some(Peer {
                address_type: 2,
                ..PEER
            }),
            list: Some(&table),
            error: Some("x\n\""),
            note: Some("тест\\"),
            ..EMPTY
        };
        let mut buf = [0; 1024];
        let n = render(&s, &mut buf).unwrap();
        let text = core::str::from_utf8(&buf[..n]).unwrap();
        assert!(text.contains(r#""active":false,"elapsed_ms":0"#));
        assert!(text.contains(
            r#""tgt":{"addr":"AB:01:**:**:**:05","name":"AtomFast\"\\","kind":"atomfast"}"#
        ));
        assert!(text.contains(r#""conn":{"addr":"AB:01:**:**:**:05","name":"","kind":"family"}"#));
        assert!(text.contains(
            r#""rssi":-50,"addr":"AB:01:**:**:CD:05","age_ms":2,"is_tgt":true},{"tok":2"#
        ));
        assert!(text.contains(
            r#""kind":"atomswift","rssi":-60,"addr":"AB:01:**:**:EF:05","age_ms":0,"is_tgt":false}"#
        ));
        assert!(text.ends_with(r#""err":"x?\"","note":"тест\\","lost_s":98}"#));
        assert!(!text.contains("AB:01:02"));
    }
}
