//! Nonblocking Wi-Fi recovery. The owner reports actual station IP and AP
//! state on every tick. Recreate Recovery when saved credentials change.
//! Times are monotonic microseconds within a single boot.
const SECOND: u64 = 1_000_000;
const RETRY: u64 = 10 * SECOND;
const FALLBACK: u64 = 60 * SECOND;
const WARNING: u64 = 45 * SECOND;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    Idle,
    Connect,
    EnableAp,
    Warn,
    DisableAp,
}

pub struct Recovery {
    configured: bool,
    offline_since: Option<u64>,
    last_connect: Option<u64>,
    warned_at: Option<u64>,
    requested_ap: bool,
}

impl Recovery {
    pub fn new(now: u64, configured: bool) -> Self {
        Self {
            configured,
            offline_since: Some(now),
            last_connect: None,
            warned_at: None,
            requested_ap: false,
        }
    }

    /// The warning remains current until AP shutdown is observed or IP is lost.
    pub fn closing(&self) -> bool {
        self.warned_at.is_some()
    }

    pub fn step(&mut self, now: u64, online: bool, ap_enabled: bool) -> Action {
        if !self.configured {
            return if ap_enabled {
                Action::Idle
            } else {
                Action::EnableAp
            };
        }

        if online {
            self.offline_since = None;
            self.last_connect = None;
            self.requested_ap = false;
            if !ap_enabled {
                self.warned_at = None;
                return Action::Idle;
            }
            return match self.warned_at {
                None => {
                    self.warned_at = Some(now);
                    Action::Warn
                }
                Some(t) if now.saturating_sub(t) >= WARNING => Action::DisableAp,
                Some(_) => Action::Idle,
            };
        }

        self.warned_at = None;
        let since = *self.offline_since.get_or_insert(now);
        let need_ap = !ap_enabled && now.saturating_sub(since) >= FALLBACK;
        // Give the first fallback request priority at 60 s. A failed AP start
        // must not suppress subsequent attempts to obtain a station IP.
        if need_ap && !self.requested_ap {
            self.requested_ap = true;
            return Action::EnableAp;
        }
        self.requested_ap = need_ap;
        if self
            .last_connect
            .is_none_or(|t| now.saturating_sub(t) >= RETRY)
        {
            self.last_connect = Some(now);
            return Action::Connect;
        }
        if need_ap {
            Action::EnableAp
        } else {
            Action::Idle
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_without_credentials_never_attempts_station_connection() {
        let mut r = Recovery::new(4, false);
        assert_eq!(r.step(4, false, false), Action::EnableAp);
        assert_eq!(r.step(5, false, true), Action::Idle);
        assert_eq!(r.step(90 * SECOND, false, true), Action::Idle);
        assert_eq!(r.step(91 * SECOND, false, false), Action::EnableAp);
        assert!(!r.closing());
    }

    #[test]
    fn retries_continue_when_ap_is_due_even_if_enable_fails() {
        let start = 1234;
        let mut r = Recovery::new(start, true);
        for n in 0..6 {
            let t = start + n * 10 * SECOND;
            assert_eq!(r.step(t, false, false), Action::Connect);
            assert_eq!(r.step(t + 10 * SECOND - 1, false, false), Action::Idle);
        }
        let due = start + 60 * SECOND;
        assert_eq!(r.step(due, false, false), Action::EnableAp);
        assert_eq!(r.step(due + 1, false, false), Action::Connect);
        assert_eq!(r.step(due + 2, false, false), Action::EnableAp);
        assert_eq!(r.step(due + 3, false, true), Action::Idle);
        assert_eq!(r.step(due + 10 * SECOND + 1, false, true), Action::Connect);
    }

    #[test]
    fn interruption_cancels_warning_and_restoration_starts_full_new_period() {
        let mut r = Recovery::new(0, true);
        assert_eq!(r.step(0, true, true), Action::Warn);
        assert!(r.closing());
        assert_eq!(r.step(45 * SECOND - 1, true, true), Action::Idle);
        assert_eq!(r.step(45 * SECOND, false, true), Action::Connect);
        assert!(!r.closing());
        assert_eq!(r.step(46 * SECOND, true, true), Action::Warn);
        assert_eq!(r.step(91 * SECOND - 1, true, true), Action::Idle);
        assert_eq!(r.step(91 * SECOND, true, true), Action::DisableAp);
        assert!(r.closing());
        assert_eq!(r.step(91 * SECOND + 1, true, true), Action::DisableAp);
        assert_eq!(r.step(91 * SECOND + 2, true, false), Action::Idle);
        assert!(!r.closing());
    }

    #[test]
    fn each_outage_has_its_own_deadline_without_timestamp_wrap() {
        let mut r = Recovery::new(0, true);
        assert_eq!(r.step(0, false, false), Action::Connect);
        assert_eq!(r.step(59 * SECOND, true, false), Action::Idle);
        let t = u64::MAX - 60 * SECOND;
        assert_eq!(r.step(t, false, false), Action::Connect);
        assert_eq!(r.step(u64::MAX - 1, false, false), Action::Connect);
        assert_eq!(r.step(u64::MAX, false, false), Action::EnableAp);
        assert_eq!(r.step(u64::MAX, true, true), Action::Warn);
        assert_eq!(r.step(u64::MAX, true, true), Action::Idle);
    }
}
