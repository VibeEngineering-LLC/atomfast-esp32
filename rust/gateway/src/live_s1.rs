//! Exclusive read view for one M1 authentication pass. No OTA writer.
#![cfg(any(test, target_os = "espidf", feature = "f1"))]
use crate::{
    s1,
    update::{
        log::{self, Pages},
        otadata,
        upload::{Proposal, BLOCK, MAX_BLOCKS},
        Image, Journal, Phase, Selection, Slot,
    },
    working_image::{Hardware, Inventory, Live},
};

/// Immutable selection and exact trusted installation lengths, never
/// inferred from the candidate, erased padding or an untrusted header.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Pin {
    pub selection: Proposal,
    pub selected_at: Journal,
    pub working_bytes: usize,
    pub loader_bytes: usize,
}

/// The exclusive update owner must revalidate the authenticated session,
/// selection and access on every read. Keep this check bounded and non-reentrant. Return None for missing or stale facts.
pub trait Owner {
    fn current(&self) -> Option<Pin>;
    /// Fresh §16 inventory including pending operations for this exact pair.
    fn inventory(&self, p: &Proposal, w: Image) -> Option<Inventory>;
}

trait Device {
    /// Validate every S1 partition before reporting configured and physical
    /// sizes and the physical offset of code in the running application.
    fn inspect(&self) -> Option<(u32, u32, u32)>;
    fn fetch(&self, at: u32, dst: &mut [u8]) -> bool;
}

pub struct Reader<'a> {
    owner: &'a mut dyn Owner,
    device: &'a dyn Device,
    pin: Pin,
    base: u32,
}

impl<'a> Reader<'a> {
    fn bind(owner: &'a mut dyn Owner, device: &'a dyn Device) -> Option<Self> {
        let pin = owner.current()?;
        let p = pin.selection;
        let a = pin.selected_at;
        let slot = s1::expected(match p.working {
            Slot::Zero => 10,
            Slot::One => 11,
        })?;
        let signed_len =
            |n: usize| (65536 + BLOCK..=MAX_BLOCKS * BLOCK).contains(&n) && n % 65536 == BLOCK;
        if a.phase != Phase::Accepted
            || a.generation == 0
            || a.operation >= p.session.operation
            || [p.session.boot, p.session.operation, p.session.client].contains(&0)
            || a.working.slot != p.working
            || p.candidate.slot == p.working
            || !signed_len(pin.working_bytes)
            || !signed_len(p.bytes)
            || pin.working_bytes > slot.bytes as usize
            || !(1..=0x8000).contains(&pin.loader_bytes)
        {
            return None;
        }
        let reader = Self {
            owner,
            device,
            pin,
            base: slot.base,
        };
        reader.live()?;
        Some(reader)
    }

    fn fetch(&self, at: u32, dst: &mut [u8]) -> bool {
        self.owner.current() == Some(self.pin) && self.device.fetch(at, dst)
    }

    // Keep SDK selection sectors private. Pages never exposes them.
    fn pair(&self) -> Option<otadata::Pair> {
        let ota = s1::expected(2)?;
        if ota.label != "otadata" || ota.bytes as usize != 2 * BLOCK {
            return None;
        }
        let mut pair = [[0u8; 32]; 2];
        let mut buf = [0; 128];
        for (i, entry) in pair.iter_mut().enumerate() {
            for off in (0..BLOCK).step_by(buf.len()) {
                let at = ota.base.checked_add((i * BLOCK + off) as u32)?;
                if !self.fetch(at, &mut buf) {
                    return None;
                }
                if off == 0 {
                    entry.copy_from_slice(&buf[..32]);
                    buf[..32].fill(255);
                }
                if buf != [255; 128] {
                    return None;
                }
            }
        }
        Some(pair)
    }
}
impl Pages for Reader<'_> {
    fn read(&self, at: u32, dst: &mut [u8]) -> bool {
        let Ok(n) = u32::try_from(dst.len()) else {
            return false;
        };
        let Some(end) = at.checked_add(n) else {
            return false;
        };
        let inside = |base: u32, size: u32| {
            at >= base && base.checked_add(size).is_some_and(|limit| end <= limit)
        };
        n != 0
            && (inside(0, self.pin.loader_bytes as u32)
                || inside(0x8000, 0xc00)
                || inside(log::BASE, log::END - log::BASE)
                || inside(self.base, self.pin.working_bytes as u32))
            && self.fetch(at, dst)
    }
    fn program(&mut self, _: u32, _: &[u8]) -> bool {
        false
    }
    fn erase_sector(&mut self, _: u32) -> bool {
        false
    }
}
impl Hardware for Reader<'_> {
    fn live(&self) -> Option<Live> {
        if self.owner.current()? != self.pin {
            return None;
        }
        let (configured, physical, pc) = self.device.inspect()?;
        // Also exclude unused slot space and the signature sector.
        if !s1::validate(configured, physical)
            || pc.checked_sub(self.base)? as usize >= self.pin.working_bytes - BLOCK
        {
            return None;
        }
        let a = self.pin.selected_at;
        let p = self.pin.selection;
        let j = log::load(self)?;
        if j != a
            && j != (Journal {
                generation: a.generation.checked_add(1)?,
                operation: p.session.operation,
                working: a.working,
                phase: Phase::Writing(p.candidate),
            })
        {
            return None;
        }
        let pair = self.pair()?;
        // B permits older operations. Require the exact A marker even then.
        let selector = otadata::inspect(a, &pair);
        if selector != Selection::Working || otadata::inspect(j, &pair) != selector {
            return None;
        }
        Some(Live {
            selection: p,
            selected_at: a,
            selector,
            executing: self.base,
            working_bytes: self.pin.working_bytes,
            loader_bytes: self.pin.loader_bytes,
            configured,
            physical,
        })
    }
    #[cfg(not(target_os = "espidf"))]
    fn chip(&self) -> Option<crate::target_s3::Chip> {
        None
    }
    fn inventory(&self, p: &Proposal, w: Image) -> Option<Inventory> {
        if *p != self.pin.selection
            || w != self.pin.selected_at.working
            || self.owner.current()? != self.pin
        {
            return None;
        }
        let facts = self.owner.inventory(p, w)?;
        if facts.observed.iter().any(|v| !matches!(v, Some(0..=3))) {
            return None;
        }
        Some(facts)
    }
}

#[cfg(target_os = "espidf")]
#[allow(unsafe_code)]
mod sdk {
    use super::*;
    use crate::{
        idf_flash,
        media::CHIP_BYTES,
        supervisor::{Activity, LOCATION},
    };
    use esp_idf_sys as sys;
    unsafe extern "C" {
        // ESP-IDF 5.5.7 bootloader_support/include/esp_flash_encrypt.h
        fn esp_flash_encryption_enabled() -> bool;
    }
    struct S3;
    impl Device for S3 {
        fn inspect(&self) -> Option<(u32, u32, u32)> {
            // SAFETY: open requires initialized IDF and a static partition
            // table. Chip::inspect only succeeds if both measured sizes
            // equal CHIP_BYTES and all 15 entries match S1.
            unsafe {
                if esp_flash_encryption_enabled() {
                    return None;
                }
                idf_flash::inspect_layout().ok()?;
            }
            // Same mapped function as esp_ota_ops.c:718. Translate its code
            // address without invoking the SDK's assert/abort on a bad map.
            let pc = unsafe {
                sys::spi_flash_cache2phys(sys::esp_ota_get_running_partition as *const _)
            };
            if pc == u32::MAX as usize {
                return None;
            }
            Some((CHIP_BYTES, CHIP_BYTES, u32::try_from(pc).ok()?))
        }
        fn fetch(&self, at: u32, dst: &mut [u8]) -> bool {
            let _operation = LOCATION.enter(Activity::Read);
            // SAFETY: private callers bound the complete range before this
            // synchronous raw read. NULL selects the inspected default chip.
            unsafe {
                sys::esp_flash_read(
                    core::ptr::null_mut(),
                    dst.as_mut_ptr().cast(),
                    at,
                    dst.len() as u32,
                ) == sys::ESP_OK
            }
        }
    }
    impl<'a> Reader<'a> {
        /// # Safety
        /// Require initialized IDF, static S1, unencrypted default flash,
        /// exclusive update ownership and stable mappings throughout this
        /// pass. No concurrent changes to journal, selector or installed data.
        pub unsafe fn open(owner: &'a mut dyn Owner) -> Option<Self> {
            Self::bind(owner, &S3)
        }
    }
}
#[cfg(test)]
#[path = "live_s1_tests.rs"]
mod tests;
