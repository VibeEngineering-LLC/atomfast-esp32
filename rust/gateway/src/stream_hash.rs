//! Fallible streaming SHA-256. W uses the ESP-IDF hardware port. The host,
//! installer and M1 keep their existing SHA-2 implementation.
pub(crate) use backend::StreamHash;

#[cfg(all(feature = "f1", target_os = "espidf"))]
mod backend {
    use esp_idf_sys as sys;

    // IDF 5.5.7 port/sha/core/esp_sha256.c saves digest state and releases
    // the peripheral after each update. A clone owns a distinct state.
    const _: () = assert!(
        sys::CONFIG_MBEDTLS_HARDWARE_SHA == 1
            && sys::CONFIG_SOC_SHA_SUPPORT_RESUME == 1
            && core::mem::size_of::<sys::mbedtls_sha256_context>() == 116
    );
    pub(crate) struct StreamHash(sys::mbedtls_sha256_context);

    impl StreamHash {
        fn init() -> Self {
            let mut ctx = Self(Default::default());
            // SAFETY: exclusive, aligned SDK object; no retained pointer.
            unsafe { sys::mbedtls_sha256_init(&mut ctx.0) };
            ctx
        }
        pub(crate) fn new() -> Option<Self> {
            let mut ctx = Self::init();
            // SAFETY: initialized context; 0 selects SHA-256.
            let rc = unsafe { sys::mbedtls_sha256_starts(&mut ctx.0, 0) };
            (rc == 0).then_some(ctx)
        }
        pub(crate) fn push(&mut self, input: &[u8]) -> Option<()> {
            if input.is_empty() {
                return Some(());
            }
            // SAFETY: input is live for the entire synchronous SDK call.
            let rc =
                unsafe { sys::mbedtls_sha256_update(&mut self.0, input.as_ptr(), input.len()) };
            (rc == 0).then_some(())
        }
        pub(crate) fn snapshot(&self) -> Option<[u8; 32]> {
            let mut copy = Self::init();
            // SAFETY: distinct initialized contexts, source not mutated.
            unsafe { sys::mbedtls_sha256_clone(&mut copy.0, &self.0) };
            copy.finish()
        }
        pub(crate) fn finish(mut self) -> Option<[u8; 32]> {
            let mut out = [0u8; 32];
            // SAFETY: owned live context, exactly 32 output bytes.
            let rc = unsafe { sys::mbedtls_sha256_finish(&mut self.0, out.as_mut_ptr()) };
            (rc == 0).then_some(out)
        }
    }
    impl Drop for StreamHash {
        fn drop(&mut self) {
            // SAFETY: every object was initialized and is freed exactly once.
            unsafe { sys::mbedtls_sha256_free(&mut self.0) }
        }
    }
}

#[cfg(not(all(feature = "f1", target_os = "espidf")))]
mod backend {
    use sha2::{Digest, Sha256};
    pub(crate) struct StreamHash(Sha256);
    impl StreamHash {
        pub(crate) fn new() -> Option<Self> {
            Some(Self(Sha256::new()))
        }
        pub(crate) fn push(&mut self, input: &[u8]) -> Option<()> {
            self.0.update(input);
            Some(())
        }
        pub(crate) fn snapshot(&self) -> Option<[u8; 32]> {
            Self(self.0.clone()).finish()
        }
        pub(crate) fn finish(self) -> Option<[u8; 32]> {
            Some(self.0.finalize().into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    #[test]
    fn alternating_pages_and_nondestructive_snapshots() {
        let (mut raw, mut view) = (StreamHash::new().unwrap(), StreamHash::new().unwrap());
        let (mut a, mut b) = (Sha256::new(), Sha256::new());
        let mut p = [0u8; 4096];
        for n in [0, 1, 55, 56, 63, 64, 65, 127, 128, 3968, 4096, 4096, 4096] {
            p[0] = p[0].wrapping_add(1);
            raw.push(&p[..n]).unwrap();
            a.update(&p[..n]);
            view.push(&[7; 64]).unwrap();
            b.update([7; 64]);
            assert_eq!(raw.snapshot(), Some(a.clone().finalize().into()));
            view.push(&p).unwrap();
            b.update(p);
            assert_eq!(view.snapshot(), Some(b.clone().finalize().into()));
            assert_eq!(raw.snapshot(), Some(a.clone().finalize().into()));
        }
        assert_eq!(raw.finish(), Some(a.finalize().into()));
        assert_eq!(view.finish(), Some(b.finalize().into()));
    }
}
