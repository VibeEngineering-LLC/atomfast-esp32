//! One owner for the Bluedroid GATT client. Install after enabling the host.
//! Never hold the callback routing lock across a vendor call.
use super::{accepted, sys, Callback, Captured, Error, Outcome, Port};
use crate::{
    ble::Receiver,
    gatt::{Client, Peer, RetryTimer},
    radio_pipe::{channel, Consumer, Producer, Read},
};
use atomfast_core::decoder::Session;
use std::sync::{OnceLock, RwLock};

type Interface = sys::esp_gatt_if_t;
#[derive(Clone, Copy)]
struct Route {
    session: Session,
    port: Port,
}
enum Native {
    Registration {
        app: u16,
        interface: Interface,
        ok: bool,
    },
    Released(Interface),
    Event(Captured),
}
use core::sync::atomic::{AtomicU32, Ordering};
static IN_FLIGHT: AtomicU32 = AtomicU32::new(0);
struct Flight;
impl Drop for Flight {
    fn drop(&mut self) {
        IN_FLIGHT.fetch_sub(1, Ordering::SeqCst);
    }
}

#[cfg(feature = "f1")]
fn missing(tag: sys::esp_gattc_cb_event_t) {
    if tag == sys::esp_gattc_cb_event_t_ESP_GATTC_NOTIFY_EVT {
        crate::f1_observer::live::lost(super::observed_time())
    }
}
#[cfg(feature = "f1")]
fn observation(c: &Captured) -> u64 {
    match &c.event {
        Callback::Data(_, frame) => frame.observed,
        _ => 0,
    }
}
static PIPE: OnceLock<Producer<Native>> = OnceLock::new();
static ROUTE: RwLock<Option<Route>> = RwLock::new(None);

unsafe extern "C" fn receive(
    tag: sys::esp_gattc_cb_event_t,
    interface: Interface,
    ptr: *mut sys::esp_ble_gattc_cb_param_t,
) {
    IN_FLIGHT.fetch_add(1, Ordering::SeqCst);
    let _flight = Flight;
    let Some(tx) = PIPE.get() else { return };
    // ESP-IDF 5.5.7 btc_gattc.c passes NULL for deregistration.
    if tag == sys::esp_gattc_cb_event_t_ESP_GATTC_UNREG_EVT {
        tx.offer(Native::Released(interface), true);
        return;
    }
    if ptr.is_null() {
        #[cfg(feature = "f1")]
        missing(tag);
        tx.lost(true);
        return;
    }
    // SAFETY: ESP-IDF provides a callback-scoped union matching tag. No
    // reference or vendor-owned payload pointer escapes this function.
    let data = unsafe { &*ptr };
    if tag == sys::esp_gattc_cb_event_t_ESP_GATTC_REG_EVT {
        // SAFETY: discriminant checked immediately above.
        let reg = unsafe { data.reg };
        tx.offer(
            Native::Registration {
                app: reg.app_id,
                interface,
                ok: reg.status == 0,
            },
            true,
        );
        return;
    }
    let route = match ROUTE.try_read() {
        Ok(r) => *r,
        Err(_) => {
            #[cfg(feature = "f1")]
            missing(tag);
            tx.lost(true);
            return;
        }
    };
    let Some(route) = route else {
        #[cfg(feature = "f1")]
        missing(tag);
        return;
    };
    // SAFETY: timer has no pointer parameters. Payload is copied before return.
    let Ok(now) = u64::try_from(unsafe { sys::esp_timer_get_time() }) else {
        #[cfg(feature = "f1")]
        missing(tag);
        tx.lost(true);
        return;
    };
    // SAFETY: live union and matching event supplied by the same callback.
    if let Some(c) = unsafe {
        route
            .port
            .copy_event(Some(route.session), now, interface, tag, data)
    } {
        let control = !matches!(c.event, Callback::Data(..));
        #[cfg(feature = "f1")]
        let observed = observation(&c);
        if !tx.try_offer(Native::Event(c), control) {
            #[cfg(feature = "f1")]
            crate::f1_observer::live::finish(observed, now, 0, 12, None);
        }
    }
}

enum State {
    Idle,
    Registering(u16),
    Live(Port),
    Releasing(Interface),
    Draining,
    Fault,
}
#[must_use]
pub enum Step {
    Empty,
    /// Yield the task without advancing time while a callback finishes.
    Busy,
    Progress,
    Event(Outcome),
    Gap {
        at_us: u64,
        callbacks: u32,
        saturated: bool,
        control_lost: bool,
    },
    Released(Option<RetryTimer>),
    Fault(Error),
}

pub struct Radio {
    #[cfg(feature = "f1")]
    observed: u64,
    input: Consumer<Native>,
    state: State,
    attempt: Option<(Session, Peer, Client)>,
    retry: Option<RetryTimer>,
    app: u16,
}

impl Radio {
    /// One installation per boot, only where no other GATT client owns
    /// the callback. The queue is allocated before registering with IDF.
    pub fn install() -> Result<Self, Error> {
        // SAFETY: read-only query after Bluedroid enable.
        if unsafe { sys::esp_ble_gattc_get_callback() }.is_some() {
            return Err(Error::Unexpected);
        }
        let (tx, input) = channel(32);
        PIPE.set(tx).map_err(|_| Error::Unexpected)?;
        // SAFETY: function and static storage live until reboot.
        accepted(unsafe { sys::esp_ble_gattc_register_callback(Some(receive)) })?;
        Ok(Self {
            input,
            #[cfg(feature = "f1")]
            observed: 0,
            state: State::Idle,
            attempt: None,
            retry: None,
            app: 0,
        })
    }

    pub fn start(
        &mut self,
        rx: &Receiver,
        session: Session,
        peer: Peer,
        client: Client,
    ) -> Result<(), Error> {
        if !matches!(self.state, State::Idle)
            || !rx.owns(session)
            || !client.owns(session, peer)
            || client.connection().is_some()
        {
            return Err(Error::Unexpected);
        }
        // IDF permits 0..=0x7fff. Never silently reuse an application id.
        if self.app == 0x7fff {
            return Err(Error::Unexpected);
        }
        self.app += 1;
        self.state = State::Registering(self.app);
        self.attempt = Some((session, peer, client));
        // SAFETY: valid application id, callback installed.
        if let Err(e) = accepted(unsafe { sys::esp_ble_gattc_app_register(self.app) }) {
            self.state = State::Fault;
            return Err(e);
        }
        Ok(())
    }

    fn fail(&mut self, error: Error) -> Step {
        self.state = State::Fault;
        Step::Fault(error)
    }

    fn release(&mut self, port: Port, retry: Option<RetryTimer>) -> Step {
        self.retry = retry;
        self.state = State::Releasing(port.interface);
        // SAFETY: interface belongs to this registration and link has ended.
        match accepted(unsafe { sys::esp_ble_gattc_app_unregister(port.interface) }) {
            Ok(()) => Step::Progress,
            Err(e) => self.fail(e),
        }
    }

    fn idle(&mut self, rx: &mut Receiver, now_us: u64) -> Step {
        let (State::Live(port), Some((session, _, client))) = (&self.state, self.attempt.as_mut())
        else {
            return Step::Empty;
        };
        if rx.owns(*session) {
            match rx.tick(now_us) {
                Ok(update) if update.gap_after.is_some() => {
                    return Step::Event(Outcome::Journal(update, now_us))
                }
                Ok(_) => {}
                Err(_) => return self.fail(Error::Unexpected),
            }
        }
        let action = if rx.owns(*session) {
            let cmd=client.watchdog(now_us);
            if cmd==crate::gatt::Command::Close {crate::idf_f1_start::report(format_args!("GATT watchdog at_us={now_us}"));}
            cmd
        } else {
            client.invalidate(*session)
        };
        if action == crate::gatt::Command::Close {
            let Some(conn) = client.connection() else {
                return self.fail(Error::Unexpected);
            };
            if let Err(e) = port.execute(conn, action) {
                return self.fail(e);
            }
            return Step::Progress;
        }
        Step::Empty
    }

    /// Drain the queue before advancing the receiver watermark. A fault stops interface reuse.
    /// Journal each result before polling again. Only Released transfers a
    /// timer to the owner, after unregister acknowledgement and queue drain.
    pub fn poll(&mut self, rx: &mut Receiver) -> Step {
        // Sample before testing the producer and the queue. A callback that
        // starts after the test can no longer carry an earlier timestamp.
        // SAFETY: the IDF monotonic timer has no pointer arguments.
        let Ok(now_us) = u64::try_from(unsafe { sys::esp_timer_get_time() }) else {
            return self.fail(Error::Unexpected);
        };
        let producer_busy = IN_FLIGHT.load(Ordering::SeqCst) != 0;
        if matches!(self.state, State::Fault) {
            return Step::Fault(Error::Unexpected);
        }
        let Some(tx) = PIPE.get() else {
            return self.fail(Error::Unexpected);
        };
        let input = match self.input.next(tx) {
            Read::Empty if producer_busy => return Step::Busy,
            Read::Empty if matches!(self.state, State::Draining) => {
                self.attempt = None;
                self.state = State::Idle;
                return Step::Released(self.retry.take());
            }
            Read::Empty => return self.idle(rx, now_us),
            Read::Gap {
                callbacks,
                saturated,
                control_lost,
            } => {
                if control_lost {
                    self.state = State::Fault;
                }
                return Step::Gap {
                    at_us: now_us,
                    callbacks,
                    saturated,
                    control_lost,
                };
            }
            Read::Item(v) => v,
        };
        #[cfg(feature = "f1")]
        if let Native::Event(c) = &input {
            if !matches!(self.state, State::Live(_))
                || self.attempt.as_ref().map(|a| a.0) != Some(c.session)
            {
                crate::f1_observer::live::finish(observation(c), now_us, 0, 12, None);
            }
        }
        if let Native::Event(c)=&input {
            if let Some((stage,status,reason))=c.trace {
                crate::idf_f1_start::report(format_args!("GATT {stage} status={status} reason={reason} at_us={}",c.at_us));
            }
        }
        let Some((session, peer, client)) = self.attempt.as_mut() else {
            return Step::Progress;
        };
        let session = *session;
        match (&self.state, input) {
            (State::Registering(id), Native::Registration { app, interface, ok }) if app == *id => {
                if !ok || u32::from(interface) == sys::ESP_GATT_IF_NONE {
                    return self.fail(Error::Unexpected);
                }
                let port = Port::new(interface, *peer);
                if !rx.owns(session) {
                    return self.release(port, None);
                }
                match ROUTE.write() {
                    Ok(mut route) => *route = Some(Route { session, port }),
                    Err(_) => return self.fail(Error::Unexpected),
                }
                self.state = State::Live(port);
                #[cfg(feature = "f1-local")]
                if let Some(at) = crate::idf_f1_start::now() {
                    crate::idf_f1_start::try_report(format_args!("GATT attempt at_us={at}"));
                }
                if let Err(e)=port.open() {
                    crate::idf_f1_start::report(format_args!("GATT open request {e:?}"));
                    let timer = client.schedule_after_end(rx, session, None, now_us);
                    return self.release(port, timer);
                }
                Step::Progress
            }
            (State::Live(port), Native::Event(c)) if c.session == session => {
                let port = *port;
                #[cfg(feature = "f1")]
                let observed = observation(&c);
                let result = port.consume(client, rx, c);
                #[cfg(feature = "f1")]
                if matches!(result, Outcome::Journal(..)) && client.owns(session, *peer) {
                    self.observed = observed;
                } else {
                    crate::f1_observer::live::finish(observed, now_us, 0, 12, None);
                }
                if let Outcome::Retry(timer) = result {
                    return self.release(port, Some(timer));
                }
                if let Outcome::Fault(error) = result {
                    return self.fail(error);
                }
                if !client.owns(session, *peer) {
                    return self.release(port, None);
                }
                Step::Event(result)
            }
            (State::Releasing(expected), Native::Released(id)) if *expected == id => {
                match ROUTE.write() {
                    Ok(mut route) => *route = None,
                    Err(_) => return self.fail(Error::Unexpected),
                }
                self.state = State::Draining;
                Step::Progress
            }
            _ => Step::Progress,
        }
    }
}

impl crate::radio_task::Driver for Radio {
    type Error = Error;
    fn start(
        &mut self,
        rx: &Receiver,
        s: Session,
        peer: Peer,
        client: Client,
    ) -> Result<(), Error> {
        Radio::start(self, rx, s, peer, client)
    }
    fn recover(&mut self, session: Session) -> crate::supervisor::Dispatch {
        use crate::supervisor::Dispatch::*;
        let (Some((owner, peer, client)), State::Live(port)) = (&self.attempt, &self.state) else {
            return Skipped;
        };
        if *owner != session || !client.owns(session, *peer) {
            return Skipped;
        }
        let Some(conn) = client.connection() else {
            return Skipped;
        };
        // Keep the client valid until the normal disconnect and drain path.
        match port.execute(conn, crate::gatt::Command::Close) {
            Ok(_) => Submitted,
            Err(_) => Rejected,
        }
    }
    fn close(&mut self, session: Session) -> Result<bool, Error> {
        let Some((owner, peer, client)) = self.attempt.as_mut() else {
            return Err(Error::Unexpected);
        };
        if session != *owner {
            return Err(Error::Unexpected);
        }
        let State::Live(port) = &self.state else {
            return Ok(false);
        };
        if !client.owns(session, *peer) {
            return Err(Error::Unexpected);
        }
        let Some(conn) = client.connection() else {
            return Ok(false);
        };
        // Invalidate delivery before the first close and allow a bounded
        // retransmission on exactly the same still-owned handle.
        let _ = client.invalidate(session);
        port.execute(conn, crate::gatt::Command::Close)?;
        Ok(true)
    }
    #[cfg(feature = "f1")]
    fn take_observation(&mut self) -> u64 {
        core::mem::take(&mut self.observed)
    }
    fn poll(&mut self, rx: &mut Receiver) -> Result<crate::radio_task::Signal, Error> {
        use crate::radio_task::Signal;
        Ok(match Radio::poll(self, rx) {
            Step::Empty => Signal::Idle,
            Step::Busy => Signal::Busy,
            Step::Progress | Step::Event(Outcome::Pending | Outcome::Ignored) => Signal::Progress,
            Step::Event(Outcome::Power(level)) => Signal::Power(level),
            Step::Event(Outcome::Subscribed) => Signal::Subscribed,
            Step::Event(Outcome::Journal(u, at)) => Signal::Update(u, at),
            Step::Gap {
                at_us,
                callbacks,
                saturated,
                control_lost,
            } => Signal::Gap {
                at_us,
                callbacks,
                saturated,
                control_lost,
            },
            Step::Released(timer) => Signal::Released(timer),
            Step::Fault(e) | Step::Event(Outcome::Fault(e)) => return Err(e),
            Step::Event(Outcome::Retry(_)) => return Err(Error::Unexpected),
        })
    }
}
