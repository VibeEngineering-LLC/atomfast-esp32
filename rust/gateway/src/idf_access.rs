//! Portable F1 creates one local record on a verified blank installation. Never print stored values.
use crate::{network::Credentials, provision};
use core::ffi::CStr;
use esp_idf_sys as sys;
pub struct Access {
    name: [u8; 33],
    pass: [u8; 64],
    basic: [u8; 257],
    intent: [u8; 16],
}
impl Default for Access {
    fn default() -> Self {
        Self {
            name: [0; 33],
            pass: [0; 64],
            basic: [0; 257],
            intent: [0; 16],
        }
    }
}
impl Access {
    pub fn load(&mut self) -> Option<(Credentials<'_>, &str)> {
        let s = Secrets::open()?;
        let name = s.get(c"ap_name", &mut self.name)?;
        let pass = s.get(c"ap_pass", &mut self.pass)?;
        let basic = s.get(c"basic", &mut self.basic)?;
        if !provision::valid(name, pass, basic) {
            return None;
        }
        Some((Credentials::new(name.as_bytes(), pass.as_bytes())?, basic))
    }
    #[cfg(not(feature = "f1-local"))]
    pub fn bound_install(&self, v: crate::volume::Volume) -> Option<crate::volume::Volume> {
        provision::bind_fresh(v, &Secrets::open()?.blob(c"pg_binding")?)
    }
    pub fn install_mode(&mut self) -> Option<provision::Mode> {
        let s = Secrets::open()?;
        provision::mode(s.get(c"install", &mut self.intent)?)
    }
}
struct Secrets(sys::nvs_handle_t);
impl Drop for Secrets {
    fn drop(&mut self) {
        unsafe { sys::nvs_close(self.0) }
    }
}
impl Secrets {
    fn open() -> Option<Self> {
        let mut h = 0;
        // SAFETY: NVS has been initialized by idf_start. Read-only handle.
        let rc = unsafe {
            sys::nvs_open(
                c"m1_access".as_ptr(),
                sys::nvs_open_mode_t_NVS_READONLY,
                &mut h,
            )
        };
        if rc == sys::ESP_OK {
            Some(Self(h))
        } else {
            None
        }
    }
    fn get<'a>(&self, key: &CStr, buf: &'a mut [u8]) -> Option<&'a str> {
        let mut n = buf.len();
        // SAFETY: SDK receives the actual capacity and copies synchronously.
        let rc = unsafe { sys::nvs_get_str(self.0, key.as_ptr(), buf.as_mut_ptr().cast(), &mut n) };
        if rc != sys::ESP_OK {
            return None;
        }
        let bytes = CStr::from_bytes_with_nul(buf.get(..n)?).ok()?;
        bytes.to_str().ok()
    }
}

#[cfg(not(feature = "f1-local"))]
impl Secrets {
    fn blob(&self, key: &CStr) -> Option<std::vec::Vec<u8>> {
        let mut len = 0;
        // SAFETY: null requests only the length, then the exact capacity is supplied.
        if unsafe { sys::nvs_get_blob(self.0, key.as_ptr(), core::ptr::null_mut(), &mut len) }
            != sys::ESP_OK
            || !(1..=4096).contains(&len)
        {
            return None;
        }
        let mut b = std::vec::Vec::<u8>::new();
        b.try_reserve_exact(len).ok()?;
        b.resize(len, 0);
        if unsafe { sys::nvs_get_blob(self.0, key.as_ptr(), b.as_mut_ptr().cast(), &mut len) }
            != sys::ESP_OK
            || b.len() != len
        {
            return None;
        }
        Some(b)
    }
}
#[cfg(not(feature = "f1-local"))]
pub(crate) struct ClientIdentity {
    pub ca: std::vec::Vec<u8>,
    pub cert: std::vec::Vec<u8>,
    pub key: std::vec::Vec<u8>,
}
#[cfg(not(feature = "f1-local"))]
impl Drop for ClientIdentity {
    fn drop(&mut self) {
        for byte in &mut self.key {
            // SAFETY: each byte is uniquely held until deallocation.
            unsafe { core::ptr::write_volatile(byte, 0) }
        }
    }
}
#[cfg(not(feature = "f1-local"))]
impl ClientIdentity {
    pub fn load(host: &str, port: u16) -> Option<(crate::batch_socket::Pinned, Self)> {
        let s = Secrets::open()?;
        let mut name = [0; 88];
        let route = crate::batch_socket::pinned_route(host, port, s.get(c"pg_peer", &mut name)?)?;
        Some((
            route,
            Self {
                ca: s.blob(c"pg_ca")?,
                cert: s.blob(c"pg_client")?,
                key: s.blob(c"pg_key")?,
            },
        ))
    }
}

#[cfg(feature = "f1")]
mod portable {
    use super::*;
    use crate::{idf_identity, volume::Volume};
    // One atomic NVS value. The first 70 bytes bind the full random volume
    // identity to its board. The random suffix is independent of that identity.
    type Record = [u8; 122];
    const KEY: &CStr = c"f1_local_v1";

    fn read() -> Option<Record> {
        let s = Secrets::open()?;
        let mut b = [0; 122];
        let mut n = b.len();
        // SAFETY: synchronous copy into an exact-size buffer.
        if unsafe { sys::nvs_get_blob(s.0, KEY.as_ptr(), b.as_mut_ptr().cast(), &mut n) }
            != sys::ESP_OK || n != b.len() || b[..6] != idf_identity::factory_board()?
            || b[70..] == [0; 52] || b[70..] == [255; 52] { return None; }
        Some(b)
    }

    /// Caller has checked the entire NVS partition before SDK initialization
    /// for fresh installs, and holds the sole writer with BLE entropy enabled.
    pub(crate) unsafe fn prepare(v: Volume, fresh: bool) -> Option<()> {
        let mut b: Record = [0; 122];
        b[..6].copy_from_slice(&v.board);
        b[6..30].copy_from_slice(&v.instance);
        b[30..46].copy_from_slice(&v.binding.medium);
        b[46..70].copy_from_slice(&v.accounting_area?);
        if !fresh { return (read()?[..70] == b[..70]).then_some(()); }
        b[70..].copy_from_slice(&unsafe { idf_identity::random::<52>() }?);
        let mut h = 0;
        // SAFETY: default partition initialized by the sole startup owner.
        if unsafe { sys::nvs_open(c"m1_access".as_ptr(), sys::nvs_open_mode_t_NVS_READWRITE, &mut h) }
            != sys::ESP_OK { return None; }
        let s = Secrets(h);
        let mut n = 0;
        // SAFETY: lookup without a destination queries size. Reject existing
        // values and any error other than an unambiguously absent key.
        if unsafe { sys::nvs_get_blob(s.0, KEY.as_ptr(), core::ptr::null_mut(), &mut n) }
            != sys::ESP_ERR_NVS_NOT_FOUND as i32
            || unsafe { sys::nvs_set_blob(s.0, KEY.as_ptr(), b.as_ptr().cast(), b.len()) } != sys::ESP_OK
            || unsafe { sys::nvs_commit(s.0) } != sys::ESP_OK { return None; }
        drop(s);
        (read()? == b).then_some(())
    }

    fn token(b: u8) -> u8 {
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_"[(b & 63) as usize]
    }

    /// For explicit local STA disclosure in System only. Never log this value.
    pub fn configured_ap_password() -> Option<[u8; 12]> {
        let b = read()?;
        Some(core::array::from_fn(|i| token(b[74+i])))
    }

    impl Access {
        /// Connect to AtomFast-XXXXXXXX with atomfast on Empty or Pending
        /// boots so a failed first association can be corrected. After station
        /// confirmation, read the permanent 12-character AP password in System
        /// on the home network. It takes effect on the next boot (Verified).
        pub fn portable(&mut self, configured: bool) -> Option<(Credentials<'_>, &str)> {
            let b = read()?;
            self.name[..9].copy_from_slice(b"AtomFast-");
            for (pair, byte) in self.name[9..17].chunks_exact_mut(2).zip(&b[70..74]) {
                let hex = b"0123456789ABCDEF";
                pair[0] = hex[(byte >> 4) as usize];
                pair[1] = hex[(byte & 15) as usize];
            }
            for (dst, src) in self.pass[..24].iter_mut().zip(&b[74..98]) { *dst = token(*src); }
            // Keep the existing internal Basic contract independent of AP access.
            self.basic[..8].copy_from_slice(b"YWRtaW46");
            let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            for (src, dst) in b[98..].chunks_exact(3).zip(self.basic[8..40].chunks_exact_mut(4)) {
                let word = u32::from_be_bytes([0, token(src[0]), token(src[1]), token(src[2])]);
                for (i, out) in dst.iter_mut().enumerate() {
                    *out = alphabet[((word >> (18 - i * 6)) & 63) as usize];
                }
            }
            let name = core::str::from_utf8(&self.name[..17]).ok()?;
            let pass = core::str::from_utf8(&self.pass[..24]).ok()?;
            let basic = core::str::from_utf8(&self.basic[..40]).ok()?;
            if !provision::valid(name, pass, basic) { return None; }
            let key: &[u8] = if configured { &self.pass[..12] } else { b"atomfast" };
            Some((Credentials::new(name.as_bytes(), key)?, basic))
        }
    }
}
#[cfg(feature = "f1")]
pub(crate) use portable::prepare;
#[cfg(feature = "f1")]
pub use portable::configured_ap_password;

#[cfg(feature = "f1")]
mod wifi_setup {
    use super::*;
    use crate::{
        idf_f1_start::first_start::wifi_import::{self, Pair, Storage},
        idf_service::Owner, wifi_record::{Change, Saved},
    };
    use atomfast_core::afm::Page;
    const INTENT: &CStr = c"wifi_import_v1";
    const ABSENT: i32 = sys::ESP_ERR_NVS_NOT_FOUND as i32;

    impl Secrets {
        fn writable(name: &CStr) -> Option<Self> {
            let mut h = 0;
            // SAFETY: known namespace, sole initialization task, NVS already initialized.
            let rc = unsafe { sys::nvs_open(name.as_ptr(), sys::nvs_open_mode_t_NVS_READWRITE, &mut h) };
            if rc != sys::ESP_OK { return None; }
            Some(Self(h))
        }
        fn optional<'b>(&self, key: &CStr, buf: &'b mut [u8]) -> Option<Option<&'b str>> {
            let mut n = buf.len();
            // SAFETY: the SDK only retains the caller buffer during this read.
            match unsafe { sys::nvs_get_str(self.0, key.as_ptr(), buf.as_mut_ptr().cast(), &mut n) } {
                ABSENT => Some(None),
                sys::ESP_OK => Some(Some(CStr::from_bytes_with_nul(buf.get(..n)?).ok()?.to_str().ok()?)),
                _ => None,
            }
        }
        fn erase(&self, key: &CStr) -> Option<()> {
            // SAFETY: only this key in the supplied open namespace is affected.
            let rc = unsafe { sys::nvs_erase_key(self.0, key.as_ptr()) };
            (rc == sys::ESP_OK || rc == ABSENT).then_some(())
        }
        fn commit(&self) -> Option<()> {
            // SAFETY: live writable handle held by the only startup owner.
            (unsafe { sys::nvs_commit(self.0) } == sys::ESP_OK).then_some(())
        }
    }
    fn marker() -> Option<Option<[u8;32]>> {
        let s = Secrets::open()?;
        let mut b = [0;32];
        let mut n = b.len();
        // SAFETY: exact buffer capacity, no pointers retained.
        match unsafe { sys::nvs_get_blob(s.0, INTENT.as_ptr(), b.as_mut_ptr().cast(), &mut n) } {
            ABSENT => Some(None),
            sys::ESP_OK if n == b.len() => Some(Some(b)),
            _ => None,
        }
    }
    fn source() -> Option<Pair> {
        let wifi = Secrets::writable(c"wifi")?;
        Pair::new(wifi.get(c"ssid", &mut [0;33])?.as_bytes(),
                  wifi.get(c"pass", &mut [0;65])?.as_bytes())
    }
    /// Only called for the canonical, fully inspected Fresh image. No installation
    /// identity is written until both the SDK pair and marker are read back.
    pub(crate) fn mark_wifi(pair: &Pair, instance: [u8;24]) -> Option<()> {
        let tag = pair.marker(instance)?;
        if marker()?.is_some() || source()?.marker(instance)? != tag { return None; }
        let s = Secrets::writable(c"m1_access")?;
        // SAFETY: tag is live for the synchronous copy.
        if unsafe { sys::nvs_set_blob(s.0, INTENT.as_ptr(), tag.as_ptr().cast(), tag.len()) }
            != sys::ESP_OK { return None; }
        s.commit()?;
        drop(s);
        (marker()? == Some(tag)).then_some(())
    }

    struct Startup<'a, 'b> {
        owner: &'a mut Owner<'b>,
        scratch: &'a mut [u8],
        page: &'a mut Page,
    }
    impl Storage for Startup<'_, '_> {
        fn intent(&mut self) -> Option<Option<[u8;32]>> { marker() }
        fn source(&mut self) -> Option<Pair> { source() }
        fn initial_or_pending(&mut self) -> Option<Option<Pair>> {
            if self.owner.local_records() != 0 { return None; }
            let generation = self.owner.active().map(|a| a.generation);
            match (generation, self.owner.station(self.scratch, self.page).ok()?) {
                (None, Saved::Empty) => Some(None),
                (Some(1), Saved::Pending(s)) => Some(Some(Pair::from_station(&s))),
                _ => None,
            }
        }
        fn connect(&mut self, pair: &Pair) -> Option<()> {
            self.owner.change_station(Change::Connect(pair.station()?), self.scratch, self.page).ok()?;
            Some(())
        }
        fn clear_source(&mut self, pending: &Pair) -> Option<()> {
            let wifi = Secrets::writable(c"wifi")?;
            let station = pending.station()?;
            let mut password = [0;64];
            station.copy_to(&mut [0;32], &mut password);
            // A cut can leave either key absent. Reject any remaining different value.
            if wifi.optional(c"ssid", &mut [0;33])?.is_some_and(|s| s.as_bytes() != station.ssid())
                || wifi.optional(c"pass", &mut [0;65])?.is_some_and(|s|
                    s.as_bytes() != &password[..station.passphrase_len()]) { return None; }
            wifi.erase(c"pass")?;
            wifi.erase(c"ssid")?;
            wifi.commit()?;
            drop(wifi);
            let check = Secrets::writable(c"wifi")?;
            (check.optional(c"pass", &mut [0;65])?.is_none()
                && check.optional(c"ssid", &mut [0;33])?.is_none()).then_some(())
        }
        fn complete(&mut self) -> Option<()> {
            let s = Secrets::writable(c"m1_access")?;
            s.erase(INTENT)?;
            s.commit()
        }
    }
    pub(crate) fn import_wifi(owner: &mut Owner<'_>, scratch: &mut [u8], page: &mut Page,
        instance: [u8;24]) -> Option<()> {
        let result = wifi_import::transfer(&mut Startup { owner, scratch, page }, instance);
        scratch.fill(0);
        page.fill(0);
        result
    }
}
#[cfg(feature = "f1")]
pub(crate) use wifi_setup::{mark_wifi, import_wifi};
