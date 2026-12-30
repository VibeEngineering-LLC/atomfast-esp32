//! C2 BLE POST command bodies. The caller checks method and CSRF first.

use crate::gatt::Peer;
use serde::{de, Deserialize};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Request {
    Cancel,
    Forget,
    Rescan {
        replace: bool,
    },
    Select {
        gen: u32,
        tok: u8,
        confirm_clear: bool,
    },
    Manual {
        peer: Peer,
        confirm_clear: bool,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Cancel {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Forget {
    confirm: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rescan {
    replace: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Select {
    gen: u32,
    tok: u8,
    #[serde(default)]
    confirm_clear: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manual {
    #[serde(deserialize_with = "address")]
    addr: [u8; 6],
    atype: u8,
    #[serde(default)]
    confirm_clear: bool,
}

fn parse_address(text: &str) -> Option<[u8; 6]> {
    let b = text.as_bytes();
    let stride = match b.len() {
        12 => 2,
        17 if matches!(b[2], b':' | b'-') => 3,
        _ => return None,
    };
    let mut addr = [0; 6];
    for (i, octet) in addr.iter_mut().enumerate() {
        let pos = i * stride;
        if stride == 3 && i != 0 && b[pos - 1] != b[2] {
            return None;
        }
        let hi = char::from(b[pos]).to_digit(16)?;
        let lo = char::from(b[pos + 1]).to_digit(16)?;
        *octet = ((hi << 4) | lo) as u8;
    }
    Some(addr)
}

// Accept decoded JSON strings, including escaped separators, without retaining
// a reference to the JSON parser's temporary string buffer.
fn address<'de, D: de::Deserializer<'de>>(deserializer: D) -> Result<[u8; 6], D::Error> {
    struct Address;
    impl<'de> de::Visitor<'de> for Address {
        type Value = [u8; 6];

        fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            f.write_str("a six-octet BLE address")
        }

        fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
            parse_address(v).ok_or_else(|| E::custom("invalid BLE address"))
        }
    }
    deserializer.deserialize_str(Address)
}

pub fn parse(path: &str, body: &[u8]) -> Option<Request> {
    if path == "/api/ble/cancel" && body.is_empty() {
        return Some(Request::Cancel);
    }
    // Derived struct deserializers can also accept positional arrays.
    // These routes require named fields in a single JSON object.
    if body.len() >= 256 || body.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return None;
    }
    match path {
        "/api/ble/cancel" if body.len() < 64 => {
            serde_json::from_slice::<Cancel>(body).ok()?;
            Some(Request::Cancel)
        }
        "/api/ble/forget" => {
            let cmd: Forget = serde_json::from_slice(body).ok()?;
            cmd.confirm.then_some(Request::Forget)
        }
        "/api/ble/rescan" => {
            let cmd: Rescan = serde_json::from_slice(body).ok()?;
            Some(Request::Rescan {
                replace: cmd.replace,
            })
        }
        "/api/ble/select" => {
            let Select {
                gen,
                tok,
                confirm_clear,
            } = serde_json::from_slice(body).ok()?;
            (gen <= i32::MAX as u32 && tok != 0).then_some(Request::Select {
                gen,
                tok,
                confirm_clear,
            })
        }
        "/api/ble/manual" => {
            let Manual {
                addr,
                atype,
                confirm_clear,
            } = serde_json::from_slice(body).ok()?;
            (atype <= 1).then_some(Request::Manual {
                peer: Peer {
                    address: addr,
                    address_type: atype,
                },
                confirm_clear,
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CANCEL: &str = "/api/ble/cancel";
    const FORGET: &str = "/api/ble/forget";
    const RESCAN: &str = "/api/ble/rescan";
    const SELECT: &str = "/api/ble/select";
    const MANUAL: &str = "/api/ble/manual";

    #[test]
    fn exact_paths_and_body_limits() {
        let mut buf = [b' '; 256];
        buf[..2].copy_from_slice(b"{}");
        assert!(parse(CANCEL, b"") == Some(Request::Cancel));
        assert!(parse(CANCEL, &buf[..63]) == Some(Request::Cancel));
        assert!(parse(CANCEL, &buf[..64]).is_none());
        assert!(parse(CANCEL, br#"{"confirm":true}"#).is_none());
        let cmd = br#"{"replace":false}"#;
        buf[..cmd.len()].copy_from_slice(cmd);
        assert!(parse(RESCAN, &buf[..255]) == Some(Request::Rescan { replace: false }));
        assert!(parse(RESCAN, &buf).is_none());
        assert!(parse("/api/ble/rescan/", cmd).is_none());
        assert!(parse(RESCAN, b"").is_none());
        assert!(parse(RESCAN, b"[true]").is_none());
        assert!(parse(RESCAN, br#"{"replace":true}{}"#).is_none());
        assert!(parse(RESCAN, br#"{"replace":null}"#).is_none());
        assert!(parse(FORGET, br#"{"confirm":true}"#) == Some(Request::Forget));
        for body in [
            r#"{"confirm":false}"#,
            r#"{"confirm":null}"#,
            r#"{"confirm":true,"confirm":false}"#,
            "{}",
        ] {
            assert!(parse(FORGET, body.as_bytes()).is_none());
        }
    }

    #[test]
    fn strict_selection_fields() {
        assert!(
            parse(SELECT, br#"{"gen":0,"tok":1}"#)
                == Some(Request::Select {
                    gen: 0,
                    tok: 1,
                    confirm_clear: false
                })
        );
        assert!(
            parse(
                SELECT,
                br#"{"gen":2147483647,"tok":255,"confirm_clear":true}"#
            ) == Some(Request::Select {
                gen: 2147483647,
                tok: 255,
                confirm_clear: true
            })
        );
        for body in [
            r#"{"gen":2147483648,"tok":1}"#,
            r#"{"gen":-1,"tok":1}"#,
            r#"{"gen":1,"tok":0}"#,
            r#"{"gen":1,"tok":256}"#,
            r#"{"gen":1,"tok":1.5}"#,
            r#"{"gen":1,"tok":1,"confirm_clear":null}"#,
            r#"{"gen":1,"tok":1,"tok":1}"#,
            r#"{"gen":1,"tok":1,"\u0074ok":2}"#,
            r#"{"gen":1,"tok":1,"extra":false}"#,
        ] {
            assert!(parse(SELECT, body.as_bytes()).is_none());
        }
    }

    #[test]
    fn manual_address_in_display_order() {
        let peer = Peer {
            address: [0xab, 0x01, 0x02, 0x03, 0x04, 0xcd],
            address_type: 1,
        };
        for body in [
            r#"{"addr":"ab01020304CD","atype":1}"#,
            r#"{"addr":"AB:01:02:03:04:cD","atype":1}"#,
            r#"{"addr":"aB-01-02-03-04-Cd","atype":1}"#,
            r#"{"addr":"AB\u003a01:02:03:04:CD","atype":1}"#,
        ] {
            assert!(
                parse(MANUAL, body.as_bytes())
                    == Some(Request::Manual {
                        peer,
                        confirm_clear: false
                    })
            );
        }
        assert!(
            parse(
                MANUAL,
                br#"{"addr":"ab01020304cd","atype":0,"confirm_clear":true}"#
            ) == Some(Request::Manual {
                peer: Peer {
                    address_type: 0,
                    ..peer
                },
                confirm_clear: true
            })
        );
        for body in [
            r#"{"addr":"ab:01:02-03:04:cd","atype":1}"#,
            r#"{"addr":"ab01020304cg","atype":1}"#,
            r#"{"addr":"ab01020304c","atype":1}"#,
            r#"{"addr":"ab01020304cd\u0000","atype":1}"#,
            r#"{"addr":"ab01020304cd","atype":2}"#,
            r#"{"addr":"ab01020304cd","atype":0.5}"#,
            r#"{"addr":"ab01020304cd","atype":0,"confirm_clear":null}"#,
            r#"{"addr":null,"atype":0}"#,
        ] {
            assert!(parse(MANUAL, body.as_bytes()).is_none());
        }
    }
}
