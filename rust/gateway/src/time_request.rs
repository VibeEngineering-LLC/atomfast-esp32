//! C2 POST /api/time (pair 151). The caller authenticates the request,
//! supplies the complete body and verifies any subsequent clock change.
use serde::Deserialize;

const RANGE: core::ops::RangeInclusive<i64> = 1_700_000_000_000..=4_102_444_800_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Request {
    pub epoch_ms: i64,
    pub manual: bool,
}

pub fn parse(body: &[u8]) -> Option<Request> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Body {
        epoch_ms: i64,
        #[serde(default)]
        manual: bool,
    }

    // C2 reserves the final byte of its 128-byte buffer for NUL. Reject
    // oversized bodies rather than parsing a prefix, and exclude arrays.
    if body.len() >= 128 || body.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return None;
    }
    let Body { epoch_ms, manual } = serde_json::from_slice(body).ok()?;
    RANGE
        .contains(&epoch_ms)
        .then_some(Request { epoch_ms, manual })
}

impl Request {
    pub fn accept(&self, sntp: bool, current_ms: Option<i64>) -> bool {
        if sntp || !RANGE.contains(&self.epoch_ms) {
            return false;
        }
        // web_server.c passes whole seconds to net_time_should_accept:
        // 5999 ms still means 5 s, so the first accepted delta is 6000 ms.
        self.manual || current_ms.is_none_or(|now| self.epoch_ms.abs_diff(now) / 1000 > 5)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pair_151_and_first_clock_source() {
        let manual = parse(br#"{"epoch_ms":1700000000000,"manual":true}"#).unwrap();
        let auto = parse(br#"{"epoch_ms":1700000000000}"#).unwrap();
        assert!(manual.manual && !auto.manual);
        for req in [manual, auto] {
            assert!(!req.accept(true, None));
            assert!(!req.accept(true, Some(0)));
            assert!(req.accept(false, None));
        }
        assert!(manual.accept(false, Some(manual.epoch_ms)));
        assert!(!auto.accept(false, Some(auto.epoch_ms)));
    }

    #[test]
    fn automatic_threshold_uses_whole_seconds_in_both_directions() {
        let r = parse(br#"{"manual":false,"epoch_ms":1800000000000}"#).unwrap();
        for sign in [-1, 1] {
            for (ms, expected) in [(5000, false), (5001, false), (5999, false), (6000, true)] {
                assert_eq!(r.accept(false, Some(r.epoch_ms + sign * ms)), expected);
            }
        }
        assert!(r.accept(false, Some(i64::MIN)));
        assert!(r.accept(false, Some(i64::MAX)));
    }

    #[test]
    fn inclusive_epoch_and_body_bounds() {
        assert_eq!(
            parse(br#"{"epoch_ms":4102444800000}"#).unwrap().epoch_ms,
            4_102_444_800_000
        );
        let mut body = [b' '; 128];
        let object = br#"{"epoch_ms":1700000000000}"#;
        body[..object.len()].copy_from_slice(object);
        assert!(parse(&body[..127]).is_some());
        assert!(parse(&body).is_none());
        assert!(!Request {
            epoch_ms: 0,
            manual: true
        }
        .accept(false, None));
    }

    #[test]
    fn reject_ambiguous_or_invalid_bodies() {
        for body in [
            "",
            "{}",
            "[1700000000000]",
            r#"{"manual":true}"#,
            r#"{"epoch_ms":1699999999999}"#,
            r#"{"epoch_ms":4102444800001}"#,
            r#"{"epoch_ms":9223372036854775808}"#,
            r#"{"epoch_ms":1700000000000.0}"#,
            r#"{"epoch_ms":1.7e12}"#,
            r#"{"epoch_ms":"1700000000000"}"#,
            r#"{"epoch_ms":null}"#,
            r#"{"epoch_ms":1700000000000,"manual":null}"#,
            r#"{"epoch_ms":1700000000000,"manual":1}"#,
            r#"{"epoch_ms":1700000000000,"unknown":0}"#,
            r#"{"epoch_ms":1700000000000,"epoch_ms":1700000000001}"#,
            r#"{"epoch_ms":1700000000000,"manual":false,"\u006danual":true}"#,
            r#"{"epoch_ms":1700000000000}{}"#,
        ] {
            assert_eq!(parse(body.as_bytes()), None);
        }
    }
}
