//! Installation-only entropy boundary. Bluetooth must have been started
//! by the boot owner without modem sleep before entering this module.
use crate::{afm_store::status::Binding, volume::Volume};
use esp_idf_sys as sys;
fn ready() -> bool {
    // SAFETY: these getters neither change controller state nor retain pointers.
    unsafe {
        sys::CONFIG_BT_CTRL_SLEEP_MODE_EFF == 0
            && sys::esp_bt_controller_get_status()
                == sys::esp_bt_controller_status_t_ESP_BT_CONTROLLER_STATUS_ENABLED
            && sys::esp_bluedroid_get_status()
                == if cfg!(feature = "f1-install") {
                    sys::esp_bluedroid_status_t_ESP_BLUEDROID_STATUS_UNINITIALIZED
                } else {
                    sys::esp_bluedroid_status_t_ESP_BLUEDROID_STATUS_ENABLED
                }
            && !sys::esp_bt_controller_is_sleeping()
    }
}
/// # Safety
/// The boot owner keeps the radio enabled without sleep throughout the call.
pub unsafe fn random<const N: usize>() -> Option<[u8; N]> {
    if !ready() {
        return None;
    }
    let mut out = [0u8; N];
    // SAFETY: out is writable for exactly N bytes; no reference escapes.
    unsafe { sys::esp_fill_random(out.as_mut_ptr().cast(), out.len()) }
    (ready() && out != [0; N] && out != [255; N]).then_some(out)
}
/// Called exclusively by the service installer after checking installation intent.
pub fn factory_board() -> Option<[u8; 6]> {
    // SAFETY: the IDF API writes at most eight bytes. This board requires
    // MAC-48, so the last two bytes must remain unused.
    let mut bytes = [0u8; 8];
    if unsafe { sys::esp_efuse_mac_get_default(bytes.as_mut_ptr()) } != sys::ESP_OK
        || bytes[6..] != [0; 2]
    {
        return None;
    }
    let board: [u8; 6] = bytes[..6].try_into().ok()?;
    (board != [0; 6] && board != [255; 6]).then_some(board)
}
/// # Safety
/// As for random. Use only during an authorized first installation with
/// exclusive storage ownership. Compare against all available histories.
pub unsafe fn fresh(known: &[[u8; 24]]) -> Option<Volume> {
    // SAFETY: caller maintains continuous radio availability.
    let instance = unsafe { random::<24>() }?;
    if known.contains(&instance) {
        return None;
    }
    // SAFETY: same boot owner and radio.
    let medium = unsafe { random::<16>() }?;
    // SAFETY: same exclusive installation and continuous radio entropy.
    let area = unsafe { random::<24>() }?;
    if area == instance || known.contains(&area) {
        return None;
    }
    Some(Volume {
        accounting_area: Some(area),
        board: factory_board()?,
        instance,
        binding: Binding {
            target: [0; 24],
            database_generation: 0,
            revision: 1,
            medium,
        },
    })
}
