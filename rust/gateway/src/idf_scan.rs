//! ESP-IDF 5.5.7 legacy GAP scan. A single callback owner for this boot.
//! Consume in BTC callback order. Never infer completion from a command return.
use crate::{
    ble::plus2,
    discovery::{Event, Input, Packet, Scanner},
    gatt::Peer,
    radio_pipe::{channel, Consumer, Producer, Read},
};
use core::sync::atomic::{AtomicU32, Ordering};
use esp_idf_sys as sys;
use std::sync::OnceLock;
static QUEUE: OnceLock<Producer<Input>> = OnceLock::new();
static EPOCH: AtomicU32 = AtomicU32::new(0);
// Diagnostic-only handoff. GAP updates have no GATT session token and must
// never advance, confirm or close a link.
enum Notice { Scan(u32), Update([u8; 6],u32,u16,u16,u16,u64) }
// Only the main task reads or writes this filter. Never lock in the callback.
static REQUESTED: std::sync::Mutex<Option<[u8; 6]>> = std::sync::Mutex::new(None);
static NOTICES: OnceLock<Producer<Notice>> = OnceLock::new();
const FAST:(u16,u16)=(6,12);
const RELAX:(u16,u16)=(36,80);
const TIMEOUT:u16=500;
pub(crate) fn update(peer:Peer,relax:bool) {
    // GATT supplies its validated peer on service search and subscription.
    if peer.address_type > 3 { return; }
    if let Ok(mut address) = REQUESTED.lock() {
        *address = Some(peer.address);
    }
    let (min_int,max_int)=if relax {RELAX}else{FAST};
    let mut p=sys::esp_ble_conn_update_params_t{bda:peer.address,min_int,max_int,latency:0,timeout:TIMEOUT};
    // SAFETY: valid peer, native API copies the complete parameters.
    let rc=unsafe {sys::esp_ble_gap_update_conn_params(&mut p)};
    crate::idf_f1_start::report(format_args!("GAP request min={min_int} max={max_int} latency=0 timeout={TIMEOUT} rc={rc}"));
}

unsafe extern "C" fn receive(
    tag: sys::esp_gap_ble_cb_event_t,
    param: *mut sys::esp_ble_gap_cb_param_t,
) {
    let Some(q) = QUEUE.get() else {
        return;
    };
    let epoch = EPOCH.load(Ordering::Acquire);
    if let Some(out)=NOTICES.get() {
        if tag==sys::esp_gap_ble_cb_event_t_ESP_GAP_BLE_UPDATE_CONN_PARAMS_EVT {
            if param.is_null(){out.lost(false);return;}
            // SAFETY: tag selects this union member. Copy scalar fields only.
            let e=unsafe {(*param).update_conn_params};
            let at=unsafe {sys::esp_timer_get_time()} as u64;
            out.offer(Notice::Update(e.bda,e.status,e.conn_int,e.latency,e.timeout,at),false);
            return;
        }
        if epoch==0 && tag==sys::esp_gap_ble_cb_event_t_ESP_GAP_BLE_SCAN_PARAM_SET_COMPLETE_EVT {
            if param.is_null(){out.lost(false);return;}
            // SAFETY: only the completion status for the initial configuration.
            out.offer(Notice::Scan(unsafe {(*param).scan_param_cmpl.status}),false);
            return;
        }
    }
    if epoch == 0 {
        return;
    }
    if param.is_null() {
        q.lost(true);
        return;
    }
    // SAFETY: callback-scoped discriminated ESP-IDF union. Access only
    // initialized fields of the indicated subtype and copy scan data inline.
    let (at, event) = unsafe {
        let Ok(at) = u64::try_from(sys::esp_timer_get_time()) else {
            q.lost(true);
            return;
        };
        let e = match tag {
            sys::esp_gap_ble_cb_event_t_ESP_GAP_BLE_SCAN_PARAM_SET_COMPLETE_EVT => {
                Event::Configured((*param).scan_param_cmpl.status == 0)
            }
            sys::esp_gap_ble_cb_event_t_ESP_GAP_BLE_SCAN_START_COMPLETE_EVT => {
                Event::Started((*param).scan_start_cmpl.status == 0)
            }
            sys::esp_gap_ble_cb_event_t_ESP_GAP_BLE_SCAN_STOP_COMPLETE_EVT => {
                Event::Stopped((*param).scan_stop_cmpl.status == 0)
            }
            sys::esp_gap_ble_cb_event_t_ESP_GAP_BLE_SCAN_RESULT_EVT => {
                let v = &(*param).scan_rst;
                match v.search_evt {
                    sys::esp_gap_search_evt_t_ESP_GAP_SEARCH_INQ_CMPL_EVT => Event::Ended,
                    sys::esp_gap_search_evt_t_ESP_GAP_SEARCH_INQ_DISCARD_NUM_EVT => Event::Lost,
                    sys::esp_gap_search_evt_t_ESP_GAP_SEARCH_INQ_RES_EVT => {
                        let (Ok(rssi), Ok(address_type)) =
                            (i8::try_from(v.rssi), u8::try_from(v.ble_addr_type))
                        else {
                            return;
                        };
                        Event::Found(Packet {
                            peer: Peer {
                                address: v.bda,
                                address_type,
                            },
                            rssi,
                            bytes: v.ble_adv,
                            adv: v.adv_data_len,
                            response: v.scan_rsp_len,
                        })
                    }
                    _ => return,
                }
            }
            _ => return,
        };
        (at, e)
    };
    let control = !matches!(event, Event::Found(_) | Event::Lost);
    q.offer(Input { epoch, at, event }, control);
}

pub struct Gap {
    input: Consumer<Input>,
    notices:Consumer<Notice>,
}
impl Gap {
    /// # Safety
    /// The caller exclusively owns GAP and the enabled Bluedroid host.
    pub unsafe fn install() -> Result<Self, i32> {
        // SAFETY: single boot owner, no callback may be displaced.
        if unsafe { sys::esp_ble_gap_get_callback() }.is_some() {
            return Err(sys::ESP_ERR_INVALID_STATE);
        }
        let (info,notices)=channel(8);
        NOTICES.set(info).map_err(|_|sys::ESP_ERR_INVALID_STATE)?;
        let (tx, input) = channel(64);
        QUEUE.set(tx).map_err(|_| sys::ESP_ERR_INVALID_STATE)?;
        // SAFETY: callback and producer remain valid through the whole boot.
        let rc = unsafe { sys::esp_ble_gap_register_callback(Some(receive)) };
        if rc != sys::ESP_OK {
            return Err(rc);
        }
        Ok(Self { input,notices })
    }
    pub(crate) fn prime(&mut self,peer:Peer){
        let mut bda=peer.address;
        // SAFETY: verified saved peer; the SDK copies the six bytes.
        let rc=unsafe {sys::esp_ble_gap_set_prefer_conn_params(bda.as_mut_ptr(),FAST.0,FAST.1,0,TIMEOUT)};
        crate::idf_f1_start::report(format_args!("GAP prefer min=6 max=12 latency=0 timeout={TIMEOUT} rc={rc}"));
        // Epoch zero configures only. It cannot initiate a scan.
        let queued=self.configure(0);
        crate::idf_f1_start::report(format_args!("GAP scan config queued={queued}"));
    }
}
impl Scanner for Gap {
    fn telemetry(&mut self) {
        use crate::idf_f1_start::report;
        let Some(q)=NOTICES.get() else{return};
        match self.notices.next(q) {
            Read::Item(Notice::Scan(status))=>report(format_args!("GAP scan config status={status}")),
            Read::Item(Notice::Update(bda,..))
                if !REQUESTED.lock().is_ok_and(|address| *address == Some(bda)) => (),
            Read::Item(Notice::Update(_,0,interval,latency,timeout,at))=>report(format_args!(
                "GAP actual interval_us={} latency={latency} timeout_ms={} at_us={at}",u32::from(interval)*1250,u32::from(timeout)*10)),
            Read::Item(Notice::Update(_,status,_,_,_,at))=>report(format_args!("GAP update status={status} at_us={at}")),
            Read::Gap{callbacks,..}=>report(format_args!("GAP telemetry lost={callbacks}")),
            Read::Empty=>()
        }
    }
    fn configure(&mut self, epoch: u32) -> bool {
        let mut params = sys::esp_ble_scan_params_t {
            scan_type: sys::esp_ble_scan_type_t_BLE_SCAN_TYPE_ACTIVE,
            own_addr_type: sys::esp_ble_addr_type_t_BLE_ADDR_TYPE_PUBLIC,
            scan_filter_policy: sys::esp_ble_scan_filter_t_BLE_SCAN_FILTER_ALLOW_ALL,
            scan_interval: plus2::ACTIVE_SCAN_INTERVAL,
            scan_window: plus2::ACTIVE_SCAN_WINDOW,
            scan_duplicate: sys::esp_ble_scan_duplicate_t_BLE_SCAN_DUPLICATE_DISABLE,
        };
        EPOCH.store(epoch, Ordering::Release);
        // SAFETY: the GAP API copies the scalar parameters into its request.
        unsafe { sys::esp_ble_gap_set_scan_params(&mut params) == sys::ESP_OK }
    }
    fn start(&mut self) -> bool {
        // SAFETY: only after parameter completion. SDK timeout backs up the 20s timer.
        unsafe { sys::esp_ble_gap_start_scanning(22) == sys::ESP_OK }
    }
    fn stop(&mut self) -> bool {
        // SAFETY: serialized by the discovery owner.
        unsafe { sys::esp_ble_gap_stop_scanning() == sys::ESP_OK }
    }
    fn next(&mut self) -> Option<Input> {
        match self.input.next(QUEUE.get()?) {
            Read::Empty => None,
            Read::Item(e) => Some(e),
            Read::Gap { control_lost, .. } => Some(Input {
                epoch: EPOCH.load(Ordering::Acquire),
                at: 0,
                event: if control_lost {
                    Event::Fault
                } else {
                    Event::Lost
                },
            }),
        }
    }
}
