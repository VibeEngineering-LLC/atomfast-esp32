//! ESP-IDF 5.5.7. Single boot owner. Use RAM storage, so the Wi-Fi driver
//! never replaces application settings or persists provisioning credentials.
use crate::{
    network::{Credentials, Station},
    wifi::{Action, Recovery},
};
use core::sync::atomic::{AtomicBool, Ordering};
use core::ptr::{addr_of, addr_of_mut, null};
use esp_idf_sys as sys;
use std::net::Ipv4Addr;
const STA: u32 = sys::wifi_mode_t_WIFI_MODE_STA;
const BOTH: u32 = sys::wifi_mode_t_WIFI_MODE_APSTA;
const WPA2: u32 = sys::wifi_auth_mode_t_WIFI_AUTH_WPA2_PSK;
fn check(rc: i32) -> Result<(), i32> {
    if rc == sys::ESP_OK {
        Ok(())
    } else {
        Err(rc)
    }
}

// Mirrors esp_wifi.h WIFI_INIT_CONFIG_DEFAULT, including target-dependent fields.
fn defaults() -> sys::wifi_init_config_t {
    sys::wifi_init_config_t {
        osi_funcs: addr_of_mut!(sys::g_wifi_osi_funcs),
        // SAFETY: immutable function table from the linked SDK.
        wpa_crypto_funcs: unsafe { sys::g_wifi_default_wpa_crypto_funcs },
        static_rx_buf_num: sys::CONFIG_ESP_WIFI_STATIC_RX_BUFFER_NUM as _,
        dynamic_rx_buf_num: sys::CONFIG_ESP_WIFI_DYNAMIC_RX_BUFFER_NUM as _,
        tx_buf_type: sys::CONFIG_ESP_WIFI_TX_BUFFER_TYPE as _,
        static_tx_buf_num: sys::WIFI_STATIC_TX_BUFFER_NUM as _,
        dynamic_tx_buf_num: sys::WIFI_DYNAMIC_TX_BUFFER_NUM as _,
        rx_mgmt_buf_type: sys::CONFIG_ESP_WIFI_DYNAMIC_RX_MGMT_BUF as _,
        rx_mgmt_buf_num: sys::WIFI_RX_MGMT_BUF_NUM_DEF as _,
        cache_tx_buf_num: sys::WIFI_CACHE_TX_BUFFER_NUM as _,
        csi_enable: sys::WIFI_CSI_ENABLED as _,
        ampdu_rx_enable: sys::WIFI_AMPDU_RX_ENABLED as _,
        ampdu_tx_enable: sys::WIFI_AMPDU_TX_ENABLED as _,
        amsdu_tx_enable: sys::WIFI_AMSDU_TX_ENABLED as _,
        nvs_enable: sys::WIFI_NVS_ENABLED as _,
        nano_enable: sys::WIFI_NANO_FORMAT_ENABLED as _,
        rx_ba_win: sys::WIFI_DEFAULT_RX_BA_WIN as _,
        wifi_task_core_id: sys::WIFI_TASK_CORE_ID as _,
        beacon_max_len: sys::WIFI_SOFTAP_BEACON_MAX_LEN as _,
        mgmt_sbuf_num: sys::WIFI_MGMT_SBUF_NUM as _,
        feature_caps: sys::WIFI_FEATURE_CAPS as _,
        sta_disconnected_pm: sys::WIFI_STA_DISCONNECTED_PM_ENABLED != 0,
        espnow_max_encrypt_num: sys::CONFIG_ESP_WIFI_ESPNOW_MAX_ENCRYPT_NUM as _,
        tx_hetb_queue_num: sys::WIFI_TX_HETB_QUEUE_NUM as _,
        dump_hesigb_enable: sys::WIFI_DUMP_HESIGB_ENABLED != 0,
        wifi_task_stack_size: sys::WIFI_TASK_STACK_SIZE as _,
        magic: sys::WIFI_INIT_CONFIG_MAGIC as _,
    }
}

// Construct both SDK defaults explicitly to propagate allocation and attach
// errors instead of the aborting default helper in wifi_default.c.
fn interface(ap: bool) -> Result<*mut sys::esp_netif_t, i32> {
    // SAFETY: default descriptors are SDK statics. The boot owner creates each
    // interface once, keeps it for the whole boot and never frees it in use.
    unsafe {
        let (base, stack) = if ap {
            (
                addr_of!(sys::_g_esp_netif_inherent_ap_config),
                sys::_g_esp_netif_netstack_default_wifi_ap,
            )
        } else {
            (
                addr_of!(sys::_g_esp_netif_inherent_sta_config),
                sys::_g_esp_netif_netstack_default_wifi_sta,
            )
        };
        let net = sys::esp_netif_new(&sys::esp_netif_config_t {
            base,
            stack,
            driver: null(),
        });
        if net.is_null() {
            return Err(sys::ESP_ERR_NO_MEM);
        }
        if ap {
            check(sys::esp_netif_attach_wifi_ap(net))?;
            check(sys::esp_wifi_set_default_wifi_ap_handlers())?;
        } else {
            check(sys::esp_netif_attach_wifi_station(net))?;
            check(sys::esp_wifi_set_default_wifi_sta_handlers())?;
        }
        Ok(net)
    }
}
// The single Wi-Fi owner starts at most one association. Keep the gate
// closed through association and DHCP, until the driver reports disconnect.
static STA_BUSY: AtomicBool = AtomicBool::new(false);
fn disconnect_event() {
    STA_BUSY.store(false, Ordering::Release);
}
unsafe extern "C" fn disconnected(
    _: *mut core::ffi::c_void, _: sys::esp_event_base_t, _: i32, _: *mut core::ffi::c_void,
) {
    disconnect_event();
}

const DHCP_WAIT: u64 = 60_000_000;
const RETRY_DELAY: u64 = 10_000_000;
#[derive(Clone, Copy)]
enum Dhcp {
    Idle,
    Waiting(u64),
    // A failed disconnect is retried. A successful one must produce an event.
    Draining { failed_at: Option<u64> },
    Portal(u64),
}
pub struct Wifi {
    dhcp: Dhcp,
    station: *mut sys::esp_netif_t,
    setup: *mut sys::esp_netif_t,
    reported:[Option<Ipv4Addr>;2],
    setup_only: bool,
    recovery: Recovery,
}
pub struct State {
    pub isolated: bool,
    pub station: Option<Ipv4Addr>,
    pub setup: Option<Ipv4Addr>,
    pub closing: bool,
    pub action: Action,
}
fn ip(net: *mut sys::esp_netif_t) -> Result<Option<Ipv4Addr>, i32> {
    let mut info = sys::esp_netif_ip_info_t::default();
    // SAFETY: only called with retained handles returned by interface().
    unsafe {
        if !sys::esp_netif_is_netif_up(net) {
            return Ok(None);
        }
        check(sys::esp_netif_get_ip_info(net, &mut info))?;
    }
    Ok((info.ip.addr != 0).then(|| Ipv4Addr::from(info.ip.addr.to_ne_bytes())))
}
impl Wifi {
    /// # Safety
    /// Call once after NVS initialization, before creating any netif or event
    /// loop. No other owner may configure Wi-Fi. On initial failure continue
    /// offline until reboot. Never retry a partially initialized SDK.
    pub unsafe fn start(
        now: u64,
        sta: Option<Station<'_>>,
        ap: Credentials<'_>,
    ) -> Result<Self, i32> {
        // SAFETY: caller guarantees boot ownership. Configs are copied by
        // the driver synchronously. No interface starts until AP is protected.
        unsafe {
            check(sys::esp_netif_init())?;
            check(sys::esp_event_loop_create_default())?;
            let station = interface(false)?;
            let setup = interface(true)?;
            check(sys::esp_wifi_init(&defaults()))?;
            check(sys::esp_wifi_set_storage(
                sys::wifi_storage_t_WIFI_STORAGE_RAM,
            ))?;
            check(sys::esp_wifi_set_mode(BOTH))?;
            let mut config = sys::wifi_config_t::default();
            let setup_cfg = &mut config.ap;
            setup_cfg.ssid_len = ap.copy_to(&mut setup_cfg.ssid, &mut setup_cfg.password);
            setup_cfg.channel = 1;
            setup_cfg.authmode = WPA2;
            setup_cfg.pairwise_cipher = sys::wifi_cipher_type_t_WIFI_CIPHER_TYPE_CCMP;
            setup_cfg.max_connection = 2;
            setup_cfg.beacon_interval = 100;
            setup_cfg.dtim_period = 2;
            setup_cfg.pmf_cfg.capable = true;
            check(sys::esp_wifi_set_config(
                sys::wifi_interface_t_WIFI_IF_AP,
                &mut config,
            ))?;
            let configured = sta.is_some();
            if let Some(credentials) = sta {
                let mut cfg = sys::wifi_config_t::default();
                let s = &mut cfg.sta;
                credentials.copy_to(&mut s.ssid, &mut s.password);
                s.threshold.authmode = if credentials.passphrase_len() == 0 {
                    sys::wifi_auth_mode_t_WIFI_AUTH_OPEN
                } else {
                    WPA2
                };
                s.pmf_cfg.capable = true;
                check(sys::esp_wifi_set_config(
                    sys::wifi_interface_t_WIFI_IF_STA,
                    &mut cfg,
                ))?;
                check(sys::esp_wifi_set_mode(STA))?;
                check(sys::esp_event_handler_register(
                    sys::WIFI_EVENT,
                    sys::wifi_event_t_WIFI_EVENT_STA_DISCONNECTED as i32,
                    Some(disconnected),
                    core::ptr::null_mut(),
                ))?;
            }
            // With no saved station, keep APSTA for discovery only. Neither
            // connect nor persist a candidate returned by a survey.
            check(sys::esp_wifi_start())?;
            Ok(Self {
                station,
                setup,
                reported:[None,None],
                setup_only: !configured,
                dhcp: Dhcp::Idle,
                recovery: Recovery::new(now, configured),
            })
        }
    }
    /// Invoke on the network owner, separate from BLE callbacks. A failed
    /// operation is reported to the caller, never interpreted as connectivity.
    pub fn poll(&mut self, now: u64) -> Result<State, i32> {
        let mut mode = 0;
        // SAFETY: driver remains initialized under exclusive Wifi ownership.
        unsafe { check(sys::esp_wifi_get_mode(&mut mode))? }
        // Sample the event gate before querying the live driver and netif.
        // A disconnect during this poll is confirmed on the following turn.
        let busy = STA_BUSY.load(Ordering::Acquire);
        // SAFETY: initialized driver and writable stack record.
        let link = unsafe { sys::esp_wifi_sta_get_ap_info(&mut sys::wifi_ap_record_t::default()) };
        let address = if mode == STA || mode == BOTH {
            ip(self.station)?
        } else {
            None
        };
        let ap = mode == BOTH || mode == sys::wifi_mode_t_WIFI_MODE_AP;
        let setup = if ap { ip(self.setup)? } else { None };
        let associated = link == sys::ESP_OK;
        let disconnected = !busy && link == sys::ESP_ERR_WIFI_NOT_CONNECT && address.is_none();
        let mut station = address.filter(|_| associated && busy && !self.setup_only);
        let mut drop_link = false;
        let mut hold = false;
        match self.dhcp {
            Dhcp::Draining { failed_at } => {
                // A late DHCP lease cannot authorize STA after teardown began.
                station = None;
                if disconnected {
                    self.dhcp = Dhcp::Portal(now);
                    hold = true;
                } else if associated && failed_at.is_some_and(|t| now.saturating_sub(t) >= RETRY_DELAY) {
                    drop_link = true;
                }
            }
            Dhcp::Portal(t) if now.saturating_sub(t) < RETRY_DELAY => {
                station = None;
                hold = true;
            }
            _ if associated && station.is_none() && !self.setup_only => {
                if let Dhcp::Waiting(start) = self.dhcp {
                    drop_link = now.saturating_sub(start) >= DHCP_WAIT;
                } else {
                    self.dhcp = Dhcp::Waiting(now);
                }
            }
            _ => self.dhcp = Dhcp::Idle,
        }
        if drop_link {
            // Re-arm before the call: an older notification is insufficient,
            // and the SDK is allowed to deliver the new event synchronously.
            STA_BUSY.store(true, Ordering::Release);
            self.dhcp = Dhcp::Draining { failed_at: None };
            // SAFETY: the sole initialized Wi-Fi owner observed an associated STA.
            if let Err(rc) = check(unsafe { sys::esp_wifi_disconnect() }) {
                self.dhcp = Dhcp::Draining { failed_at: Some(now) };
                return Err(rc);
            }
        }
        for (i,name,addr) in [(0,"AP",setup),(1,"STA",station)] {
            if self.reported[i]!=addr {
                self.reported[i]=addr;
                if let Some(ip)=addr {crate::idf_f1_start::report(format_args!("IP {name} {ip}"));}
            }
        }
        let mut action = if hold && ap {
            Action::Idle
        } else {
            self.recovery.step(now, station.is_some(), ap)
        };
        if action == Action::Connect {
            // A skipped retry is reconsidered on the normal ten-second cadence.
            if hold || !disconnected || scan::busy() {
                action = Action::Idle;
            } else if mode == BOTH {
                let mut clients = sys::wifi_sta_list_t::default();
                // SAFETY: APSTA mode, caller owns the complete output structure.
                check(unsafe { sys::esp_wifi_ap_get_sta_list(&mut clients) })?;
                if clients.num != 0 {
                    action = Action::Idle;
                }
            }
        }
        // SAFETY: AP security is installed before the initial start and
        // remains in driver RAM. No subsequent config changes are permitted.
        unsafe {
            match action {
                Action::Connect if !self.setup_only => {
                    STA_BUSY.store(true, Ordering::Release);
                    if let Err(rc) = check(sys::esp_wifi_connect()) {
                        STA_BUSY.store(false, Ordering::Release);
                        return Err(rc);
                    }
                }
                Action::Connect => return Err(sys::ESP_ERR_INVALID_STATE),
                Action::EnableAp => check(sys::esp_wifi_set_mode(BOTH))?,
                Action::DisableAp => check(sys::esp_wifi_set_mode(STA))?,
                Action::Idle | Action::Warn => (),
            }
        }
        Ok(State {
            isolated: mode == BOTH && setup.is_some() && disconnected && action != Action::Connect,
            station,
            setup: if action == Action::DisableAp {
                None
            } else {
                setup
            },
            closing: self.recovery.closing() && action != Action::DisableAp,
            action,
        })
    }
}

impl State {
    pub fn apply(
        &self,
        server: &mut crate::transport::Server<'_>,
        system: &mut crate::http::System,
    ) {
        // Drop buffered AP requests while STA is connecting, including pre-DHCP.
        let setup = self.setup.filter(|_| self.isolated || self.station.is_some());
        server.update_interfaces(self.station, setup);
        server.portal_mode(self.isolated);
        system.wifi_connected = self.station.is_some();
        system.setup_active = self.setup.is_some();
        system.setup_closing = self.closing && system.setup_active;
    }
}

pub(crate) mod scan {
    use std::vec::Vec;
    use core::{ffi::c_void,ptr::null_mut,sync::atomic::{AtomicU32,Ordering}};
    use esp_idf_sys as sys;
    // Only an isolated AP can initiate an explicit survey.
    static BUSY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
    pub(crate) fn busy() -> bool { BUSY.load(Ordering::Acquire) }
    static EVENT:AtomicU32=AtomicU32::new(0);
    unsafe extern "C" fn done(_: *mut c_void,_:sys::esp_event_base_t,_:i32,p:*mut c_void) {
        // SAFETY: registered only for WIFI_EVENT_SCAN_DONE. No pointer is retained.
        let success=!p.is_null() && unsafe{(*p.cast::<sys::wifi_event_sta_scan_done_t>()).status==0};
        EVENT.store(if success {1}else{2},Ordering::Release);
    }
    pub(crate) fn register()->i32 {
        // SAFETY: the boot owner already created the default event loop.
        unsafe{sys::esp_event_handler_register(sys::WIFI_EVENT,sys::wifi_event_t_WIFI_EVENT_SCAN_DONE as i32,Some(done),null_mut())}
    }
    pub(crate) fn start(limit:u8)->i32{
        EVENT.store(0,Ordering::Release);
        let mut cfg=sys::wifi_scan_config_t{
            show_hidden:false,coex_background_scan:true,home_chan_dwell_time:90,
            max_scan_ap_num:limit,..Default::default()
        };
        cfg.scan_time.active.max=40;
        // SAFETY: the SDK copies the config, SSID and BSSID filters are null.
        let rc = unsafe{sys::esp_wifi_scan_start(&cfg,false)};
        BUSY.store(rc == sys::ESP_OK, Ordering::Release);
        rc
    }

    pub(crate) fn event()->u32 {
        let status = EVENT.swap(0,Ordering::AcqRel);
        if status != 0 { BUSY.store(false, Ordering::Release); }
        status
    }

    pub(crate) fn stop() {
        // SAFETY: single boot owner, scan deadline expired.
        unsafe { sys::esp_wifi_scan_stop(); }
        BUSY.store(false, Ordering::Release);
    }

    pub(crate) fn clear() {
        // SAFETY: the sole scan owner discarded the result on failure.
        unsafe { sys::esp_wifi_clear_ap_list(); }
    }

    pub(crate) fn records(limit:u8, mut visit:impl FnMut([u8;33], i8, u32))->i32 {
        let mut ap=Vec::new();
        if ap.try_reserve_exact(limit as usize).is_err() {return sys::ESP_ERR_NO_MEM}
        ap.resize_with(limit as usize,sys::wifi_ap_record_t::default);
        let mut n=u16::from(limit);
        // SAFETY: n matches the initialized buffer. Only copied fields escape.
        let rc=unsafe{sys::esp_wifi_scan_get_ap_records(&mut n,ap.as_mut_ptr())};
        if rc==0 {
            for a in ap.iter().take(n as usize) {visit(a.ssid,a.rssi,a.authmode)}
        }
        rc
    }
}
