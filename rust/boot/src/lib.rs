#![cfg_attr(not(test), no_std)]
#![deny(unsafe_op_in_unsafe_fn)]
#[path = "../../gateway/src/compatibility.rs"]
pub mod compatibility;
#[cfg(feature = "f1-local")]
#[path = "../../gateway/src/f1_pins.rs"]
mod f1_pins;
#[path = "../../gateway/src/update.rs"]
pub mod update;
#[cfg(any(
    feature = "f1-fixture",
    all(feature = "f1", feature = "f1-install"),
    all(feature = "f1-local", not(any(feature = "f1", feature = "f1-install")))
))]
compile_error!("choose exactly one F1 boot target: f1 or f1-install");

// The C verifier takes both values from this archive, including alignment
// for the ROM digest input. The default M1 archive is measurement-only.
#[repr(C, align(4))]
pub struct Field([u8; 32]);
const fn field(bytes: &[u8]) -> Field {
    assert!(bytes.len() < 32);
    let mut out = [0; 32];
    let mut i = 0;
    while i < bytes.len() {
        out[i] = bytes[i];
        i += 1;
    }
    Field(out)
}
#[no_mangle]
pub static af_boot_profile: Field = if cfg!(feature = "f1-install") {
    field(b"af-f1-install")
} else {
    field(update::upload::PROFILE.as_bytes())
};
#[no_mangle]
#[cfg(not(feature = "f1-local"))]
pub static af_boot_pin: Field = field(b"NO M1 RELEASE KEY - SIZE ONLY");
#[no_mangle]
#[cfg(feature = "f1-local")]
pub static af_boot_pin: Field = Field(if cfg!(feature = "f1-install") {
    f1_pins::INSTALL
} else {
    f1_pins::WORK
});
#[cfg(feature = "f1-install")]
const INSTALL_IMAGE: [u8; 32] = f1_pins::parse(env!("AF_F1_INSTALL_SHA256"));
#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "f1-local")]
    #[test]
    fn binds_only_the_intended_image() {
        assert_eq!(update::upload::PROFILE, "af-f1-s1-n32");
        let mut name = [0; 32];
        let (label, pin) = if cfg!(feature = "f1-install") {
            ("af-f1-install", f1_pins::INSTALL)
        } else {
            ("af-f1-s1-n32", f1_pins::WORK)
        };
        name[..label.len()].copy_from_slice(label.as_bytes());
        assert_eq!(af_boot_profile.0, name);
        assert_eq!(af_boot_pin.0, pin);
    }
    #[cfg(feature = "f1")]
    #[test]
    fn never_probe_an_alternative_image() {
        use update::{otadata::initial, Image, Journal, Phase, Slot};
        let w = Image {
            slot: Slot::Zero,
            sha256: [1; 32],
        };
        let c = Image {
            slot: Slot::One,
            sha256: [2; 32],
        };
        let j = Journal {
            generation: 1,
            operation: 0,
            working: w,
            phase: Phase::Accepted,
        };
        let pair = [initial(w), [255; 32]];
        assert_eq!(only_accepted(j, &pair, |seen| seen == w), Some(w));
        let mut calls = 0;
        assert_eq!(
            only_accepted(j, &pair, |seen| {
                calls += 1;
                assert_eq!(seen, w);
                false
            }),
            None
        );
        assert_eq!(calls, 1);
        for phase in [
            Phase::Writing(c),
            Phase::Ready(c),
            Phase::TrialSpent(c),
            Phase::Refused,
        ] {
            assert_eq!(
                only_accepted(
                    Journal {
                        phase,
                        generation: 2,
                        operation: 1,
                        ..j
                    },
                    &pair,
                    |_| panic!()
                ),
                None
            );
        }
        for bad in [
            [initial(c), [255; 32]],
            [[255; 32]; 2],
            [initial(w), initial(c)],
            [initial(w); 2],
        ] {
            assert_eq!(only_accepted(j, &bad, |_| panic!()), None);
        }
    }
    #[cfg(not(feature = "f1-local"))]
    #[test]
    fn only_metadata_can_be_written() {
        for (a, n, allowed) in [
            (0x10000, 32, true),
            (0x11000, 32, true),
            (0x23000, 128, true),
            (0x25080, 16, true),
            (0x10004, 32, false),
            (0x23000, 16, false),
            (0x26000, 128, false),
            (0x40000, 128, false),
            (0x540000, 32, false),
            (0x12000, 32, false),
            (u32::MAX, 16, false),
        ] {
            assert_eq!(writable(a, n), allowed);
        }
        for sector in 0..8192 {
            assert_eq!(metadata(sector), matches!(sector, 16 | 17 | 35..=37));
        }
    }
}

#[cfg(feature = "f1")]
fn only_accepted(
    j: update::Journal,
    pair: &update::otadata::Pair,
    verify: impl FnOnce(update::Image) -> bool,
) -> Option<update::Image> {
    let w = update::otadata::accepted(j, pair)?;
    verify(w).then_some(w)
}
#[cfg(any(
    all(test, not(feature = "f1-local")),
    all(not(test), not(feature = "f1-install"))
))]
fn metadata(sector: u32) -> bool {
    matches!(sector, 16 | 17 | 35..=37)
}
#[cfg(not(feature = "f1-local"))]
fn writable(a: u32, n: usize) -> bool {
    matches!(
        (a / 4096, a % 4096, n),
        (16 | 17, 0, 32) | (35..=37, 0, 128) | (35..=37, 128, 16)
    )
}
#[cfg(all(not(test), not(feature = "f1-install")))]
mod target {
    use super::*;
    use update::{log::Pages, otadata::Pair, Image, Slot};
    #[cfg(not(feature = "f1"))]
    use update::{
        otadata::{Device, Entry},
        Decision,
    };
    extern "C" {
        fn m1_read(addr: u32, out: *mut u8, len: usize) -> i32;
        #[cfg(not(feature = "f1"))]
        fn m1_program(addr: u32, data: *const u8, len: usize) -> i32;
        #[cfg(not(feature = "f1"))]
        fn bootloader_flash_erase_sector(sector: usize) -> i32;
        fn m1_verify(slot: u32, hash: *const u8) -> i32;
        fn m1_allow(slot: u32, hash: *const u8, operation: u64) -> i32;
        fn m1_service() -> !;
    }
    fn read(a: u32, b: &mut [u8]) -> bool {
        if !metadata(a / 4096) || b.len() > 128 || a % 4096 + b.len() as u32 > 4096 {
            return false;
        }
        // SAFETY: C copies exactly len bytes via an aligned private buffer.
        unsafe { m1_read(a, b.as_mut_ptr(), b.len()) == 0 }
    }
    #[cfg(not(feature = "f1"))]
    fn write(a: u32, b: &[u8]) -> bool {
        // SAFETY: C reads the bounded slice synchronously. No pointer escapes.
        writable(a, b.len()) && unsafe { m1_program(a, b.as_ptr(), b.len()) == 0 }
    }
    #[cfg(not(feature = "f1"))]
    fn erase(a: u32) -> bool {
        // SAFETY: only a full metadata sector on the checked S1 chip.
        a % 4096 == 0
            && metadata(a / 4096)
            && unsafe { bootloader_flash_erase_sector((a / 4096) as usize) == 0 }
    }
    struct Ring;
    impl Pages for Ring {
        #[cfg(feature = "f1")]
        fn erase_sector(&mut self, _: u32) -> bool {
            false
        }
        #[cfg(feature = "f1")]
        fn program(&mut self, _: u32, _: &[u8]) -> bool {
            false
        }
        fn read(&self, a: u32, b: &mut [u8]) -> bool {
            a >= update::log::BASE && read(a, b)
        }
        #[cfg(not(feature = "f1"))]
        fn erase_sector(&mut self, a: u32) -> bool {
            a >= update::log::BASE && erase(a)
        }
        #[cfg(not(feature = "f1"))]
        fn program(&mut self, a: u32, b: &[u8]) -> bool {
            a >= update::log::BASE && write(a, b)
        }
    }
    struct Sdk;
    fn slot(i: Image) -> u32 {
        match i.slot {
            Slot::Zero => 0,
            Slot::One => 1,
        }
    }
    #[cfg(feature = "f1")]
    trait ReadOnly {
        fn entries(&self) -> Option<Pair>;
        fn verified(&self, image: Image) -> bool;
    }
    #[cfg(feature = "f1")]
    use self::ReadOnly as Device;
    impl Device for Sdk {
        fn entries(&self) -> Option<Pair> {
            let mut rows = [[0; 32]; 2];
            let mut block = [0; 128];
            for (i, row) in rows.iter_mut().enumerate() {
                for k in 0..32 {
                    if !read(0x10000 + 4096 * i as u32 + 128 * k, &mut block) {
                        return None;
                    }
                    if k == 0 {
                        row.copy_from_slice(&block[..32]);
                        block[..32].fill(255)
                    }
                    if block != [255; 128] {
                        return None;
                    }
                }
            }
            Some(rows)
        }
        fn verified(&self, image: Image) -> bool {
            // SAFETY: the verifier reads exactly 32 digest bytes before returning.
            unsafe { m1_verify(slot(image), image.sha256.as_ptr()) == 1 }
        }
        #[cfg(not(feature = "f1"))]
        fn replace(&mut self, index: usize, row: Entry) -> bool {
            if index >= 2 {
                return false;
            }
            let a = 0x10000 + 4096 * index as u32;
            erase(a) && (row == [255; 32] || write(a, &row))
        }
    }
    /// Called once by the bootloader after hardware and table validation.
    /// No fall-through to the SDK partition scanner.
    #[no_mangle]
    pub extern "C" fn m1_decide() -> i32 {
        #[cfg(feature = "f1")]
        let (image, op) = {
            let Some(w) = update::log::load(&Ring)
                .and_then(|j| only_accepted(j, &Sdk.entries()?, |image| Sdk.verified(image)))
            else {
                return -1;
            };
            (w, 0)
        };
        #[cfg(not(feature = "f1"))]
        let (image, op) = match update::otadata::boot(&mut Ring, &mut Sdk) {
            Decision::Hold => return -1,
            Decision::Boot { image, .. } => (image, 0),
            Decision::Trial { image, operation } => (image, operation),
        };
        // SAFETY: m1_allow copies the digest before returning.
        unsafe { m1_allow(slot(image), image.sha256.as_ptr(), op) }
    }
    /// # Safety
    /// Bootloader only. hash points to the 32-byte permit being revoked.
    #[no_mangle]
    #[cfg(not(feature = "f1"))]
    pub unsafe extern "C" fn m1_recover(index: u32, hash: *const u8, id: u64) -> i32 {
        let failed = match index {
            0 => Slot::Zero,
            1 => Slot::One,
            _ => return -1,
        };
        // SAFETY: the caller retains this buffer until we have copied it.
        let sha256 = unsafe { hash.cast::<[u8; 32]>().read() };
        match update::otadata::after_trial_failure(
            &mut Ring,
            &mut Sdk,
            Image {
                slot: failed,
                sha256,
            },
            id,
        ) {
            Decision::Boot {
                image,
                updates_allowed: false,
            } if image.slot != failed => {
                // SAFETY: synchronous copy as on first selection.
                unsafe { m1_allow(slot(image), image.sha256.as_ptr(), 0) }
            }
            _ => -1,
        }
    }
    #[panic_handler]
    fn panic(_: &core::panic::PanicInfo) -> ! {
        // SAFETY: Rust runs only after successful hardware initialization.
        unsafe { m1_service() }
    }
}

// P0..P1 precede an accepted working journal. No flash writes, selector,
// recovery, or fallback are available to this temporary loader.
#[cfg(feature = "f1-install")]
mod installer {
    use super::INSTALL_IMAGE;
    extern "C" {
        fn m1_verify(slot: u32, hash: *const u8) -> i32;
        fn m1_allow(slot: u32, hash: *const u8, operation: u64) -> i32;
        #[cfg(not(test))]
        fn m1_service() -> !;
    }
    #[no_mangle]
    pub extern "C" fn m1_decide() -> i32 {
        // SAFETY: both C functions consume this static 32-byte hash synchronously.
        unsafe {
            if m1_verify(1, INSTALL_IMAGE.as_ptr()) != 1 {
                return -1;
            }
            m1_allow(1, INSTALL_IMAGE.as_ptr(), 0)
        }
    }
    #[cfg(not(test))]
    #[panic_handler]
    fn panic(_: &core::panic::PanicInfo) -> ! {
        // SAFETY: boot hardware initialized before entry.
        unsafe { m1_service() }
    }
    #[cfg(test)]
    mod tests {
        use super::*;
        use core::sync::atomic::{AtomicI32, Ordering::SeqCst};
        static VERIFIED: AtomicI32 = AtomicI32::new(0);
        static ALLOWED: AtomicI32 = AtomicI32::new(0);
        #[no_mangle]
        extern "C" fn m1_verify(slot: u32, hash: *const u8) -> i32 {
            // SAFETY: only called by m1_decide with its full live digest.
            if slot != 1 || unsafe { hash.cast::<[u8; 32]>().read() } != INSTALL_IMAGE {
                return -1;
            }
            VERIFIED.load(SeqCst)
        }
        #[no_mangle]
        extern "C" fn m1_allow(slot: u32, hash: *const u8, op: u64) -> i32 {
            ALLOWED.fetch_add(1, SeqCst);
            if op == 0 {
                m1_verify(slot, hash)
            } else {
                -1
            }
        }
        #[test]
        fn only_verified_installer_without_fallback() {
            for outcome in [0, -1, 2] {
                VERIFIED.store(outcome, SeqCst);
                assert_eq!(m1_decide(), -1);
                assert_eq!(ALLOWED.load(SeqCst), 0);
            }
            VERIFIED.store(1, SeqCst);
            assert_eq!(m1_decide(), 1);
            assert_eq!(ALLOWED.load(SeqCst), 1);
        }
    }
}
