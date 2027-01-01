//! Legacy live measurement POST bodies (af08-pairs 131–134, MEAS-1).
//! Authenticate before parsing. Series::new checks UTC availability and the
//! calendar horizon against the actual clock at execution time.
use atomfast_core::measurement::{Plan, Start, Stop};
use serde::{Deserialize, Deserializer};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Command {
    Start(Plan),
    Pause(u64),
    Resume(u64),
    Stop(u64),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Control {
    id: u32,
}

// Defaults apply only to absent members. An explicit JSON null is invalid.
fn present<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(d).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartBody<'a> {
    #[serde(default, deserialize_with = "present")]
    n: Option<u32>,
    #[serde(default, deserialize_with = "present")]
    endless: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    t_s: Option<u32>,
    #[serde(default, deserialize_with = "present")]
    pause_s: Option<u32>,
    #[serde(default, deserialize_with = "present")]
    t_min_s: Option<u32>,
    #[serde(default, deserialize_with = "present")]
    t_max_s: Option<u32>,
    #[serde(default, deserialize_with = "present")]
    delay_s: Option<u32>,
    #[serde(default, deserialize_with = "present")]
    start_at: Option<u32>,
    #[serde(default, deserialize_with = "present")]
    retry_invalid: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    lost_max: Option<u8>,
    #[serde(default, deserialize_with = "present")]
    eps_pct: Option<f64>,
    #[serde(default, borrow, deserialize_with = "present")]
    start_mode: Option<&'a str>,
    #[serde(default, borrow, deserialize_with = "present")]
    stop_mode: Option<&'a str>,
}

impl StartBody<'_> {
    fn plan(self,versioned:bool) -> Option<Plan> {
        let results = match (self.endless, self.n) {
            (Some(true), None | Some(0)) => 0,
            (Some(true), _) | (Some(false), Some(0)) => return None,
            (_, n) => n.unwrap_or(1),
        };
        let start = match (
            self.start_mode.unwrap_or("now"),
            self.delay_s,
            self.start_at,
        ) {
            ("now", None, None) => Start::Now,
            ("delay", Some(delay), None) => Start::Delay(delay),
            ("at", None, Some(at)) if at > 0 => Start::Calendar(i64::from(at) * 1_000_000),
            _ => return None,
        };
        let stop = match self.stop_mode.unwrap_or("time") {
            "time"
                if self.eps_pct.is_none() && self.t_min_s.is_none() && self.t_max_s.is_none() =>
            {
                Stop::Duration(self.t_s.unwrap_or(600))
            }
            "sigma" if (versioned || results == 1) && self.t_s.is_none() => {
                // C2 af_meas_req.h: precision to hundredths of a percent.
                let scaled = self.eps_pct.unwrap_or(1.0) * 100.0;
                let epsilon_x100 = (scaled + 0.5) as u16;
                if !scaled.is_finite() || (scaled - f64::from(epsilon_x100)).abs() > 1e-6 {
                    return None;
                }
                Stop::Target {
                    min_s: self.t_min_s.unwrap_or(10),
                    max_s: self.t_max_s.unwrap_or(3600),
                    epsilon_x100,
                }
            }
            _ => return None,
        };
        let plan = Plan {
            start,
            stop,
            results,
            pause_s: self.pause_s.unwrap_or(0),
            retry_invalid: self.retry_invalid.unwrap_or(true),
            lost_max: self.lost_max.unwrap_or(2),
        };
        plan.required_slots().ok()?;
        Some(plan)
    }
}

pub fn parse(path: &str, body: &[u8]) -> Option<Command> {
    // C2 excludes backslashes. Require a named object, not a positional array.
    if body.contains(&b'\\') || body.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return None;
    }
    if matches!(path,"/api/meas/start"|"/api/v1/meas/start") {
        let input: StartBody<'_> = serde_json::from_slice(body).ok()?;
        return input.plan(path=="/api/v1/meas/start").map(Command::Start);
    }
    let request: Control = serde_json::from_slice(body).ok()?;
    let id = u64::from(request.id);
    if id == 0 {
        return None;
    }
    match path {
        "/api/meas/pause" => Some(Command::Pause(id)),
        "/api/meas/resume" => Some(Command::Resume(id)),
        "/api/meas/stop" => Some(Command::Stop(id)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: &str = "/api/meas/start";

    #[test]
    fn versioned_target_series_does_not_extend_c2(){
        let body=br#"{"n":3,"stop_mode":"sigma","eps_pct":1.25}"#;
        assert_eq!(parse(START,body),None);
        let Some(Command::Start(plan))=parse("/api/v1/meas/start",body) else {panic!()};
        assert_eq!(plan.results,3);
        assert_eq!(plan.stop,Stop::Target{min_s:10,max_s:3600,epsilon_x100:125});
    }
    #[test]
    fn c2_pairs_and_calendar_seconds() {
        let plan = Plan {
            stop: Stop::Duration(60),
            ..Plan::default()
        };
        assert_eq!(
            parse(START, br#"{"n":1,"t_s":60}"#),
            Some(Command::Start(plan))
        );
        assert_eq!(
            parse(
                START,
                br#"{"start_mode":"at","start_at":1700000000,"t_s":60}"#
            ),
            Some(Command::Start(Plan {
                start: Start::Calendar(1_700_000_000_000_000),
                ..plan
            }))
        );
        assert_eq!(
            parse(START, b"{}"),
            Some(Command::Start(Plan {
                stop: Stop::Duration(600),
                ..plan
            }))
        );
        for (path, cmd) in [
            ("/api/meas/pause", Command::Pause(1)),
            ("/api/meas/resume", Command::Resume(1)),
            ("/api/meas/stop", Command::Stop(1)),
        ] {
            assert_eq!(parse(path, br#"{"id":1}"#), Some(cmd));
            for bad in [
                "{}",
                "[1]",
                r#"{"id":0}"#,
                r#"{"id":4294967296}"#,
                r#"{"id":1,"id":1}"#,
                r#"{"id":1,"n":1}"#,
            ] {
                assert_eq!(parse(path, bad.as_bytes()), None);
            }
        }
    }

    #[test]
    fn delayed_sigma_and_continuous_time() {
        assert_eq!(parse(START, br#"{"stop_mode":"sigma","eps_pct":1.15,"start_mode":"delay","delay_s":604800,"lost_max":60,"retry_invalid":false}"#),
            Some(Command::Start(Plan {
                start: Start::Delay(604800),
                stop: Stop::Target { min_s: 10, max_s: 3600, epsilon_x100: 115 },
                retry_invalid: false, lost_max: 60, ..Plan::default()
            })));
        assert_eq!(
            parse(START, br#"{"endless":true,"n":0,"pause_s":5}"#),
            Some(Command::Start(Plan {
                results: 0,
                stop: Stop::Duration(600),
                pause_s: 5,
                ..Plan::default()
            }))
        );
    }

    #[test]
    fn reject_invalid_ambiguous_or_unsupported_starts() {
        for text in [
            "",
            "[]",
            "{}{}",
            r#"{"x":1}"#,
            r#"{"n":1,"n":2}"#,
            r#"{"n":null}"#,
            r#"{"start_mode":null}"#,
            r#"{"retry_invalid":1}"#,
            r#"{"n":1001}"#,
            r#"{"start_mode":"history"}"#,
            r#"{"start_mode":"delay"}"#,
            r#"{"start_mode":"at","start_at":10,"delay_s":1}"#,
            r#"{"start_mode":"now","start_at":10}"#,
            r#"{"delay_s":1}"#,
            r#"{"start_mode":"delay","delay_s":604801}"#,
            r#"{"start_mode":"at","start_at":4294967296}"#,
            r#"{"n":2,"endless":true}"#,
            r#"{"endless":false,"n":0}"#,
            r#"{"t_s":9}"#,
            r#"{"pause_s":3600001}"#,
            r#"{"lost_max":61}"#,
            r#"{"stop_mode":"sigma","n":2,"eps_pct":1}"#,
            r#"{"stop_mode":"sigma","t_s":10}"#,
            r#"{"eps_pct":1}"#,
            r#"{"stop_mode":"sigma","eps_pct":1.111}"#,
            r#"{"stop_mode":"sigma","eps_pct":0.09}"#,
            r#"{"stop_mode":"sigma","t_min_s":11,"t_max_s":10}"#,
            r#"{"file_store":true}"#,
            r#"{"name":"ignored"}"#,
        ] {
            assert_eq!(parse(START, text.as_bytes()), None);
        }
        assert_eq!(parse("/api/meas/delete", br#"{"id":1}"#), None);
    }
}
