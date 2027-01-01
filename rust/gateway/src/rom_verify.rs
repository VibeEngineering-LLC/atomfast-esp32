//! M1 signature verification for SignedStream. No release anchor or evidence
//! provider is installed here. Only invoke from the owning update task with
//! the scheduler running, internal stack and no crypto locks held.
use crate::{
    signed_stream::{Segment, TrustedSdk},
    update::{
        upload::{Authenticated, Session, BLOCK},
        Slot,
    },
};
#[cfg(any(test, not(feature = "f1-local")))]
use crate::update::upload::{Pass, Proposal};
use core::marker::PhantomData;
type Hash = [u8; 32];

/// Trusted build input matching the independently installed S1 bootloader.
/// Never derive this value from the upload or its key.
pub trait BootPin {
    const DIGEST: Hash;
}

#[cfg(all(feature = "f1-local", target_os = "espidf"))]
pub struct WorkingPin;
#[cfg(all(feature = "f1-local", target_os = "espidf"))]
impl BootPin for WorkingPin {
    const DIGEST: Hash = crate::f1_pins::WORK;
}

/// Inputs for the platform checks specified by TrustedSdk::evidence.
/// The body digest excludes the signature sector and is NOT the file pin.
pub struct Candidate<'a> {
    #[cfg(any(test, not(feature = "f1-local")))]
    pub(crate) binding: Option<(Proposal, Pass)>,
    #[cfg(test)]
    pub(crate) verify: Verify,
    pub key_digest: &'a Hash,
    pub body_digest: &'a Hash,
    pub session: Session,
    pub working: Slot,
    pub bytes: usize,
    pub prefix: &'a [u8; 544],
    pub segments: &'a [Segment],
}

/// Trusted platform owner must implement ALL TrustedSdk::evidence checks,
/// including fresh W authentication under this key and an independent
/// whole-file pin. No default source or fallback is provided.
pub trait Evidence {
    fn collect(self, candidate: Candidate<'_>) -> Option<Authenticated>;
}

#[cfg(test)]
type Verify = fn(&Hash, &Hash, &[u8; BLOCK]) -> Option<Hash>;

pub struct RomSdk<P, E> {
    #[cfg(any(test, not(feature = "f1-local")))]
    binding: Option<(Proposal, Pass)>,
    #[cfg(test)]
    verify: Verify,
    pin: PhantomData<P>,
    source: E,
    checked: Option<Hash>,
}

impl<P: BootPin, E: Evidence> RomSdk<P, E> {
    #[cfg(test)]
    pub(crate) fn test_verify(&mut self, f: Verify) {
        self.verify = f;
    }
    pub fn new(source: E) -> Self {
        Self {
            pin: PhantomData,
            source,
            checked: None,
            #[cfg(any(test, not(feature = "f1-local")))]
            binding: None,
            #[cfg(test)]
            verify: platform::verify,
        }
    }
}

fn usable(pin: &Hash) -> bool {
    pin != &[0; 32] && pin != &[255; 32] && !pin.starts_with(b"NO M1 RELEASE KEY - SIZE ONLY")
}

impl<P: BootPin, E: Evidence> TrustedSdk for RomSdk<P, E> {
    #[cfg(any(test, not(feature = "f1-local")))]
    fn bind_upload(&mut self, p: &Proposal, pass: Pass) {
        self.binding = Some((*p, pass));
    }
    fn verify_pinned_v2(&mut self, digest: &Hash, sector: &[u8; BLOCK]) -> Option<Hash> {
        self.checked = None;
        if !usable(&P::DIGEST) {
            return None;
        }
        #[cfg(test)]
        let verify = self.verify;
        #[cfg(not(test))]
        let verify = platform::verify;
        self.checked = verify(&P::DIGEST, digest, sector);
        self.checked
    }
    fn evidence(
        self,
        session: Session,
        working: Slot,
        bytes: usize,
        prefix: &[u8; 544],
        segments: &[Segment],
    ) -> Option<Authenticated> {
        self.source.collect(Candidate {
            #[cfg(any(test, not(feature = "f1-local")))]
            binding: self.binding,
            #[cfg(test)]
            verify: self.verify,
            key_digest: &P::DIGEST,
            body_digest: &self.checked?,
            session,
            working,
            bytes,
            prefix,
            segments,
        })
    }
}

#[cfg(any(test, target_os = "espidf"))]
fn result(status: u32, expected: &Hash, output: Hash) -> Option<Hash> {
    (status == 0x3a5a5aa5 && output == *expected).then_some(output)
}

// ESP-IDF 5.5.7 soc/esp32s3/include/soc/soc.h, SOC_DRAM_LOW..SOC_DRAM_HIGH.
#[cfg(any(test, target_os = "espidf"))]
fn internal(start: usize, len: usize) -> bool {
    start % 4 == 0
        && start >= 0x3fc88000
        && start.checked_add(len).is_some_and(|end| end <= 0x3fd00000)
}

#[cfg(not(target_os = "espidf"))]
mod platform {
    use super::*;
    pub(super) fn verify(_: &Hash, _: &Hash, _: &[u8; BLOCK]) -> Option<Hash> {
        None
    }
}

#[cfg(target_os = "espidf")]
mod platform {
    use super::*;
    use core::{
        ffi::c_void,
        mem::{align_of, offset_of, size_of, size_of_val},
        ptr::null,
    };
    use esp_idf_sys as sys;

    #[repr(C, align(4))]
    struct Aligned(Hash);
    #[repr(C)]
    struct Keys {
        digests: [*const c_void; 3],
        allow_key_revoke: bool,
    }
    #[repr(C, align(4))]
    struct Sector([u8; BLOCK]);
    const _: () = {
        assert!(sys::CONFIG_IDF_TARGET_ESP32S3 == 1);
        assert!(
            sys::ESP_IDF_VERSION_MAJOR == 5
                && sys::ESP_IDF_VERSION_MINOR == 5
                && sys::ESP_IDF_VERSION_PATCH == 7
        );
        assert!(size_of::<Sector>() == 4096 && align_of::<Sector>() == 4);
        assert!(
            size_of::<Keys>() == 16
                && align_of::<Keys>() == 4
                && offset_of!(Keys, allow_key_revoke) == 12
        );
    };

    // esp_rom/esp32s3/include/esp32s3/rom/secure_boot.h and esp_crypto_lock.h.
    // Use an integer for the C status so unknown values are safe to reject.
    unsafe extern "C" {
        fn ets_secure_boot_verify_signature(
            sig: *const Sector,
            digest: *const u8,
            keys: *const Keys,
            out: *mut u8,
        ) -> u32;
        fn esp_crypto_sha_aes_lock_acquire();
        fn esp_crypto_mpi_lock_acquire();
        fn esp_crypto_mpi_lock_release();
        fn esp_crypto_sha_aes_lock_release();
    }
    fn suitable<T>(v: &T) -> bool {
        internal(core::ptr::from_ref(v) as usize, size_of_val(v))
    }

    pub(super) fn verify(pin: &Hash, digest: &Hash, sector: &[u8; BLOCK]) -> Option<Hash> {
        let key = Aligned(*pin);
        let body = Aligned(*digest);
        // An untouched byte must differ even for an all-zero expected hash.
        let mut out = Aligned(digest.map(|b| !b));
        let keys = Keys {
            digests: [key.0.as_ptr().cast(), null(), null()],
            allow_key_revoke: false,
        };
        if !suitable(sector)
            || !suitable(&body)
            || !suitable(&keys)
            || !suitable(&key)
            || !suitable(&out)
        {
            return None;
        }
        // SAFETY: complete aligned internal buffers live for this synchronous
        // call. Only out is writable. ESP-IDF esp_security/src/esp_crypto_lock.c
        // requires SHA/AES before MPI. No Rust callbacks or exits under locks.
        let status = unsafe {
            esp_crypto_sha_aes_lock_acquire();
            esp_crypto_mpi_lock_acquire();
            let status = ets_secure_boot_verify_signature(
                sector.as_ptr().cast(),
                body.0.as_ptr(),
                &keys,
                out.0.as_mut_ptr(),
            );
            esp_crypto_mpi_lock_release();
            esp_crypto_sha_aes_lock_release();
            status
        };
        result(status, digest, out.0)
    }
}

#[cfg(all(test, not(target_os = "espidf")))]
#[path = "rom_verify_tests.rs"]
mod tests;
