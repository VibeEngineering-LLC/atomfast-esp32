//! ESP-IDF 5.5.7 partition boundary for the single journal owner.
//! Never opens application, bootloader, OTA or system data for writes.
use crate::supervisor::{Activity, LOCATION};
use crate::{
    media::{self, Flash, Media, Partition, PAGE},
    s1,
};
use core::ptr;
use esp_idf_sys as sys;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Geometry,
    Range,
    Driver(i32),
}
fn check(code: sys::esp_err_t) -> Result<(), Error> {
    if code == sys::ESP_OK {
        Ok(())
    } else {
        Err(Error::Driver(code))
    }
}
pub struct Chip {
    parts: [*const sys::esp_partition_t; s1::COUNT],
}
struct Iter(sys::esp_partition_iterator_t);
impl Drop for Iter {
    fn drop(&mut self) {
        // SAFETY: this is the remaining iterator or NULL after the final next.
        unsafe { sys::esp_partition_iterator_release(self.0) }
    }
}

/// # Safety
/// The caller must own exclusive journal access, keep the default chip
/// initialized, and prohibit dynamic partition changes for this lifetime.
/// Require board qualification for independent 4096-byte erase, full-range
/// access and separate 64-byte seal writes before enabling this writer.
pub unsafe fn mount() -> Result<Media<Chip>, media::Error<Error>> {
    Media::new(Chip::inspect().map_err(media::Error::Io)?)
}
impl Chip {
    fn inspect() -> Result<Self, Error> {
        // SAFETY: default chip initialized before mount. ESP-IDF partition
        // descriptors live for the application lifetime (esp_partition.h).
        unsafe {
            let chip = sys::esp_flash_default_chip;
            if chip.is_null() {
                return Err(Error::Geometry);
            }
            let (mut configured, mut physical) = (0, 0);
            check(sys::esp_flash_get_size(chip, &mut configured))?;
            check(sys::esp_flash_get_physical_size(chip, &mut physical))?;
            if !s1::validate(configured, physical) {
                return Err(Error::Geometry);
            }
            let mut parts = [ptr::null::<sys::esp_partition_t>(); s1::COUNT];
            let mut it = Iter(sys::esp_partition_find(0xff, 0xff, ptr::null()));
            while !it.0.is_null() {
                let raw = sys::esp_partition_get(it.0);
                let p = raw.as_ref().ok_or(Error::Geometry)?;
                if p.flash_chip != chip || p.erase_size != PAGE as u32 {
                    return Err(Error::Geometry);
                }
                let label = p.label.map(|x| x as u8);
                let end = label.iter().position(|b| *b == 0).ok_or(Error::Geometry)?;
                let i = (0..s1::COUNT)
                    .find(|i| {
                        s1::expected(*i).is_some_and(|row| {
                            row.matches(&label[..end], p.type_, p.subtype, p.address, p.size)
                        })
                    })
                    .ok_or(Error::Geometry)?;
                if !parts[i].is_null() || (p.type_ == 64 && (p.encrypted || p.readonly)) {
                    return Err(Error::Geometry);
                }
                parts[i] = raw;
                it.0 = sys::esp_partition_next(it.0);
            }
            if parts.iter().any(|p| p.is_null()) {
                return Err(Error::Geometry);
            }
            Ok(Self { parts })
        }
    }
    fn address(
        &self,
        p: Partition,
        offset: u32,
        len: usize,
    ) -> Result<*const sys::esp_partition_t, Error> {
        (0..s1::COUNT)
            .find(|i| s1::expected(*i).is_some_and(|e| e.permits(p, offset, len)))
            .map(|i| self.parts[i])
            .ok_or(Error::Range)
    }
}

impl Flash for Chip {
    type Error = Error;
    fn check_s1(&mut self, bytes: u32, p: Partition) -> Result<(), Error> {
        if bytes != media::CHIP_BYTES {
            return Err(Error::Geometry);
        }
        self.address(p, 0, p.bytes as usize).map(|_| ())
    }
    fn read(&mut self, p: Partition, offset: u32, dst: &mut [u8]) -> Result<(), Error> {
        let part = self.address(p, offset, dst.len())?;
        let _operation = LOCATION.enter(Activity::Read);
        crate::flash_read::read(
            offset as usize,
            dst,
            sys::ESP_ERR_NO_MEM as i32,
            |at, buf| {
                // SAFETY: every synchronous read is within the checked partition
                // range and uses the exclusive destination or a private block.
                let rc = unsafe {
                    sys::esp_partition_read(part, at, buf.as_mut_ptr().cast(), buf.len())
                };
                if rc == sys::ESP_OK {
                    Ok(())
                } else {
                    Err(rc)
                }
            },
        )
        .map_err(Error::Driver)
    }
    fn erase_sector(&mut self, p: Partition, offset: u32) -> Result<(), Error> {
        if offset % PAGE as u32 != 0 {
            return Err(Error::Range);
        }
        let part = self.address(p, offset, PAGE)?;
        let _operation = LOCATION.enter(Activity::Erase);
        // SAFETY: one aligned, in-range sector in a validated data partition.
        check(unsafe { sys::esp_partition_erase_range(part, offset as usize, PAGE) })
    }
    fn program(&mut self, p: Partition, offset: u32, src: &[u8]) -> Result<(), Error> {
        let part = self.address(p, offset, src.len())?;
        let _operation = LOCATION.enter(Activity::Program);
        // SAFETY: synchronous transfer from a checked slice. Media verifies
        // erasure before programming and reads the result back separately.
        check(unsafe {
            sys::esp_partition_write(part, offset as usize, src.as_ptr().cast(), src.len())
        })
    }
}

/// Read-only S1 identity check before any subsystem can initialize NVS.
/// # Safety
/// The default chip must be initialized. No dynamic partition changes.
pub unsafe fn inspect_layout() -> Result<(), Error> {
    Chip::inspect().map(|_| ())
}
