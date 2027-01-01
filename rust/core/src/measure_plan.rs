//! M1 plan checkpoint only (storage.md 307), not the transport encoding.
//! The enclosing pages supply CRC protection. All integers are little-endian.
//! 0..8 magic, version, length; 8..24 key; 24..28 start/stop tags, retry,
//! lost limit; 28..36 results and pause; 36..40 reserved; 40..48 start
//! argument; 48..58 duration or target parameters; 58..80 reserved.

use crate::measurement::{Plan, Start, Stop};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SavedPlan {
    pub id: u64,
    pub revision: u64,
    pub plan: Plan,
}

impl SavedPlan {
    pub fn encode(self) -> Option<[u8; 80]> {
        let p = self.plan;
        p.required_slots().ok()?;
        if self.id == 0 || self.revision == 0 {
            return None;
        }
        let mut b = [0; 80];
        b[..4].copy_from_slice(b"M1PL");
        b[4..6].copy_from_slice(&1u16.to_le_bytes());
        b[6..8].copy_from_slice(&80u16.to_le_bytes());
        b[8..16].copy_from_slice(&self.id.to_le_bytes());
        b[16..24].copy_from_slice(&self.revision.to_le_bytes());
        let (tag, arg) = match p.start {
            Start::Now => (0, 0),
            Start::Delay(seconds) => (1, u64::from(seconds)),
            Start::Calendar(utc) => (2, utc as u64),
            // Series::new requires end_us strictly later than a u64 start.
            Start::History { end_us: 0 } => return None,
            Start::History { end_us } => (3, end_us),
        };
        b[24] = tag;
        b[40..48].copy_from_slice(&arg.to_le_bytes());
        match p.stop {
            Stop::Duration(seconds) => {
                b[25] = 0;
                b[48..52].copy_from_slice(&seconds.to_le_bytes());
            }
            Stop::Target {
                min_s,
                max_s,
                epsilon_x100,
            } => {
                b[25] = 1;
                b[48..52].copy_from_slice(&min_s.to_le_bytes());
                b[52..56].copy_from_slice(&max_s.to_le_bytes());
                b[56..58].copy_from_slice(&epsilon_x100.to_le_bytes());
            }
            Stop::HistoryEnd => b[25] = 2,
        }
        b[26] = u8::from(p.retry_invalid);
        b[27] = p.lost_max;
        b[28..32].copy_from_slice(&p.results.to_le_bytes());
        b[32..36].copy_from_slice(&p.pause_s.to_le_bytes());
        Some(b)
    }

    pub fn decode(b: &[u8; 80]) -> Option<Self> {
        let arg = u64::from_le_bytes(b[40..48].try_into().ok()?);
        let start = match b[24] {
            0 => Start::Now,
            1 => Start::Delay(u32::try_from(arg).ok()?),
            2 => Start::Calendar(arg as i64),
            3 => Start::History { end_us: arg },
            _ => return None,
        };
        let seconds = u32::from_le_bytes(b[48..52].try_into().ok()?);
        let stop = match b[25] {
            0 => Stop::Duration(seconds),
            1 => Stop::Target {
                min_s: seconds,
                max_s: u32::from_le_bytes(b[52..56].try_into().ok()?),
                epsilon_x100: u16::from_le_bytes(b[56..58].try_into().ok()?),
            },
            2 => Stop::HistoryEnd,
            _ => return None,
        };
        let saved = Self {
            id: u64::from_le_bytes(b[8..16].try_into().ok()?),
            revision: u64::from_le_bytes(b[16..24].try_into().ok()?),
            plan: Plan {
                start,
                stop,
                results: u32::from_le_bytes(b[28..32].try_into().ok()?),
                pause_s: u32::from_le_bytes(b[32..36].try_into().ok()?),
                retry_invalid: b[26] == 1,
                lost_max: b[27],
            },
        };
        // Also checks magic, version, length, boolean, inactive union bytes
        // and all reserved space without a second layout definition.
        (saved.encode()?.as_slice() == b).then_some(saved)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(plan: Plan) -> SavedPlan {
        SavedPlan {
            id: 0x0807_0605_0403_0201,
            revision: u64::MAX,
            plan,
        }
    }

    fn history(end_us: u64) -> Plan {
        Plan {
            start: Start::History { end_us },
            stop: Stop::HistoryEnd,
            retry_invalid: false,
            ..Plan::default()
        }
    }

    #[test]
    fn round_trip_all_modes_and_full_width_arguments() {
        for start in [
            Start::Now,
            Start::Delay(604800),
            Start::Calendar(i64::MIN),
            Start::Calendar(i64::MAX),
        ] {
            for stop in [
                Stop::Duration(10),
                Stop::Target {
                    min_s: 1,
                    max_s: 3600000,
                    epsilon_x100: 5000,
                },
            ] {
                let s = saved(Plan {
                    start,
                    stop,
                    results: 1000,
                    pause_s: 3600000,
                    lost_max: 60,
                    retry_invalid: true,
                });
                let b = s.encode().unwrap();
                assert_eq!(b[8..16], [1, 2, 3, 4, 5, 6, 7, 8]);
                assert_eq!(SavedPlan::decode(&b), Some(s));
            }
        }
        for p in [
            history(u64::MAX),
            Plan {
                results: 0,
                ..Plan::default()
            },
        ] {
            let s = saved(p);
            assert_eq!(SavedPlan::decode(&s.encode().unwrap()), Some(s));
        }
    }

    #[test]
    fn reject_aliases_and_reserved_bytes() {
        let s = saved(Plan {
            stop: Stop::Duration(60),
            ..Plan::default()
        });
        let b = s.encode().unwrap();
        assert_eq!(&b[..8], b"M1PL\x01\x00\x50\x00");
        for i in (0..8).chain(36..48).chain(52..80) {
            let mut bad = b;
            bad[i] ^= 1;
            assert_eq!(SavedPlan::decode(&bad), None, "offset {i}");
        }
        for (i, value) in [(24, 4), (25, 3), (26, 2), (27, 61), (48, 9)] {
            let mut bad = b;
            bad[i] = value;
            assert_eq!(SavedPlan::decode(&bad), None);
        }
        let mut bad = saved(history(1)).encode().unwrap();
        bad[48] = 1;
        assert_eq!(SavedPlan::decode(&bad), None);
    }

    #[test]
    fn reject_invalid_keys_and_inconsistent_plans() {
        let s = saved(Plan::default());
        assert!(SavedPlan { id: 0, ..s }.encode().is_none());
        assert!(SavedPlan { revision: 0, ..s }.encode().is_none());
        for p in [
            history(0),
            Plan {
                retry_invalid: true,
                ..history(1)
            },
            Plan {
                start: Start::Now,
                ..history(1)
            },
            Plan {
                results: 1001,
                ..s.plan
            },
            Plan {
                start: Start::Delay(0),
                ..s.plan
            },
            Plan {
                stop: Stop::Target {
                    min_s: 1,
                    max_s: 10,
                    epsilon_x100: 9,
                },
                ..s.plan
            },
        ] {
            assert!(saved(p).encode().is_none());
        }
        let mut b = saved(Plan {
            start: Start::Delay(1),
            ..s.plan
        })
        .encode()
        .unwrap();
        b[44] = 1;
        assert!(SavedPlan::decode(&b).is_none());
    }
}
