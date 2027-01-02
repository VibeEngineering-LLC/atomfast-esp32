//! Execute commands on the sole BLE owner. HTTP must authenticate the session
//! before enqueueing, enforce body bounds and send JSON with Cache-Control: no-store.
use super::*;
use crate::ble_request::{parse, Request};

/// Snapshot obtained by the owner at execution time, never from the client.
#[derive(Clone, Copy)]
pub struct Context {
    pub csrf_verified: bool,
    pub measuring: bool,
    pub records: u32,
}

#[derive(Debug, PartialEq, Eq)]
#[must_use]
pub struct Reply {
    pub status: u16,
    bytes: [u8; 64],
    len: usize,
}
impl Reply {
    pub fn body(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
    fn build(status: u16, args: core::fmt::Arguments<'_>) -> Self {
        use core::fmt::Write;
        let mut r = Self {
            status,
            bytes: [0; 64],
            len: 0,
        };
        if r.write_fmt(args).is_err() {
            r.status = 500;
            r.len = 0;
        }
        r
    }
    pub(crate) fn error(status: u16, key: &'static str) -> Self {
        Self::build(status, format_args!(r#"{{"error":"{key}"}}"#))
    }
    fn ok() -> Self {
        Self::build(200, format_args!(r#"{{"ok":true}}"#))
    }
}
impl core::fmt::Write for Reply {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let end = self.len.checked_add(s.len()).ok_or(core::fmt::Error)?;
        self.bytes
            .get_mut(self.len..end)
            .ok_or(core::fmt::Error)?
            .copy_from_slice(s.as_bytes());
        self.len = end;
        Ok(())
    }
}
fn busy() -> Reply {
    Reply::error(409, "busy")
}
fn active() -> Reply {
    Reply::error(409, "meas_active")
}

impl<D: Driver, S: Scanner> Gateway<D, S> {
    fn switch(&mut self, next: Switch, defer: bool) -> Reply {
        if self.phase != Phase::Idle || !self.task.request_close() {
            return busy();
        }
        let scan = matches!(next, Switch::Rescan);
        self.switching = Some(next);
        if defer {
            Reply::build(202, format_args!(r#"{{"ok":true,"deferred":true}}"#))
        } else if scan {
            Reply::build(200, format_args!(r#"{{"ok":true,"gen":{}}}"#, self.epoch))
        } else {
            Reply::ok()
        }
    }
    pub fn post(&mut self, now: u64, path: &str, body: &[u8], ctx: Context) -> Reply {
        if !ctx.csrf_verified {
            return Reply::error(403, "csrf");
        }
        let Some(cmd) = parse(path, body) else {
            return Reply::error(400, "bad_body");
        };
        if self.clock(now).is_err() || self.phase == Phase::Fault {
            return Reply::error(503, "not_ready");
        }
        if self.phase == Phase::Forgetting {
            return if matches!(cmd, Request::Forget) {
                Reply::ok()
            } else {
                busy()
            };
        }
        if self.switching.is_some()
            || self.after_stop.is_some()
            || self.cancel && self.phase == Phase::Stopping
        {
            return busy();
        }
        let (state, _, _) = self.task.status(now);
        let target = self.task.committed_peer();
        let (peer, confirm_clear) = match cmd {
            Request::Cancel => {
                if self.phase != Phase::List || target.is_none() {
                    return busy();
                }
                return if self.cancel(self.epoch, now).is_ok() {
                    Reply::ok()
                } else {
                    busy()
                };
            }
            Request::Rescan { replace } => {
                if state == "live" {
                    if !replace {
                        return Reply::error(409, "need_replace");
                    }
                    if ctx.measuring {
                        return active();
                    }
                }
                if matches!(state, "live" | "opening") {
                    if self.epoch >= i32::MAX as u32 {
                        return Reply::error(503, "not_ready");
                    }
                    if ctx.measuring {
                        return active();
                    }
                    return self.switch(Switch::Rescan, state == "opening");
                }
                if !matches!(self.phase, Phase::Idle | Phase::List) || !self.task.scan_allowed() {
                    return busy();
                }
                if u128::from(now) < self.cooldown {
                    return Reply::error(409, "cooldown");
                }
                return match self.begin(now) {
                    Ok(gen) => Reply::build(200, format_args!(r#"{{"ok":true,"gen":{gen}}}"#)),
                    Err(_) => Reply::error(503, "not_ready"),
                };
            }
            Request::Forget => {
                if ctx.measuring {
                    return active();
                }
                if matches!(state, "live" | "opening" | "confirming") {
                    return self.switch(Switch::Forget, state == "opening");
                }
                if !self.task.scan_allowed() {
                    return busy();
                }
                return self.schedule(AfterStop::Forget);
            }
            Request::Select {
                gen,
                tok,
                confirm_clear,
            } => {
                if state == "live" {
                    return Reply::error(409, "live");
                }
                if state != "opening" && !self.task.scan_allowed() {
                    return busy();
                }
                if self.epoch != gen || self.phase == Phase::List && now - self.since >= CHOOSE {
                    return Reply::error(409, "stale");
                }
                let Some(peer) = self.list.peer(tok) else {
                    return Reply::error(404, "no_cand");
                };
                (peer, confirm_clear)
            }
            Request::Manual {
                peer,
                confirm_clear,
            } => {
                if state == "live" {
                    return Reply::error(409, "live");
                }
                if state != "opening" && !self.task.scan_allowed() {
                    return busy();
                }
                if self.list.manual(peer, now).is_none() {
                    return Reply::error(400, "bad_body");
                }
                (peer, confirm_clear)
            }
        };
        if target != Some(peer) {
            if ctx.measuring {
                return active();
            }
            if ctx.records != 0 && !confirm_clear {
                return Reply::build(
                    409,
                    format_args!(r#"{{"error":"need_clear","records":{}}}"#, ctx.records),
                );
            }
        }
        // confirm_clear consents to switching only. M1 retains historical rows.
        if state == "opening" {
            return self.switch(Switch::Probe(peer), true);
        }
        self.schedule(AfterStop::Probe(peer))
    }
    fn schedule(&mut self, next: AfterStop) -> Reply {
        match self.phase {
            Phase::Scanning | Phase::Stopping => {
                self.after_stop = Some(next);
                if self.phase == Phase::Scanning {
                    self.stop()
                }
            }
            Phase::Idle | Phase::List => match next {
                AfterStop::Forget => self.enter(Phase::Forgetting),
                AfterStop::Probe(peer) => {
                    if self.task.probe(peer).is_err() {
                        return busy();
                    }
                    self.enter(Phase::Idle)
                }
            },
            _ => return busy(),
        }
        Reply::ok()
    }
    /// Complete the accepted request on the storage owner. Until then the
    /// old binding remains visible, and automatic reconnect is suspended.
    pub fn finish_forget<F: Flash>(
        &mut self,
        expected: u64,
        m: &mut Media<F>,
        bytes: &mut [u8],
        page: &mut Page,
    ) -> Result<Option<settings::Active>, settings::Error<F::Error>> {
        if self.phase != Phase::Forgetting {
            return Err(settings::Error::Conflict);
        }
        let result = if self.task.committed_peer().is_none() {
            Ok(None)
        } else {
            settings::select(m, &mut self.task, expected, None, bytes, page).map(Some)
        };
        match result {
            Ok(v) => {
                self.list = Candidates::default();
                self.incomplete = false;
                self.enter(Phase::Idle);
                Ok(v)
            }
            Err(e) => {
                if !self.task.scan_allowed() {
                    self.enter(Phase::Fault)
                }
                Err(e)
            }
        }
    }
}

#[cfg(all(test, feature = "f1-local"))]
mod portable_ble {
    use super::*;
    use crate::{ble::Receiver, config::Selection, gatt::Client, radio_task::{Action, Signal}};
    use atomfast_core::decoder::{Notification, Session, SERVICE, CHARACTERISTIC};

    mod flash {
        use crate as atomfast_gateway;
        include!("../../tests/support/flash.rs");
    }

    const PEER_A: Peer = Peer { address: [0xc2, 2, 3, 4, 5, 7], address_type: 1 };
    struct Scan(u8);
    impl Scanner for Scan {
        fn configure(&mut self, epoch: u32) -> bool { epoch == 1 }
        fn start(&mut self) -> bool { true }
        fn stop(&mut self) -> bool { true }
        fn next(&mut self) -> Option<Input> {
            self.0 += 1;
            let event = match self.0 {
                1 => Event::Configured(true),
                2 => Event::Started(true),
                3 => {
                    let mut bytes = [0; 62];
                    bytes[..10].copy_from_slice(b"\x09\x09AtomFast");
                    Event::Found(Packet { peer: PEER_A, rssi: -60, bytes, adv: 10, response: 0 })
                }
                4 => Event::Ended,
                _ => return None,
            };
            Some(Input { epoch: 1, at: 2, event })
        }
    }

    #[derive(Default)]
    struct Radio(Option<Session>, u8);
    impl Driver for Radio {
        type Error = ();
        fn start(&mut self, _: &Receiver, s: Session, peer: Peer, _: Client) -> Result<(), ()> {
            assert_eq!(s.device, peer.device());
            self.0 = Some(s);
            self.1 = 0;
            Ok(())
        }
        fn close(&mut self, s: Session) -> Result<bool, ()> {
            assert_eq!(self.0, Some(s));
            self.1 = 8;
            Ok(true)
        }
        fn poll(&mut self, rx: &mut Receiver) -> Result<Signal, ()> {
            let session = self.0.unwrap();
            self.1 += 1;
            if self.1 == 9 {
                assert!(rx.disconnected(session));
                return Ok(Signal::Released(None));
            }
            if self.1 == 1 {
                assert!(rx.subscribed(session));
                return Ok(Signal::Subscribed);
            }
            let at = 4 + u64::from(self.1);
            let notification = Notification {
                session, service: SERVICE, characteristic: CHARACTERISTIC, version: 1,
                payload: if self.1 == 2 { &[0; 12] } else { &[0; 13] },
            };
            Ok(Signal::Update(rx.notify(at, notification).unwrap(), at))
        }
    }

    #[test]
    fn scan_confirm_reload_replace_forget() {
        let ctx = Context { csrf_verified: true, measuring: false, records: 0 };
        let mut chip = flash::Chip::default();
        let mut m = Media::new(&mut chip).unwrap();
        let mut page = [0; 4096];
        let mut bytes = crate::wifi_record::initial();
        let empty = Selection { revision: 0, device: None };
        let mut gateway = Gateway::new(Task::restore(Radio::default(), empty, None).unwrap(), Scan(0));
        assert_eq!(gateway.poll(0).unwrap(), Step::Radio(Action::Unselected));
        let scan = "/api/ble/rescan";
        let body = br#"{"replace":false}"#;
        assert_eq!(gateway.post(1, scan, body, Context { csrf_verified: false, ..ctx }).status, 403);
        assert_eq!(gateway.post(1, scan, body, ctx).status, 200);
        assert_eq!(gateway.poll(2).unwrap(), Step::Scan(Phase::List));
        let select = "/api/ble/select";
        assert_eq!(gateway.post(3, select, br#"{"gen":0,"tok":1}"#, ctx).status, 409);
        assert_eq!(gateway.post(3, select, br#"{"gen":1,"tok":1}"#, ctx).status, 200);
        let second = Peer { address: [2, 2, 3, 4, 5, 8], address_type: 0 };
        for (generation, peer) in [(0, PEER_A), (1, second)] {
            if generation == 1 {
                let manual = br#"{"addr":"020203040508","atype":0,"confirm_clear":true}"#;
                assert_eq!(gateway.post(3, "/api/ble/manual", manual, ctx).status, 200);
            }
            assert!(matches!(gateway.poll(4).unwrap(), Step::Radio(Action::Started(s)) if s.device == peer.device()));
            assert_eq!(gateway.poll(5).unwrap(), Step::Radio(Action::Subscribed));
            let Step::Radio(Action::Persist(p)) = gateway.poll(6).unwrap() else { panic!() };
            assert!(gateway.task.confirmed(p.ticket).is_none());
            assert!(gateway.task.acknowledge(p.ticket));
            assert!(gateway.task.committed_peer() == if generation == 0 { None } else { Some(PEER_A) });
            let Step::Radio(Action::Confirm(ticket)) = gateway.poll(7).unwrap() else { panic!() };
            gateway.confirm(ticket, generation, &mut m, &mut bytes, &mut page).unwrap();
            let saved = settings::load(&mut m, &mut page, None).unwrap().unwrap();
            assert!(saved.peer == Some(peer));
            gateway = Gateway::new(Task::restore(Radio::default(), saved.selection, saved.peer).unwrap(), Scan(0));
        }
        assert!(matches!(gateway.poll(8).unwrap(), Step::Radio(Action::Started(s)) if s.device == second.device()));
        assert_eq!(gateway.post(9, "/api/ble/forget", br#"{"confirm":true}"#, ctx).status, 202);
        assert_eq!(gateway.poll(10).unwrap(), Step::Radio(Action::Released));
        assert_eq!(gateway.poll(11).unwrap(), Step::Forget);
        gateway.finish_forget(2, &mut m, &mut bytes, &mut page).unwrap();
        assert!(settings::load(&mut m, &mut page, None).unwrap().unwrap().peer == None);
        assert_eq!(gateway.poll(12).unwrap(), Step::Radio(Action::Unselected));
    }
}
