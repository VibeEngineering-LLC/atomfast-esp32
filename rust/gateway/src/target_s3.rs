//! Target constraints for the M1 S1 application map, ESP-IDF v5.5.7.
//! A successful check alone says nothing about authenticity.
use crate::{
    s1,
    signed_stream::Segment,
    update::{
        upload::{BLOCK, MAX_BLOCKS, PROFILE},
        Slot,
    },
};

#[derive(Clone, Copy)]
pub struct Chip {
    pub id: u32,
    /// Both revisions are major * 100 + minor, as in efuse_hal.h.
    pub revision: u32,
    pub block: u32,
}

#[cfg(target_os = "espidf")]
impl Chip {
    #[allow(unsafe_code)]
    pub fn read() -> Self {
        const _: () = assert!(esp_idf_sys::CONFIG_IDF_TARGET_ESP32S3 == 1);
        unsafe extern "C" {
            fn efuse_hal_chip_revision() -> u32;
            fn efuse_hal_blk_version() -> u32;
        }
        // SAFETY: parameterless read-only HAL functions from the linked S3
        // SDK (components/hal/include/hal/efuse_hal.h), after IDF startup.
        unsafe {
            Self {
                id: esp_idf_sys::CONFIG_IDF_FIRMWARE_CHIP_ID,
                revision: efuse_hal_chip_revision(),
                block: efuse_hal_blk_version(),
            }
        }
    }
}

const PAGE: u32 = 65536;
const IRAM: u32 = 0x40374000;
// Reserve all of boot117 from bootloader_iram_seg_start, including
// the 0x3000 bytes below the app linker's SRAM_IRAM_END.
const LOADER: u32 = 0x403c8700;
const DRAM: u32 = 0x3fc88000;
const DELTA: u32 = 0x40378000 - DRAM;
const DROM: u32 = 0x3c000000;
const IROM: u32 = 0x42000000;

// Compare SRAM spans on the instruction bus. In particular an IRAM
// segment can straddle the beginning of the dual-mapped region.
fn canonical(addr: u32) -> u32 {
    if (DRAM..LOADER - DELTA).contains(&addr) {
        addr + DELTA
    } else {
        addr
    }
}

pub fn check(
    chip: Chip,
    slot: Slot,
    bytes: usize,
    b: &[u8; 544],
    segments: &[Segment],
) -> Option<()> {
    let part = s1::expected(match slot {
        Slot::Zero => 10,
        Slot::One => 11,
    })?;
    let body = bytes.checked_sub(BLOCK)?;
    let rev = |n: usize| u16::from_le_bytes([b[n], b[n + 1]]) as u32;
    let word = |n: usize| u32::from_le_bytes([b[n], b[n + 1], b[n + 2], b[n + 3]]);
    // Require explicit upper bounds within this SDK build's supported
    // versions. Do not relax the profile for eFuse override bits.
    if bytes > part.bytes as usize
        || bytes > MAX_BLOCKS * BLOCK
        || body % PAGE as usize != 0
        || part.base % PAGE != 0
        || b[0] != 0xe9
        || !(1..=16).contains(&segments.len())
        || segments.len() != b[1] as usize
        || b[2..4] != [3, 0x5f]
        || b[8..12] != [0xee, 0, 0, 0]
        || chip.id != 9
        || rev(12) != chip.id
        || b[14] != 0
        || !(1..=99).contains(&rev(17))
        || !(rev(15)..=rev(17)).contains(&chip.revision)
        || b[19..24] != [0, 0, 0, 0, 1]
        || word(24) != segments[0].address
        || word(28) as usize != segments[0].bytes
        || segments[0].bytes < 512
        || word(32) != 0xabcd5432
        || !b[80..112].starts_with(PROFILE.as_bytes())
        || b[80 + PROFILE.len()..112] != [0; 32 - PROFILE.len()]
        || !(1..=199).contains(&rev(210))
        || !(rev(208)..=rev(210)).contains(&chip.block)
        || b[212] != 16
    {
        return None;
    }
    // F1 signs the whole MMU page. IDF locates the signature at the
    // next 4 KiB boundary, so FF outside the ESP image cannot fill that gap.
    #[cfg(any(feature = "f1", feature = "f1-install", feature = "f1-fixture"))]
    if !segments.last()?.verified_pad(body) {
        return None;
    }
    let entry = word(4);
    let mut has_entry = false;
    let mut irom = false;
    let mut pos = 24usize;
    for (n, s) in segments.iter().enumerate() {
        let start = s.address;
        let end = start.checked_add(u32::try_from(s.bytes).ok()?)?;
        if s.offset != pos.checked_add(8)? || s.bytes == 0 || s.bytes % 4 != 0 || start % 4 != 0 {
            return None;
        }
        pos = s.offset.checked_add(s.bytes)?;
        if pos > body {
            return None;
        }
        // Only the terminal secure-pad-v2 segment has no load address.
        // Never treat it as mapped memory or an executable entry point.
        if start == 0 {
            if n == 0 || n + 1 != segments.len() || !s.verified_pad(body) {
                return None;
            }
            continue;
        }
        let in_range = |lo, hi| lo <= start && end <= hi;
        let d = in_range(DROM + 32, 0x3e000000);
        let i = in_range(IROM + 32, 0x42800000);
        if d != (n == 0) {
            return None;
        }
        if d || i {
            let physical = part.base.checked_add(s.offset as u32)?;
            if physical % PAGE != start % PAGE {
                return None;
            }
            // One mapping per bus in boot117. S3 shares MMU indices
            // across both buses. DROM follows the last IROM page.
            if i {
                if irom || (end - 1 - IROM) / PAGE >= (segments[0].address - DROM) / PAGE {
                    return None;
                }
                irom = true;
            }
        } else if !in_range(IRAM, LOADER)
            && !in_range(DRAM, LOADER - DELTA)
            && !in_range(0x50000000, 0x50002000)
            && !in_range(0x600fe000, 0x600fffe8)
        {
            return None;
        }
        let a = canonical(start);
        for prev in &segments[..n] {
            let b = canonical(prev.address);
            if a < b + prev.bytes as u32 && b < a + s.bytes as u32 {
                return None;
            }
        }
        if (i || in_range(IRAM, LOADER)) && (start..end).contains(&entry) {
            has_entry = true;
        }
    }
    (irom && has_entry && entry % 4 == 0 && (pos + 1).next_multiple_of(16) + 32 <= body)
        .then_some(())
}
