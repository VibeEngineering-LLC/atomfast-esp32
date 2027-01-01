//! Software wall clock for one boot without a hardware RTC. Only a sample
//! captured at or after installation can use the running clock. This is not
//! evidence for retrospective offset_us_v1 refinement.
use crate::time_request::Request;
use atomfast_core::raw::Timestamp;
use core::fmt::{self, Write};

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Wall {
    origin: u64,
    epoch_us: i64,
    revision: u64,
    manual: bool,
    ntp: bool,
    online: bool,
    last_sync: Option<u64>,
    timing: Option<(u32, u32, u64)>,
}
impl Wall {
    pub(crate) fn change(self, boot: u64) -> crate::wall_page::Change {
        crate::wall_page::Change {
            boot,
            mono: self.origin,
            utc: self.epoch_us,
            revision: self.revision,
            source: if self.ntp {
                3
            } else if self.manual {
                2
            } else {
                1
            },
        }
    }

    pub fn at(self, mono: u64) -> Option<i64> {
        if self.revision == 0 {
            return None;
        }
        let elapsed = i64::try_from(mono.checked_sub(self.origin)?).ok()?;
        self.epoch_us.checked_add(elapsed)
    }
    pub fn raw(self, mono: u64) -> Timestamp {
        self.at(mono).map_or(
            Timestamp::Unknown,
            if self.ntp {
                Timestamp::Ntp
            } else {
                Timestamp::Browser
            },
        )
    }
    fn source(self) -> &'static str {
        if self.revision == 0 {
            "unknown"
        } else if self.ntp {
            "ntp"
        } else if self.manual {
            "manual"
        } else {
            "browser"
        }
    }
    pub fn fields(self, mono: u64, w: &mut impl Write) -> fmt::Result {
        let t = self.at(mono);
        write!(w, r#""time_ok":{},"now_utc":"#, t.is_some())?;
        if let Some(us) = t {
            write!(w, "{}", us / 1_000_000)?;
        } else {
            w.write_str("null")?;
        }
        write!(
            w,
            r#","time_source":"{}","time_quality":"{}","time_revision":{}"#,
            self.source(),
            if t.is_none() {
                "unknown"
            } else if self.ntp {
                "ntp"
            } else {
                "browser"
            },
            self.revision
        )?;
        write!(w, r#","sntp":{}"#, self.synced())?;
        if let Some(last) = self.last_sync {
            write!(w, r#","last_ntp_mono_us":{}"#, last)?;
        }
        if let Some((elapsed, server, wait)) = self.timing {
            write!(
                w,
                r#","ntp_exchange_us":{},"ntp_server_us":{},"ntp_path_us":{},"ntp_install_delay_us":{}"#,
                elapsed,
                server,
                elapsed - server,
                wait
            )?;
        }
        if self.revision != 0 {
            write!(
                w,
                r#","time_set_mono_us":{},"time_set_utc_us":{}"#,
                self.origin, self.epoch_us
            )?;
        }
        Ok(())
    }
    pub(crate) fn synced(self) -> bool {
        self.online && self.ntp && self.last_sync.is_some()
    }
    #[cfg(any(test, target_os = "espidf"))]
    pub fn network(&mut self, connected: bool, sample: Option<(u64, i64)>) {
        if !connected {
            self.online = false;
            return;
        }
        // Regaining Wi-Fi alone is not a fresh synchronization.
        let Some((mono, epoch_us)) = sample else {
            return;
        };
        if !(crate::sntp::MIN..=crate::sntp::MAX).contains(&epoch_us)
            || (self.revision != 0 && mono <= self.origin)
        {
            return;
        }
        let Some(revision) = self.revision.checked_add(1) else {
            return;
        };
        *self = Self {
            origin: mono,
            epoch_us,
            revision,
            ntp: true,
            online: true,
            manual: false,
            last_sync: Some(mono),
            timing: None,
        };
    }
    // Report observations only. Neither path symmetry nor oscillator
    // stability is established by a single exchange.
    #[cfg(any(test, target_os = "espidf"))]
    pub(crate) fn install_sample(
        &mut self,
        now: u64,
        utc: i64,
        elapsed: u32,
        server: u32,
        wait: u64,
    ) {
        if server > elapsed {
            return;
        }
        let before = self.revision;
        self.network(true, Some((now, utc)));
        if self.revision != before {
            self.timing = Some((elapsed, server, wait));
        }
    }
    pub fn set(&mut self, mono: u64, req: Request, w: &mut impl Write) -> fmt::Result {
        let old = self.at(mono);
        if self.revision != 0 && old.is_none() {
            return Err(fmt::Error);
        }
        let accepted = req.accept(self.synced(), old.map(|t| t / 1000));
        let next = if accepted {
            Self {
                origin: mono,
                epoch_us: req.epoch_ms.checked_mul(1000).ok_or(fmt::Error)?,
                revision: self.revision.checked_add(1).ok_or(fmt::Error)?,
                manual: req.manual,
                ntp: false,
                online: false,
                last_sync: self.last_sync,
                timing: None,
            }
        } else {
            *self
        };
        write!(
            w,
            r#"{{"ok":true,"accepted":{},"source":"{}","sntp":{}}}"#,
            accepted,
            next.source(),
            next.synced()
        )?;
        *self = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn correction_cannot_relabel_queued_packets() {
        let mut c = Wall::default();
        let mut text = std::string::String::new();
        let req = Request {
            epoch_ms: 1700000000000,
            manual: true,
        };
        c.set(10, req, &mut text).unwrap();
        assert_eq!(c.raw(9), Timestamp::Unknown);
        assert_eq!(c.raw(15), Timestamp::Browser(1700000000000005));
        assert!(c.set(9, req, &mut text).is_err());
        let mut short = crate::http::Writer {
            dst: &mut [0; 4],
            used: 0,
        };
        assert!(c.set(123, req, &mut short).is_err());
        assert_eq!(c.revision, 1);
        c.set(10000, req, &mut text).unwrap();
        assert_eq!(c.raw(9999), Timestamp::Unknown);
        assert_eq!(c.raw(10000), Timestamp::Browser(1700000000000000));
        assert_eq!(c.revision, 2);
        assert_eq!(c.at(u64::MAX), None);
    }
}

#[cfg(test)]
#[test]
fn network_priority_outage_and_recovery() {
    let mut c = Wall::default();
    let req = Request {
        epoch_ms: 1700000000000,
        manual: true,
    };
    let mut text = std::string::String::new();
    c.set(1, req, &mut text).unwrap();
    c.network(true, Some((2, 1700000001234567)));
    assert_eq!(c.raw(10), Timestamp::Ntp(1700000001234575));
    text.clear();
    c.set(10, req, &mut text).unwrap();
    assert_eq!(
        text,
        r#"{"ok":true,"accepted":false,"source":"ntp","sntp":true}"#
    );
    c.network(false, None);
    assert!(!c.synced());
    assert_eq!(c.raw(11), Timestamp::Ntp(1700000001234576));
    c.network(true, None);
    assert!(!c.synced());
    c.set(12, req, &mut text).unwrap();
    c.network(true, Some((11, 1700000001234567)));
    c.network(true, Some((13, 0)));
    assert_eq!(c.raw(13), Timestamp::Browser(1700000000000001));
    c.network(true, Some((14, 1700000002345678)));
    assert_eq!(c.raw(15), Timestamp::Ntp(1700000002345679));
    assert_eq!(c.revision, 4);
}

#[cfg(test)]
#[path = "wall_tls_tests.rs"]
mod tls_tests;

#[cfg(any(test, target_os = "espidf"))]
#[cfg(any(test, not(feature = "f1-local")))]
#[derive(Clone, Copy)]
pub(crate) struct SessionTime {
    revision: u64,
    start: u64,
    end: u64,
    bounds: (i64, i64),
}

#[cfg(any(test, target_os = "espidf"))]
#[cfg(any(test, not(feature = "f1-local")))]
impl Wall {
    pub(crate) fn session(self, now: u64, end: u64) -> Option<SessionTime> {
        if !self.synced() || now >= end {
            return None;
        }
        let first = self.at(now)?.div_euclid(1_000_000);
        let last = self.at(end)?;
        let upper = last.div_euclid(1_000_000) + i64::from(last.rem_euclid(1_000_000) != 0);
        Some(SessionTime {
            revision: self.revision,
            start: now,
            end,
            bounds: (first, upper),
        })
    }
}

#[cfg(any(test, target_os = "espidf"))]
#[cfg(any(test, not(feature = "f1-local")))]
impl SessionTime {
    pub(crate) fn bounds(self) -> (i64, i64) {
        self.bounds
    }
    pub(crate) fn valid(self, wall: Wall, now: u64) -> bool {
        wall.synced() && self.revision == wall.revision && (self.start..self.end).contains(&now)
    }
}
