//! ESP-IDF 5.5.7, ESP32-S3. The controller uses Espressif's esp32c3
//! header for this chip. Keep the initializer exhaustive across SDK changes.
use crate::idf_gatt::radio::Radio;
use crate::radio_task::Task;
use crate::{config::Selection, gatt::Peer};
use esp_idf_sys as sys;

fn controller_config() -> sys::esp_bt_controller_config_t {
    sys::esp_bt_controller_config_t {
        magic: sys::ESP_BT_CTRL_CONFIG_MAGIC_VAL as _,
        version: sys::ESP_BT_CTRL_CONFIG_VERSION as _,
        controller_task_stack_size: sys::ESP_TASK_BT_CONTROLLER_STACK as _,
        controller_task_prio: sys::ESP_TASK_BT_CONTROLLER_PRIO as _,
        controller_task_run_cpu: sys::CONFIG_BT_CTRL_PINNED_TO_CORE as _,
        bluetooth_mode: sys::CONFIG_BT_CTRL_MODE_EFF as _,
        ble_max_act: sys::CONFIG_BT_CTRL_BLE_MAX_ACT_EFF as _,
        sleep_mode: sys::CONFIG_BT_CTRL_SLEEP_MODE_EFF as _,
        sleep_clock: sys::CONFIG_BT_CTRL_SLEEP_CLOCK_EFF as _,
        ble_st_acl_tx_buf_nb: sys::CONFIG_BT_CTRL_BLE_STATIC_ACL_TX_BUF_NB as _,
        ble_hw_cca_check: sys::CONFIG_BT_CTRL_HW_CCA_EFF as _,
        ble_adv_dup_filt_max: sys::CONFIG_BT_CTRL_ADV_DUP_FILT_MAX as _,
        coex_param_en: false,
        ce_len_type: sys::CONFIG_BT_CTRL_CE_LENGTH_TYPE_EFF as _,
        coex_use_hooks: false,
        hci_tl_type: sys::CONFIG_BT_CTRL_HCI_TL_EFF as _,
        hci_tl_funcs: core::ptr::null_mut(),
        txant_dft: sys::CONFIG_BT_CTRL_TX_ANTENNA_INDEX_EFF as _,
        rxant_dft: sys::CONFIG_BT_CTRL_RX_ANTENNA_INDEX_EFF as _,
        txpwr_dft: sys::CONFIG_BT_CTRL_DFT_TX_POWER_LEVEL_EFF as _,
        cfg_mask: sys::CFG_MASK as _,
        scan_duplicate_mode: sys::SCAN_DUPLICATE_MODE as _,
        scan_duplicate_type: sys::SCAN_DUPLICATE_TYPE_VALUE as _,
        normal_adv_size: sys::NORMAL_SCAN_DUPLICATE_CACHE_SIZE as _,
        mesh_adv_size: sys::MESH_DUPLICATE_SCAN_CACHE_SIZE as _,
        coex_phy_coded_tx_rx_time_limit: sys::CONFIG_BT_CTRL_COEX_PHY_CODED_TX_RX_TLIM_EFF as _,
        hw_target_code: sys::BLE_HW_TARGET_CODE_CHIP_ECO0 as _,
        slave_ce_len_min: sys::SLAVE_CE_LEN_MIN_DEFAULT as _,
        hw_recorrect_en: sys::AGC_RECORRECT_EN as _,
        cca_thresh: sys::CONFIG_BT_CTRL_HW_CCA_VAL as _,
        scan_backoff_upperlimitmax: sys::BT_CTRL_SCAN_BACKOFF_UPPERLIMITMAX as _,
        dup_list_refresh_period: sys::DUPL_SCAN_CACHE_REFRESH_PERIOD as _,
        ble_50_feat_supp: sys::BT_CTRL_50_FEATURE_SUPPORT != 0,
        ble_cca_mode: sys::BT_BLE_CCA_MODE as _,
        ble_data_lenth_zero_aux: sys::BT_BLE_ADV_DATA_LENGTH_ZERO_AUX as _,
        ble_chan_ass_en: sys::BT_CTRL_CHAN_ASS_EN as _,
        ble_ping_en: sys::BT_CTRL_LE_PING_EN as _,
        ble_llcp_disc_flag: sys::BT_CTRL_BLE_LLCP_DISC_FLAG as _,
        run_in_flash: sys::BT_CTRL_RUN_IN_FLASH_ONLY != 0,
        dtm_en: sys::BT_CTRL_DTM_ENABLE != 0,
        enc_en: sys::BLE_SECURITY_ENABLE != 0,
        qa_test: sys::BT_CTRL_BLE_TEST != 0,
        connect_en: sys::BT_CTRL_BLE_MASTER != 0,
        scan_en: sys::BT_CTRL_BLE_SCAN != 0,
        ble_aa_check: sys::BLE_CTRL_CHECK_CONNECT_IND_ACCESS_ADDRESS_ENABLED != 0,
        adv_en: sys::BT_CTRL_BLE_ADV != 0,
    }
}
#[derive(Debug)]
pub enum Error {
    Binding,
    Occupied,
    Layout(crate::idf_flash::Error),
    Nvs(i32),
    ControllerInit(i32),
    ControllerEnable(i32),
    HostInit(i32),
    HostEnable(i32),
    Radio(crate::idf_gatt::Error),
}

fn check(code: i32, f: fn(i32) -> Error) -> Result<(), Error> {
    if code == sys::ESP_OK {
        Ok(())
    } else {
        Err(f(code))
    }
}

/// Single boot owner only. A failure leaves a terminal boot fault. Do not
/// erase NVS or reuse a partially initialized Bluetooth stack on retry.
/// # Safety
/// Caller has sole control of NVS, Bluetooth and static flash partitions
/// for the entire boot and has verified the selected configuration.
pub unsafe fn start(selection: Selection, peer: Option<Peer>) -> Result<Task<Radio>, Error> {
    if selection.device != peer.map(Peer::device) || peer.is_some_and(|p| p.address_type > 3) {
        return Err(Error::Binding);
    }
    // SAFETY: the ESP-IDF boot code has initialized the default chip.
    unsafe { crate::idf_flash::inspect_layout() }.map_err(Error::Layout)?;
    let mut cfg = controller_config();
    let mut host = sys::esp_bluedroid_config_t {
        ssp_en: true,
        sc_en: false,
    };
    // SAFETY: exclusive boot owner. Both initializers consume their
    // configuration synchronously. No vendor-owned addresses escape.
    unsafe {
        if sys::esp_bt_controller_get_status()
            != sys::esp_bt_controller_status_t_ESP_BT_CONTROLLER_STATUS_IDLE
            || sys::esp_bluedroid_get_status()
                != sys::esp_bluedroid_status_t_ESP_BLUEDROID_STATUS_UNINITIALIZED
        {
            return Err(Error::Occupied);
        }
        check(sys::nvs_flash_init(), Error::Nvs)?;
        check(sys::esp_bt_controller_init(&mut cfg), Error::ControllerInit)?;
        check(
            sys::esp_bt_controller_enable(sys::esp_bt_mode_t_ESP_BT_MODE_BLE),
            Error::ControllerEnable,
        )?;
        check(sys::esp_bluedroid_init_with_cfg(&mut host), Error::HostInit)?;
        check(sys::esp_bluedroid_enable(), Error::HostEnable)?;
    }
    let radio = Radio::install().map_err(Error::Radio)?;
    Task::restore(radio, selection, peer).map_err(|_| Error::Binding)
}

#[derive(Debug)]
pub enum BootError {
    Media(crate::media::Error<crate::idf_flash::Error>),
    Settings(crate::settings::Error<crate::idf_flash::Error>),
    Stack(Error),
    Gap(i32),
    Binding,
}

/// No saved configuration means no selected peer. Never create or repair
/// a volume on the startup path. The owner keeps the sole media handle.
/// # Safety
/// Requires the platform and exclusive access guarantees of idf_flash::mount
/// and start, including prior board qualification for flash writes.
pub unsafe fn restore(p: &mut atomfast_core::afm::Page) -> Result<Runtime, BootError> {
    // SAFETY: caller owns the statically provisioned flash and BLE stack.
    let mut media = unsafe { crate::idf_flash::mount() }.map_err(BootError::Media)?;
    let active = crate::settings::load(&mut media, p, None).map_err(BootError::Settings)?;
    let (selection, peer) = active.map_or(
        (
            Selection {
                revision: 0,
                device: None,
            },
            None,
        ),
        |v| (v.selection, v.peer),
    );
    // SAFETY: settings verified above, exclusive initialization by the owner.
    let radio = unsafe { start(selection, peer) }.map_err(BootError::Stack)?;
    // SAFETY: the boot owner just enabled the host and owns GAP exclusively.
    let mut gap = unsafe { crate::idf_scan::Gap::install() }.map_err(BootError::Gap)?;
    if let Some(saved)=peer {
        if saved.address!=crate::idf_f1_start::PEER || saved.address_type!=0 {return Err(BootError::Binding);}
        gap.prime(saved);
    }
    crate::runtime::Owner::attach(crate::discovery::Gateway::new(radio, gap), media, active)
        .ok_or(BootError::Binding)
}

pub type Runtime = crate::runtime::Owner<Radio, crate::idf_scan::Gap, crate::idf_flash::Chip>;

/// F02 only. No host or GAP initialization: Bluedroid opens its own
/// read-write configuration namespace even before a peer is selected.
/// # Safety
/// Exclusive boot owner, verified read-only NVS image, controller idle,
/// ESP_PHY_CALIBRATION_AND_DATA_STORAGE disabled in the linked SDK.
#[cfg(feature = "f1-install")]
pub unsafe fn installation_entropy() -> Result<(), Error> {
    if option_env!("AF_F1_PHY_READONLY") != Some("1") {
        return Err(Error::Binding);
    }
    let mut cfg = controller_config();
    // SAFETY: the caller owns the static S1 layout and the idle controller.
    unsafe {
        crate::idf_flash::inspect_layout().map_err(Error::Layout)?;
        if sys::esp_bt_controller_get_status()
            != sys::esp_bt_controller_status_t_ESP_BT_CONTROLLER_STATUS_IDLE
            || sys::esp_bluedroid_get_status()
                != sys::esp_bluedroid_status_t_ESP_BLUEDROID_STATUS_UNINITIALIZED
        {
            return Err(Error::Occupied);
        }
        check(sys::nvs_flash_init(), Error::Nvs)?;
        check(sys::esp_bt_controller_init(&mut cfg), Error::ControllerInit)?;
        check(
            sys::esp_bt_controller_enable(sys::esp_bt_mode_t_ESP_BT_MODE_BLE),
            Error::ControllerEnable,
        )
    }
}
