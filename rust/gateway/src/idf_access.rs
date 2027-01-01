//! Read-only installation namespace. Never print stored values.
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
