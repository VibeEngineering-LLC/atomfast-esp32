//! POST /api/connect body only. The caller checks access before parsing.
use crate::network::Station;
use serde::{de, Deserialize};

pub(crate) struct Field<const N: usize> {
    bytes: [u8; N],
    len: usize,
}

impl<const N: usize> Default for Field<N> {
    fn default() -> Self {
        Self {
            bytes: [0; N],
            len: 0,
        }
    }
}

impl<const N: usize> Field<N> {
    pub(crate) fn get(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

impl<'de, const N: usize> Deserialize<'de> for Field<N> {
    fn deserialize<D: de::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Text<const M: usize>;
        impl<'de, const M: usize> de::Visitor<'de> for Text<M> {
            type Value = Field<M>;

            fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str("a bounded string")
            }

            fn visit_str<E: de::Error>(self, s: &str) -> Result<Self::Value, E> {
                let mut bytes = [0; M];
                bytes
                    .get_mut(..s.len())
                    .ok_or_else(|| E::custom("field too long"))?
                    .copy_from_slice(s.as_bytes());
                Ok(Field {
                    bytes,
                    len: s.len(),
                })
            }
        }
        deserializer.deserialize_str(Text::<N>)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Body {
    ssid: Field<32>,
    #[serde(default)]
    pass: Field<64>,
}

// Keep Deserialize private so callers cannot bypass Station validation.
pub struct Request(Body);

impl Request {
    pub fn credentials(&self) -> Station<'_> {
        Station::new(self.0.ssid.get(), self.0.pass.get()).expect("validated station")
    }
}

pub fn parse(body: &[u8]) -> Option<Request> {
    // A derived struct can otherwise deserialize from a positional array.
    if body.len() > 512 || body.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return None;
    }
    let data: Body = serde_json::from_slice(body).ok()?;
    Station::new(data.ssid.get(), data.pass.get())?;
    Some(Request(data))
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::format;

    #[test]
    fn absent_and_empty_pass_are_open_networks() {
        for body in [r#"{"ssid":"x"}"#, r#"{"pass":"","ssid":"x"}"#] {
            let request = parse(body.as_bytes()).unwrap();
            assert!(request.credentials().ssid() == b"x");
            assert_eq!(request.credentials().passphrase_len(), 0);
        }
    }

    #[test]
    fn ssid_bound_is_in_decoded_utf8_bytes() {
        let name = "я".repeat(16);
        let body = format!(r#"{{"ssid":"{name}"}}"#);
        let request = parse(body.as_bytes()).unwrap();
        assert!(request.credentials().ssid() == name.as_bytes());
        assert!(parse(format!(r#"{{"ssid":"{name}x"}}"#).as_bytes()).is_none());
        let escaped = parse(br#"{"ssid":"\u044f"}"#).unwrap();
        assert!(escaped.credentials().ssid() == "я".as_bytes());
    }

    #[test]
    fn station_validates_passphrase_and_hex_key() {
        for (ch, n, accepted) in [
            ("x", 7, false),
            (" ", 8, true),
            ("~", 63, true),
            ("x", 64, false),
            ("F", 64, true),
            ("a", 65, false),
            ("я", 8, false),
        ] {
            let body = format!(r#"{{"ssid":"s","pass":"{}"}}"#, ch.repeat(n));
            let request = parse(body.as_bytes());
            assert_eq!(request.is_some(), accepted);
            if let Some(r) = request {
                assert_eq!(r.credentials().passphrase_len(), n);
            }
        }
    }

    #[test]
    fn reject_noncanonical_objects_and_invalid_fields() {
        for text in [
            "",
            "{}",
            "null",
            r#"["s",""]"#,
            r#"{"ssid":""}"#,
            r#"{"ssid":"x\u0000"}"#,
            r#"{"ssid":null}"#,
            r#"{"ssid":1}"#,
            r#"{"ssid":"x","pass":null}"#,
            r#"{"ssid":"x","pass":false}"#,
            r#"{"ssid":"x","pass":"1234567\n"}"#,
            r#"{"ssid":"x","extra":0}"#,
            r#"{"ssid":"x","ssid":"x"}"#,
            r#"{"ssid":"x","pass":"","\u0070ass":""}"#,
            r#"{"ssid":"x"}{}"#,
        ] {
            assert!(parse(text.as_bytes()).is_none());
        }
    }

    #[test]
    fn bound_includes_whitespace() {
        let mut body = [b' '; 513];
        let object = br#"{"ssid":"x"}"#;
        body[..object.len()].copy_from_slice(object);
        assert!(parse(&body[..512]).is_some());
        assert!(parse(&body).is_none());
    }
}
