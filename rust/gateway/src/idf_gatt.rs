//! ESP-IDF 5.5.7 Bluedroid command boundary, used only by the target owner.
//! Every accepted asynchronous operation still requires its matching callback.
//! The caller serializes commands, validates native callback identity and
//! drains each session before reuse of native identifiers.
use crate::gatt::{Command, Discovery, Handles, Peer};
use atomfast_core::decoder::{CHARACTERISTIC, SERVICE};
use esp_idf_sys as sys;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Native(i32),
    Ambiguous,
    Unexpected,
}

fn accepted(status: sys::esp_err_t) -> Result<(), Error> {
    if status == sys::ESP_OK {
        Ok(())
    } else {
        Err(Error::Native(status))
    }
}

fn uuid128(id: u128) -> sys::esp_bt_uuid_t {
    // SAFETY: packed length and integer union, no pointers or references.
    let mut uuid: sys::esp_bt_uuid_t = unsafe { core::mem::zeroed() };
    uuid.len = 16;
    uuid.uuid.uuid128 = id.to_le_bytes();
    uuid
}

#[cfg(feature = "f1")]
use core::sync::atomic::{AtomicU32, Ordering};
#[cfg(feature = "f1")]
static BINDING: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "f1")]
pub(crate) fn observed_time() -> u64 {
    // SAFETY: no pointer parameters.
    unsafe { sys::esp_timer_get_time() }.max(0) as u64
}
#[derive(Clone, Copy)]
pub struct Port {
    interface: sys::esp_gatt_if_t,
    peer: Peer,
}

impl Port {
    pub fn new(interface: sys::esp_gatt_if_t, peer: Peer) -> Self {
        #[cfg(feature = "f1")]
        BINDING.store(0, Ordering::Release);
        Self { interface, peer }
    }

    /// Called once for a matching CONNECT event from this interface.
    /// Return the controller index, not an estimate of radiated power.
    pub fn connection_power(
        &self,
        event: &sys::esp_ble_gattc_cb_param_t_gattc_connect_evt_param,
    ) -> Result<sys::esp_power_level_t, Error> {
        if event.remote_bda != self.peer.address
            || event.ble_addr_type != u32::from(self.peer.address_type)
        {
            return Err(Error::Unexpected);
        }
        let kind = sys::esp_ble_enhanced_power_type_t_ESP_BLE_ENHANCED_PWR_TYPE_CONN;
        // SAFETY: the event supplies the controller handle, not the GATT conn_id.
        unsafe {
            accepted(sys::esp_ble_tx_power_set_enhanced(
                kind,
                event.conn_handle,
                sys::esp_power_level_t_ESP_PWR_LVL_P20,
            ))?;
            let level = sys::esp_ble_tx_power_get_enhanced(kind, event.conn_handle);
            if level == sys::esp_power_level_t_ESP_PWR_LVL_INVALID {
                return Err(Error::Unexpected);
            }
            Ok(level)
        }
    }

    /// Copy before returning from the callback. The callback owner must supply
    /// its original session token rather than reconstruct it from conn_id.
    ///
    /// # Safety
    /// The event must be the live notify member of ESP_GATTC_NOTIFY_EVT for
    /// this interface. A non-null value must be readable for value_len bytes
    /// and immutable for this call.
    unsafe fn capture(
        &self,
        session: atomfast_core::decoder::Session,
        at_us: u64,
        event: &sys::esp_ble_gattc_cb_param_t_gattc_notify_evt_param,
    ) -> Option<crate::ble_frame::Frame> {
        #[cfg(feature = "f1")]
        let observed = {
            use crate::f1_observer::live;
            let peer = Peer {
                address: event.remote_bda,
                address_type: self.peer.address_type,
            };
            let bound = event.handle != 0
                && peer == self.peer
                && event.is_notify
                && BINDING.load(Ordering::Acquire)
                    == ((event.conn_id as u32) << 16 | event.handle as u32);
            if event.value.is_null() && event.value_len != 0 {
                live::lost(at_us);
                0
            } else {
                // SAFETY: the live callback guarantees exactly value_len readable bytes.
                let payload = if event.value_len == 0 {
                    &[][..]
                } else {
                    unsafe { core::slice::from_raw_parts(event.value, event.value_len as usize) }
                };
                live::input(
                    at_us,
                    atomfast_core::decoder::Session {
                        device: peer.device(),
                        ..session
                    },
                    event.handle,
                    peer.address_type,
                    bound,
                    payload,
                    observed_time,
                )
            }
        };
        if !event.is_notify || event.remote_bda != self.peer.address {
            #[cfg(feature = "f1")]
            crate::f1_observer::live::finish(
                observed,
                observed_time(),
                0,
                if event.is_notify { 2 } else { 12 },
                None,
            );
            return None;
        }
        let bytes = if event.value_len == 13 && !event.value.is_null() {
            // SAFETY: guaranteed by the SDK callback contract above.
            unsafe { core::slice::from_raw_parts(event.value, 13) }
        } else {
            &[]
        };
        let frame = crate::ble_frame::Frame::capture(session, at_us, event.handle, bytes);
        #[cfg(feature = "f1")]
        let frame = {
            let mut f = frame;
            f.observed = observed;
            f
        };
        Some(frame)
    }

    pub fn open(&self) -> Result<(), Error> {
        if self.peer.address_type > 3 {
            return Err(Error::Unexpected);
        }
        let mut address = self.peer.address;
        // SAFETY: the six bytes are copied by Bluedroid before return.
        accepted(unsafe {
            sys::esp_ble_gattc_open(
                self.interface,
                address.as_mut_ptr(),
                self.peer.address_type.into(),
                true,
            )
        })
    }

    /// Query only after ESP_GATTC_SEARCH_CMPL_EVT. Request two entries
    /// so that duplicate matches cannot silently select the first one.
    pub fn resolve(&self, conn: u16) -> Result<Discovery, Error> {
        fn unique(stage:&str,status: sys::esp_gatt_status_t, count: u16) -> Result<(), Error> {
            crate::idf_f1_start::report(format_args!("GATT {stage} status={status} count={count}"));
            if status != 0 {
                return Err(Error::Native(status as i32));
            }
            if count != 1 {
                return Err(Error::Ambiguous);
            }
            Ok(())
        }
        let mut service = uuid128(SERVICE);
        let mut cccd = uuid128(0);
        cccd.len = 2;
        cccd.uuid.uuid16 = sys::ESP_GATT_UUID_CHAR_CLIENT_CONFIG as u16;
        let mut count = 2;
        // SAFETY: these C records contain integer fields, a boolean and UUID
        // storage. Zero is valid. Both output slots live through each
        // synchronous cache lookup. Inspect only a single confirmed result.
        unsafe {
            let mut services: [sys::esp_gattc_service_elem_t; 2] = core::mem::zeroed();
            unique("service",
                sys::esp_ble_gattc_get_service(
                    self.interface,
                    conn,
                    &mut service,
                    services.as_mut_ptr(),
                    &mut count,
                    0,
                ),
                count,
            )?;
            let range = (services[0].start_handle, services[0].end_handle);
            if range.0 == 0 || range.0 >= range.1 {
                return Err(Error::Unexpected);
            }
            let mut chars: [sys::esp_gattc_char_elem_t; 2] = core::mem::zeroed();
            count = 2;
            unique("characteristic",
                sys::esp_ble_gattc_get_char_by_uuid(
                    self.interface,
                    conn,
                    range.0,
                    range.1,
                    uuid128(CHARACTERISTIC),
                    chars.as_mut_ptr(),
                    &mut count,
                ),
                count,
            )?;
            let value = chars[0].char_handle;
            if value <= range.0 || value >= range.1 {
                return Err(Error::Unexpected);
            }
            let mut descriptors: [sys::esp_gattc_descr_elem_t; 2] = core::mem::zeroed();
            count = 2;
            unique("descriptor",
                sys::esp_ble_gattc_get_descr_by_char_handle(
                    self.interface,
                    conn,
                    value,
                    cccd,
                    descriptors.as_mut_ptr(),
                    &mut count,
                ),
                count,
            )?;
            Ok(Discovery {
                service: SERVICE,
                characteristic: CHARACTERISTIC,
                range,
                handles: Handles {
                    value,
                    cccd: descriptors[0].handle,
                },
                supports_notify: chars[0].properties & sys::ESP_GATT_CHAR_PROP_BIT_NOTIFY as u8
                    != 0,
            })
        }
    }

    /// Do not infer subscription success from this return value.
    pub fn execute(&self, conn: u16, cmd: Command) -> Result<(), Error> {
        let mut address = self.peer.address;
        // SAFETY: Bluedroid copies the address and service filter. The
        // descriptor bytes are deep-copied by btc_gattc_arg_deep_copy.
        let status = unsafe {
            match cmd {
                Command::Search(SERVICE) => {
                    crate::idf_scan::update(self.peer,false);
                    crate::idf_f1_start::report(format_args!("connected service search"));
                    sys::esp_ble_gattc_search_service(self.interface, conn, &mut uuid128(SERVICE))
                }
                Command::Register(value) if value != 0 => sys::esp_ble_gattc_register_for_notify(
                    self.interface,
                    address.as_mut_ptr(),
                    value,
                ),
                Command::WriteWithResponse(handle, mut bytes) if handle != 0 && bytes == [1, 0] => {
                    crate::idf_f1_start::report(format_args!("subscribe request"));
                    sys::esp_ble_gattc_write_char_descr(
                        self.interface,
                        conn,
                        handle,
                        2,
                        bytes.as_mut_ptr(),
                        sys::esp_gatt_write_type_t_ESP_GATT_WRITE_TYPE_RSP,
                        sys::esp_gatt_auth_req_t_ESP_GATT_AUTH_REQ_NONE,
                    )
                }
                Command::Close => {
                    crate::idf_f1_start::report(format_args!("GATT local close"));
                    sys::esp_ble_gattc_close(self.interface, conn)
                },
                _ => return Err(Error::Unexpected),
            }
        };
        accepted(status)
    }
}

/// A copied event never holds a borrowed vendor pointer. Registration has
/// no connection ID, so only a single outstanding owner may consume it.
pub enum Callback {
    Connected(sys::esp_ble_gattc_cb_param_t_gattc_connect_evt_param),
    Opened(u16),
    FailedOpen,
    SearchComplete(u16, bool),
    Registered(u16, bool),
    Written(u16, u16, bool),
    Data(u16, crate::ble_frame::Frame),
    Invalidated,
    Ended(u16),
    CloseFailed(u16),
}

pub struct Captured {
    pub session: atomfast_core::decoder::Session,
    pub at_us: u64,
    pub event: Callback,
    trace:Option<(&'static str,u32,u32)>,
}

impl Port {
    /// Called before queueing, never from the consumer's current session.
    /// Unknown ownership, including a registration after cancellation, must
    /// be passed as None. The native owner must drain old callbacks before
    /// assigning a new epoch to a reused interface.
    ///
    /// # Safety
    /// The tag must describe the active variant of the live Bluedroid union.
    /// Notification storage must meet the requirements of Port::capture.
    unsafe fn copy_event(
        &self,
        owner: Option<atomfast_core::decoder::Session>,
        at_us: u64,
        interface: sys::esp_gatt_if_t,
        tag: sys::esp_gattc_cb_event_t,
        data: &sys::esp_ble_gattc_cb_param_t,
    ) -> Option<Captured> {
        let session = owner?;
        if self.interface != interface || session.device != self.peer.device() {
            #[cfg(feature = "f1")]
            if tag == sys::esp_gattc_cb_event_t_ESP_GATTC_NOTIFY_EVT {
                crate::f1_observer::live::lost(at_us);
            }
            return None;
        }
        // SAFETY: read exactly the discriminated member during this callback.
        let mut trace=None;
        let event = unsafe {
            match tag {
                sys::esp_gattc_cb_event_t_ESP_GATTC_CONNECT_EVT => {
                    let e = data.connect;
                    trace=Some(("connect",0 as u32,0 as u32));
                    if e.remote_bda != self.peer.address
                        || e.ble_addr_type != u32::from(self.peer.address_type)
                    {
                        return None;
                    }
                    Callback::Connected(e)
                }
                sys::esp_gattc_cb_event_t_ESP_GATTC_OPEN_EVT => {
                    let e = data.open;
                    trace=Some(("open",e.status as u32,0 as u32));
                    if e.remote_bda != self.peer.address {
                        return None;
                    }
                    if e.status == 0 {
                        Callback::Opened(e.conn_id)
                    } else {
                        Callback::FailedOpen
                    }
                }
                sys::esp_gattc_cb_event_t_ESP_GATTC_SEARCH_CMPL_EVT => {
                    let e = data.search_cmpl;
                    trace=Some(("search",e.status as u32,0 as u32));
                    Callback::SearchComplete(e.conn_id, e.status == 0)
                }
                sys::esp_gattc_cb_event_t_ESP_GATTC_REG_FOR_NOTIFY_EVT => {
                    let e = data.reg_for_notify;
                    trace=Some(("register",e.status as u32,0 as u32));
                    Callback::Registered(e.handle, e.status == 0)
                }
                sys::esp_gattc_cb_event_t_ESP_GATTC_WRITE_DESCR_EVT => {
                    let e = data.write;
                    trace=Some(("cccd",e.status as u32,0 as u32));
                    Callback::Written(e.conn_id, e.handle, e.status == 0)
                }
                sys::esp_gattc_cb_event_t_ESP_GATTC_NOTIFY_EVT => Callback::Data(
                    data.notify.conn_id,
                    self.capture(session, at_us, &data.notify)?,
                ),
                sys::esp_gattc_cb_event_t_ESP_GATTC_SRVC_CHG_EVT => {
                    if data.srvc_chg.remote_bda != self.peer.address {
                        return None;
                    }
                    Callback::Invalidated
                }
                sys::esp_gattc_cb_event_t_ESP_GATTC_CLOSE_EVT => {
                    let e = data.close;
                    trace=Some(("close",e.status as u32,e.reason as u32));
                    if e.remote_bda != self.peer.address {
                        return None;
                    }
                    if e.status == 0 {
                        Callback::Ended(e.conn_id)
                    } else {
                        Callback::CloseFailed(e.conn_id)
                    }
                }
                sys::esp_gattc_cb_event_t_ESP_GATTC_DISCONNECT_EVT => {
                    let e = data.disconnect;
                    trace=Some(("disconnect",0 as u32,e.reason as u32));
                    if e.remote_bda != self.peer.address {
                        return None;
                    }
                    Callback::Ended(e.conn_id)
                }
                _ => return None,
            }
        };
        Some(Captured {
            session,
            at_us,
            event,trace,
        })
    }
}

#[must_use]
pub enum Outcome {
    Ignored,
    Pending,
    Power(sys::esp_power_level_t),
    Subscribed,
    Journal(atomfast_core::ledger::Update, u64),
    Retry(crate::gatt::RetryTimer),
    /// Do not reuse the interface until the owner reconciles this failure.
    Fault(Error),
}

impl Port {
    /// Single-consumer entry point. Journal results must be committed before
    /// consuming the next event. A failed command never implies completion.
    pub fn consume(
        &self,
        client: &mut crate::gatt::Client,
        rx: &mut crate::ble::Receiver,
        captured: Captured,
    ) -> Outcome {
        let Captured {
            session,
            at_us,
            event,..
        } = captured;
        if !client.owns(session, self.peer) {
            return Outcome::Ignored;
        }
        let command = match event {
            Callback::Ended(conn) => {
                return client
                    .schedule_after_end(rx, session, Some(conn), at_us)
                    .map_or(Outcome::Ignored, Outcome::Retry)
            }
            Callback::FailedOpen => {
                return client
                    .schedule_after_end(rx, session, None, at_us)
                    .map_or(Outcome::Ignored, Outcome::Retry)
            }
            Callback::CloseFailed(conn) if client.connection() == Some(conn) => {
                return Outcome::Fault(Error::Unexpected)
            }
            Callback::CloseFailed(_) => return Outcome::Ignored,
            Callback::Opened(conn) => {
                if rx.owns(session) {
                    client.opened_at(session, self.peer, conn, at_us)
                } else {
                    // Retain the native handle for close without refreshing a revoked session.
                    let _ = client.opened(session, self.peer, conn);
                    client.invalidate(session)
                }
            }
            _ if !rx.owns(session) => client.invalidate(session),
            Callback::Connected(e) => {
                crate::idf_f1_start::report(format_args!("GATT initial interval_us={} latency={} timeout_ms={}",
                    u32::from(e.conn_params.interval)*1250,e.conn_params.latency,u32::from(e.conn_params.timeout)*10));
                return self
                    .connection_power(&e)
                    .map_or_else(Outcome::Fault, Outcome::Power)
            }
            Callback::SearchComplete(conn, ok) => {
                if client.connection() != Some(conn) {
                    return Outcome::Ignored;
                }
                let discovery = if ok {self.resolve(conn).inspect_err(|e|crate::idf_f1_start::report(format_args!("GATT resolve {e:?}"))).ok()} else {None};
                client.discovered(session, conn, discovery)
            }
            Callback::Registered(handle, ok) => {
                let cmd = client.registered(session, handle, ok);
                #[cfg(feature = "f1")]
                if matches!(cmd, Command::WriteWithResponse(..)) {
                    if let Some(conn) = client.connection() {
                        BINDING.store((conn as u32) << 16 | handle as u32, Ordering::Release);
                    }
                }
                cmd
            }
            Callback::Written(conn, handle, ok) => {
                client.written(rx, session, conn, handle, ok, at_us)
            }
            Callback::Invalidated => client.invalidate(session),
            Callback::Data(conn, frame) => {
                if client.connection() != Some(conn) {
                    return Outcome::Ignored;
                }
                return match client.dispatch(rx, &frame) {
                    Ok(Some(update)) => Outcome::Journal(update, frame.at_us),
                    Ok(None) => {crate::idf_f1_start::report(format_args!("GATT notify ignored"));Outcome::Ignored},
                    Err(_) => Outcome::Fault(Error::Unexpected),
                };
            }
        };
        match command {
            Command::Ignore => Outcome::Ignored,
            Command::Ready => {
                crate::idf_scan::update(self.peer,true);
                Outcome::Subscribed
            },
            _ => match client.connection() {
                Some(conn) => match self.execute(conn, command) {
                    Ok(()) => Outcome::Pending,
                    Err(error) => {
                        client.invalidate(session);
                        Outcome::Fault(error)
                    }
                },
                None => Outcome::Fault(Error::Unexpected),
            },
        }
    }
}

#[path = "idf_radio.rs"]
pub mod radio;
