//! AF-08 rows 95, 142, 143. Only the serialized owner issues tickets.
//! A successful command is a wakeup, never a delivery receipt.
use crate::{
    discovery::Scanner,
    http::{Access, Method, Response, Writer},
    media::Flash,
    radio_task::Driver,
    runtime::Running,
};
use atomfast_core::{afm::Page, pg::grant::Scope};
use core::fmt::Write;

pub(crate) struct Summary {
    pub bound: bool,
    pub matches: bool,
    pub complete: bool,
    pub host: [u8; 64],
    pub mode: u8,
    pub user: bool,
    pub password: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Connect,
    Test,
    Flush,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ticket {
    boot: u64,
    generation: u64,
    number: u64,
    action: Action,
}
impl Ticket {
    pub fn action(self) -> Action {
        self.action
    }
    pub fn generation(self) -> u64 {
        self.generation
    }
}
#[derive(Clone, Copy)]
pub enum ResultCode {
    Ok = 0,
    Network = 1,
    Dns = 2,
    Unsupported = 3,
    Auth = 4,
    Iterations = 5,
    Protocol = 6,
    Server = 7,
    Sql = 8,
    Memory = 9,
    Device = 10,
    Storage = 11,
    Identity = 12,
    Conflict = 13,
}
/// All deadlines are boot-local monotonic microseconds. Ordinary arrivals
/// do not restart the idle period. A retry is separate from the planned cut.
#[derive(Default)]
struct Schedule {
    next: u64,
    planned_delay: Option<u64>,
    retry: Option<u64>,
    failures: u8,
    urgent: bool,
    blocked: bool,
}
impl Schedule {
    fn expedite(&mut self) {
        self.urgent = true;
    }
    fn reconnect(&mut self) {
        if !self.blocked {
            self.retry = None;
            self.expedite();
        }
    }
    fn poll(
        &mut self,
        now: u64,
        seconds: u16,
        random: impl FnOnce() -> u8,
        pending: impl FnOnce() -> bool,
    ) -> bool {
        if self.blocked || !(10..=3600).contains(&seconds) {
            return false;
        }
        if self.retry.is_some_and(|at| at > now && self.failures > 0) {
            return false;
        }
        let planned = now >= self.next;
        if !planned && !self.urgent && !self.retry.is_some_and(|at| now >= at) {
            return false;
        }
        self.retry = None;
        self.urgent = false;
        let work = pending();
        if planned {
            let ms = u64::from(seconds) * 1000;
            let delay = (ms + ms / 10 * u64::from(random()) / 255) * 1000;
            self.next = now.saturating_add(delay);
            self.planned_delay = work.then_some(delay);
        }
        work
    }
    fn finish(&mut self, now: u64, code: ResultCode, more: bool, random: u8) {
        let r = u64::from(random);
        match code {
            ResultCode::Ok => {
                if !more {
                    if let Some(delay) = self.planned_delay.take() {
                        self.next = now.saturating_add(delay);
                    }
                }
                self.blocked = false;
                self.failures = 0;
                self.retry = more.then(|| now.saturating_add((1000 + 250 * r / 255) * 1000));
            }
            ResultCode::Auth
            | ResultCode::Conflict
            | ResultCode::Identity
            | ResultCode::Unsupported
            | ResultCode::Storage => {
                self.blocked = true;
                self.retry = None;
            }
            _ => {
                self.failures = self.failures.saturating_add(1);
                let ms = match self.failures {
                    1 => 1000,
                    2 => 5000,
                    3 => 30000,
                    _ => 120000,
                };
                self.retry = Some(now.saturating_add((ms + ms / 8 * r / 255) * 1000));
            }
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) enum Preparation {
    #[default]
    Clear,
    Limits,
    Storage(u64),
    Metadata(u64),
}
impl Preparation {
    pub(crate) fn deadline(self) -> Option<u64> {
        match self {
            Self::Storage(at) | Self::Metadata(at) => Some(at),
            _ => None,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Clear => "",
            Self::Limits => "limits",
            Self::Storage(_) => "storage",
            Self::Metadata(_) => "metadata",
        }
    }
}
#[derive(Clone, Copy)]
struct Proposal {
    ticket: Ticket,
    current: Scope,
    proposed: Scope,
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    key: crate::wifi_request::Field<48>,
}
impl Proposal {
    // Boot and settings are durable counters. The serial never wraps within a boot.
    fn key(self) -> [u8; 48] {
        let mut bytes = [0; 48];
        let mut w = Writer {
            dst: &mut bytes,
            used: 0,
        };
        let t = self.ticket;
        write!(w, "{:016x}{:016x}{:016x}", t.boot, t.generation, t.number).unwrap();
        bytes
    }
    fn render(self, dst: &mut [u8]) -> Result<usize, core::fmt::Error> {
        let mut w = Writer { dst, used: 0 };
        write!(
            w,
            r#"{{"ok":true,"key":"{}""#,
            core::str::from_utf8(&self.key()).unwrap()
        )?;
        for (name, scope) in [("current", self.current), ("proposed", self.proposed)] {
            write!(w, r#","{name}":{{"target":""#)?;
            for byte in scope.target {
                write!(w, "{byte:02x}")?;
            }
            write!(
                w,
                r#"","generation":"{}","revision":"{}"}}"#,
                scope.generation, scope.revision
            )?;
        }
        w.write_str("}")?;
        Ok(w.used)
    }
}

#[derive(Default)]
pub(crate) struct Control {
    proposal: Option<Proposal>,
    switching: Option<Proposal>,
    switched: Option<[u8; 48]>,
    pub(crate) preparation: Preparation,
    schedule: Schedule,
    verified: bool,
    validation: Schedule,
    ready: bool,
    test_only: bool,
    generation: Option<u64>,
    serial: u64,
    connect: bool,
    test: bool,
    flush: bool,
    current: Option<Ticket>,
    test_state: u8,
    test_err: u8,
    test_ms: u32,
    err: u8,
    sessions: u64,
    failed: u64,
    inserted: u64,
}
impl Control {
    fn poll_delivery(
        &mut self,
        now: u64,
        seconds: u16,
        random: impl FnOnce() -> u8,
        raw: bool,
        loss: Option<impl FnOnce() -> bool>,
    ) {
        if self.current.is_some() || self.test || self.connect || self.flush {
            return;
        }
        // A probe cannot drain the journal. Read the sealed loss page only
        // on a due pass, and only if raw rows did not already wake us.
        if (raw || loss.is_some()) && !self.ready {
            return;
        }
        if self.schedule.poll(now, seconds, random, || {
            raw || loss.is_some_and(|due| due())
        }) {
            self.flush = true;
        }
    }

    pub(crate) fn recipient_changed(&mut self) {
        *self = Self {
            serial: self.serial,
            ..Self::default()
        };
    }
    fn sync(&mut self, generation: u64) {
        if self.generation != Some(generation) {
            *self = Self {
                serial: self.serial,
                generation: Some(generation),
                ..Self::default()
            };
        }
    }
    fn stop(&mut self) {
        self.ready = false;
        self.test_only = false;
        self.current = None;
        self.connect = false;
        self.switching = None;
        self.test = false;
        self.flush = false;
        if self.test_state == 1 {
            self.test_state = 2;
            self.test_err = ResultCode::Network as u8
        }
    }
    fn status(
        &self,
        s: &Summary,
        raw_unconfirmed: u32,
        raw_states: [u32; 7],
        dst: &mut [u8],
    ) -> Result<usize, core::fmt::Error> {
        let mut w = Writer { dst, used: 0 };
        let host = core::str::from_utf8(&s.host)
            .map_err(|_| core::fmt::Error)?
            .trim_end_matches('\0');
        let state = if self.current.is_some() {
            2
        } else {
            u8::from(s.mode != 0)
        };
        write!(
            w,
            r#"{{"mode":{},"host":"{}","state":{},"err":{},"sqlstate":"","last_err":"","inserted":{},"skipped":0,"invalid":0,"failed":{},"sessions":{},"cursor_raw":0,"cursor_agg":0,"cursor_env":0,"tx_bytes":0,"rx_bytes":0,"scram_ms":0,"last_ok_ts":0,"vis":{{"state":0,"gap":0,"log":0,"fail":0}},"test":{{"state":{},"err":{},"ms":{},"scram_ms":0}},"pass_set":{},"v2":{{"state":0,"built":0}},"ready":{},"test_ready":{},"flush_pending":{},"raw_unconfirmed":{},"raw_stored":{},"raw_states":[{},{},{},{},{},{},{}],"auto_blocked":{},"retry_at_us":"#,
            s.mode,
            host,
            state,
            self.err,
            self.inserted,
            self.failed,
            self.sessions,
            self.test_state,
            self.test_err,
            self.test_ms,
            u8::from(s.password),
            self.ready,
            self.ready || self.test_only,
            self.flush,
            raw_unconfirmed,
            raw_states[3],
            raw_states[0],
            raw_states[1],
            raw_states[2],
            raw_states[3],
            raw_states[4],
            raw_states[5],
            raw_states[6],
            self.schedule.blocked || self.validation.blocked
        )?;
        match self.validation.retry.or(self.schedule.retry) {
            Some(at) => write!(w, "{at}")?,
            None => w.write_str("null")?,
        }
        write!(
            w,
            r#","prepare_error":"{}","prepare_retry_at_us":"#,
            self.preparation.label()
        )?;
        match self.preparation.deadline() {
            Some(at) => write!(w, "{at}")?,
            None => w.write_str("null")?,
        }
        if let Some(key) = &self.switched {
            write!(
                w,
                r#","switched":"{}""#,
                core::str::from_utf8(key).map_err(|_| core::fmt::Error)?
            )?;
        }
        write!(
            w,
            r#","proposal":{},"bound":{},"connecting":{}}}"#,
            self.proposal.is_some(),
            s.bound,
            self.connect || self.current.is_some_and(|t| t.action == Action::Connect)
        )?;
        Ok(w.used)
    }
}
impl<D: Driver, S: Scanner, F: Flash> Running<'_, D, S, F> {
    pub(crate) fn control(&mut self) -> &mut Control {
        let g = self.active().map_or(0, |v| v.generation);
        self.pg.sync(g);
        &mut self.pg
    }
    /// Call after starting a worker with this exact committed settings record.
    /// Late readiness notifications cannot enable another generation.
    pub fn pg_worker(&mut self, boot: u64, generation: u64, available: bool) -> bool {
        if self.boot() != boot || self.active().map(|v| v.generation) != Some(generation) {
            return false;
        }
        let c = self.control();
        if available {
            c.test_only = false;
            c.ready = true
        } else {
            c.stop();
            c.verified = false;
            c.validation.reconnect();
            c.schedule.reconnect();
        }
        true
    }
    /// Called by the connection owner only after loading a complete enabled
    /// endpoint. Never defer validation until the first pending measurement.
    /// This bit only gates preparation. Every sender needs a fresh live grant.
    pub fn pg_check_destination(&mut self, now: u64) -> bool {
        if self.grant_scope(0).is_none() {
            return false;
        }
        let c = self.control();
        if c.verified {
            return true;
        }
        c.ready = false;
        if !c.validation.blocked
            && !c.validation.retry.is_some_and(|t| now < t)
            && c.current.is_none()
            && !c.connect
            && !c.test
        {
            c.test = true;
            c.test_state = 1;
            c.test_err = 0;
            c.test_ms = 0;
        }
        false
    }
    /// An installed probe can accept tests, never data batches.
    pub fn pg_probe_ready(&mut self, boot: u64, generation: u64) -> bool {
        if self.boot() != boot || self.active().map(|v| v.generation) != Some(generation) {
            return false;
        }
        let c = self.control();
        if c.ready || c.current.is_some() {
            return false;
        }
        c.test_only = true;
        true
    }
    pub(crate) fn pg_urgent_raw(&mut self) {
        self.control().schedule.expedite();
    }
    /// Called only for an enabled, bound stream. Account for empty polls
    /// even before the first catalog entry has been created.
    pub fn pg_poll(&mut self, now: u64, seconds: u16, random: impl FnOnce() -> u8) {
        self.pg_poll_enabled(now, seconds, random, None);
    }
    pub fn pg_poll_enabled(
        &mut self,
        now: u64,
        seconds: u16,
        random: impl FnOnce() -> u8,
        loss: Option<(&mut crate::afm_store::Descriptor, &mut Page)>,
    ) {
        let generation = self.active().map_or(0, |v| v.generation);
        self.pg.sync(generation);
        let journal = &mut self.journal;
        self.pg.poll_delivery(
            now,
            seconds,
            random,
            journal.raw_pending(),
            loss.map(|(d, p)| move || journal.loss_pending(d, p)),
        );
    }
    pub fn pg_finish_at(
        &mut self,
        t: Ticket,
        result: ResultCode,
        ms: u32,
        inserted: u64,
        now: u64,
        random: u8,
    ) -> bool {
        if !self.pg_finish(t, result, ms, inserted) {
            return false;
        }
        if t.action() == Action::Flush {
            let more = self.journal.raw_pending();
            self.pg.schedule.finish(now, result, more, random);
        } else if t.action() == Action::Test && self.grant_scope(0).is_some() {
            self.pg.validation.finish(now, result, false, random);
            self.pg.verified = matches!(result, ResultCode::Ok);
        }
        true
    }
    pub fn pg_take(&mut self) -> Option<Ticket> {
        let boot = self.boot();
        let c = self.control();
        if !(c.ready || c.test_only && (c.test || c.connect)) || c.current.is_some() {
            return None;
        }
        let action = if c.connect {
            Action::Connect
        } else if c.test {
            Action::Test
        } else if c.flush {
            Action::Flush
        } else {
            return None;
        };
        let Some(number) = c.serial.checked_add(1) else {
            c.stop();
            return None;
        };
        let ticket = Ticket {
            boot,
            generation: c.generation?,
            number,
            action,
        };
        c.serial = number;
        c.current = Some(ticket);
        match action {
            Action::Connect => c.connect = false,
            Action::Test => c.test = false,
            Action::Flush => {
                c.flush = false;
                c.schedule.urgent = false;
            }
        }
        Some(ticket)
    }
    pub fn pg_current(&mut self, t: Ticket) -> bool {
        self.control().current == Some(t)
    }
    /// A mismatch describes a choice, never an authorization to send.
    pub fn pg_conflict(&mut self, t: Ticket, proposed: Scope, ms: u32, now: u64) -> bool {
        let Some(current) = self.grant_scope(0) else {
            return false;
        };
        if t.action != Action::Test
            || current == proposed
            || proposed.worker != 0
            || current.instance != proposed.instance
            || proposed.target == [0; 24]
            || proposed.generation == 0
            || proposed.revision == 0
            || !self.pg_finish_at(t, ResultCode::Conflict, ms, 0, now, 0)
        {
            return false;
        }
        self.control().proposal = Some(Proposal {
            ticket: t,
            current,
            proposed,
        });
        true
    }
    pub fn pg_switch_target(&mut self, t: Ticket) -> Option<Scope> {
        if t.action != Action::Connect || !self.pg_current(t) {
            return None;
        }
        self.control().switching.map(|v| v.proposed)
    }
    pub fn pg_bind(
        &mut self,
        t: Ticket,
        grant: atomfast_core::pg::grant::Grant,
        live: impl FnOnce() -> Option<u64>,
        d: &mut crate::afm_store::Descriptor,
        p: &mut Page,
    ) -> Result<(), crate::placement::Failure<F::Error>> {
        if t.action != Action::Connect || !self.pg_current(t) {
            return Err(crate::placement::Failure::Mismatch);
        }
        if let Some(choice) = self.control().switching {
            self.change_recipient(choice.current, choice.proposed, grant, live, d, p)?;
            // Publication reset all recipient-specific scheduler state.
            // Retain only the ticket so completion can be recorded exactly once.
            self.control().current = Some(t);
            self.control().switched = Some(choice.key());
            return Ok(());
        }
        if self.grant_scope(0).is_some() {
            return Err(crate::placement::Failure::Mismatch);
        }
        self.first_binding(grant, live, d, p)
    }
    /// Statistics only. Journal transitions still require verified per-row receipts.
    pub fn pg_finish(&mut self, t: Ticket, result: ResultCode, ms: u32, inserted: u64) -> bool {
        if t.action == Action::Connect
            && matches!(result, ResultCode::Ok)
            && (self.grant_scope(0).is_none() || self.control().switching.is_some())
        {
            return false;
        }
        let c = self.control();
        if c.current != Some(t) || (t.action != Action::Flush && inserted != 0) {
            return false;
        }
        c.current = None;
        c.sessions = c.sessions.saturating_add(1);
        c.err = result as u8;
        if c.err != 0 {
            c.failed = c.failed.saturating_add(1)
        }
        if t.action == Action::Test {
            c.test_state = 2;
            c.test_ms = ms;
            c.test_err = c.err
        } else {
            c.inserted = c.inserted.saturating_add(inserted)
        }
        if c.err != 0 {
            c.stop()
        }
        true
    }
    pub fn pg_command<'a>(
        &mut self,
        method: Method,
        path: &str,
        body: &[u8],
        access: Access,
        scratch: &mut [u8],
        page: &mut Page,
        dst: &'a mut [u8],
    ) -> Response<'a> {
        let answer = |status, json: &'static [u8]| Response { status, json };
        let offline = || answer(503, br#"{"ok":false,"err":"not_ready"}"#);
        if !access.authorized {
            return answer(401, br#"{"error":"unauthorized"}"#);
        }
        if method == Method::Post && !access.command.csrf_verified {
            return answer(403, br#"{"error":"csrf"}"#);
        }
        if matches!(
            (method, path),
            (Method::Get, "/api/pg/conflict")
                | (Method::Post, "/api/pg/cancel" | "/api/pg/confirm")
        ) {
            let stale = || answer(409, br#"{"ok":false,"err":"stale"}"#);
            let bad = || answer(400, br#"{"ok":false,"err":"bad_body"}"#);
            let pending = self.journal.raw_unconfirmed() != 0;
            let current = self.grant_scope(0);
            let c = self.control();
            let Some(proposal) = c.proposal else {
                return stale();
            };
            if method == Method::Get {
                if !body.is_empty() {
                    return bad();
                }
                return match proposal.render(dst) {
                    Ok(n) => Response {
                        status: 200,
                        json: &dst[..n],
                    },
                    Err(_) => answer(500, br#"{"ok":false,"err":"json"}"#),
                };
            }
            if body.iter().find(|v| !v.is_ascii_whitespace()) != Some(&b'{') {
                return bad();
            }
            let Ok(choice) = serde_json::from_slice::<Choice>(body) else {
                return bad();
            };
            if choice.key.get() != proposal.key() {
                return stale();
            }
            if path == "/api/pg/confirm" {
                if current != Some(proposal.current) || !c.validation.blocked || c.verified {
                    return stale();
                }
                if pending {
                    return answer(409, br#"{"ok":false,"err":"debt"}"#);
                }
                if proposal.proposed.revision <= proposal.current.revision {
                    return answer(409, br#"{"ok":false,"err":"revision"}"#);
                }
                if !c.test_only || c.current.is_some() || c.test || c.connect || c.flush {
                    return offline();
                }
                c.switching = c.proposal.take();
                c.connect = true;
                return answer(202, br#"{"ok":true,"started":true}"#);
            }
            c.proposal = None;
            return answer(200, br#"{"ok":true,"cancelled":true}"#);
        }
        let action = match (method, path) {
            (Method::Get, "/api/pg/status") => None,
            (Method::Post, "/api/pg/flush") => Some(Action::Flush),
            (Method::Post, "/api/pg/connect") => Some(Action::Connect),
            (Method::Post, "/api/pg/test") => Some(Action::Test),
            _ => return answer(405, br#"{"ok":false,"err":"method"}"#),
        };
        let bad = || answer(400, br#"{"ok":false,"err":"bad_body"}"#);
        let expected = if action == Some(Action::Connect) {
            if body.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
                return bad();
            }
            let Ok(dest) = serde_json::from_slice::<crate::pg_config::Destination>(body) else {
                return bad();
            };
            Some(dest)
        } else {
            if !body.is_empty() && (action.is_none() || body != b"{}") {
                return bad();
            }
            None
        };
        let Some(s) = self.pg_summary(expected.as_ref(), scratch, page) else {
            self.control().stop();
            return offline();
        };
        let raw_unconfirmed = self.journal.raw_unconfirmed();
        let raw_states = self.journal.raw_states();
        let c = self.control();
        match action {
            None => {
                return match c.status(&s, raw_unconfirmed, raw_states, dst) {
                    Ok(n) => Response {
                        status: 200,
                        json: &dst[..n],
                    },
                    Err(_) => answer(500, br#"{"ok":false,"err":"json"}"#),
                }
            }
            Some(_) if c.connect || c.current.is_some_and(|t| t.action == Action::Connect) => {
                return answer(409, br#"{"ok":false,"err":"busy"}"#)
            }
            Some(Action::Connect) => {
                if s.bound {
                    return answer(409, br#"{"ok":false,"err":"bound"}"#);
                }
                if !s.matches {
                    return answer(409, br#"{"ok":false,"err":"stale"}"#);
                }
                if s.mode != 2 || !s.complete {
                    return answer(409, br#"{"ok":false,"err":"incomplete"}"#);
                }
                if c.current.is_some() || c.test || c.flush {
                    return answer(409, br#"{"ok":false,"err":"busy"}"#);
                }
                if !c.test_only {
                    return offline();
                }
                c.connect = true;
            }
            Some(Action::Test) if c.test_state == 1 => {
                return answer(409, br#"{"ok":false,"err":"busy"}"#)
            }
            Some(Action::Test) if s.host[0] == 0 || !s.user || !s.password => {
                return answer(409, br#"{"ok":false,"err":"incomplete"}"#)
            }
            Some(_) if s.mode == 0 => return answer(409, br#"{"ok":false,"err":"disabled"}"#),
            _ if !c.ready && !(action == Some(Action::Test) && c.test_only) => return offline(),
            Some(Action::Test) => {
                c.proposal = None;
                c.test = true;
                c.test_state = 1;
                c.test_err = 0;
                c.test_ms = 0
            }
            Some(Action::Flush) => c.flush = true,
        }
        answer(202, br#"{"ok":true,"started":true}"#)
    }
}

#[cfg(test)]
mod schedule_tests {
    use super::*;
    #[test]
    fn loss_only_wakeup_obeys_period_and_readiness() {
        let mut c = Control::default();
        c.poll_delivery(0, 10, || panic!(), false, Some(|| panic!()));
        assert!(!c.flush);
        c.ready = true;
        c.poll_delivery(0, 10, || 0, false, Some(|| true));
        assert!(c.flush);
        c.flush = false;
        c.poll_delivery(1, 10, || panic!(), false, Some(|| panic!()));
        assert!(!c.flush);
        c.poll_delivery(10_000_000, 10, || 0, false, Some(|| false));
        assert!(!c.flush);
        c.poll_delivery(20_000_000, 10, || 0, true, Some(|| panic!()));
        assert!(c.flush);
    }
    #[test]
    fn empty_poll_and_explicit_wakeup_keep_the_planned_cutoff() {
        for (period, random, cutoff) in [
            (10, 0, 10),
            (10, 255, 11),
            (3600, 0, 3600),
            (3600, 255, 3960),
        ] {
            let mut s = Schedule::default();
            assert!(!s.poll(0, period, || random, || false));
            let end = cutoff * 1_000_000;
            assert!(!s.poll(1, period, || panic!(), || panic!()));
            s.expedite();
            assert!(s.poll(2, period, || panic!(), || true));
            s.finish(3, ResultCode::Ok, false, 0);
            assert!(!s.poll(end - 1, period, || panic!(), || panic!()));
            assert!(s.poll(end, period, || random, || true));
        }
    }
    #[test]
    fn retry_stays_bounded_and_credentials_require_intervention() {
        let mut s = Schedule::default();
        let mut now = 0;
        for ms in [1125, 5625, 33750, 135000, 135000] {
            assert!(s.poll(now, 3600, || 0, || true));
            s.finish(now, ResultCode::Network, true, 255);
            now += ms * 1000;
            s.expedite();
            assert!(!s.poll(now - 1, 3600, || 0, || true));
        }
        assert!(s.poll(now, 3600, || 0, || true));
        s.finish(now, ResultCode::Auth, true, 0);
        s.reconnect();
        assert!(!s.poll(now, 3600, || 0, || true));
        s.finish(now, ResultCode::Ok, true, 0);
        assert!(!s.poll(now + 999_999, 3600, || 0, || true));
        assert!(s.poll(now + 1_000_000, 3600, || 0, || true));
        now += 1_000_000;
        s.finish(now, ResultCode::Network, true, 0);
        s.reconnect();
        assert!(s.poll(now + 1, 3600, || 0, || true));
    }
    #[test]
    fn refusal_blocks_even_overdue_polls() {
        let mut s = Schedule::default();
        assert!(s.poll(0, 3600, || 0, || true));
        s.finish(1, ResultCode::Auth, true, 0);
        s.reconnect();
        assert!(!s.poll(4_000_000_000, 3600, || 0, || true));
    }
    #[test]
    fn planned_work_waits_a_full_period_after_draining() {
        let mut s = Schedule::default();
        assert!(s.poll(0, 10, || 0, || true));
        s.finish(5_000_000, ResultCode::Ok, false, 0);
        assert!(!s.poll(14_999_999, 10, || 0, || true));
        assert!(s.poll(15_000_000, 10, || 0, || true));
    }
    #[test]
    fn invalid_period_never_wakes_a_sender() {
        for p in [0, 9, 3601, u16::MAX] {
            assert!(!Schedule::default().poll(0, p, || panic!(), || panic!()));
        }
    }
}
