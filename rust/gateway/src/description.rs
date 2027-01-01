//! Explicit ESP-IDF 5.5.7 image description. The SDK's weak default names
//! the CMake wrapper instead of the Rust binary. esptool fills the ELF digest.
use esp_idf_sys as sys;
const fn field(value: &str) -> [core::ffi::c_char; 32] {
    let bytes = value.as_bytes();
    assert!(!bytes.is_empty() && bytes.len() < 32);
    let mut out = [0; 32];
    let mut i = 0;
    while i < bytes.len() {
        assert!(bytes[i] != 0);
        out[i] = bytes[i] as _;
        i += 1;
    }
    out
}
const _: () = assert!(core::mem::size_of::<sys::esp_app_desc_t>() == 256);
const _: () = assert!(
    sys::ESP_IDF_VERSION_MAJOR == 5
        && sys::ESP_IDF_VERSION_MINOR == 5
        && sys::ESP_IDF_VERSION_PATCH == 7
);
#[used]
#[no_mangle]
#[link_section = ".rodata_desc"]
pub static esp_app_desc: sys::esp_app_desc_t = sys::esp_app_desc_t {
    magic_word: sys::ESP_APP_DESC_MAGIC_WORD,
    secure_version: 0,
    reserv1: [0; 2],
    version: field(env!("CARGO_PKG_VERSION")),
    project_name: field(super::IMAGE_NAME),
    time: [0; 16],
    date: [0; 16],
    idf_ver: field("v5.5.7"),
    app_elf_sha256: [0; 32],
    min_efuse_blk_rev_full: sys::CONFIG_ESP_EFUSE_BLOCK_REV_MIN_FULL as _,
    max_efuse_blk_rev_full: sys::CONFIG_ESP_EFUSE_BLOCK_REV_MAX_FULL as _,
    mmu_page_size: sys::CONFIG_MMU_PAGE_SIZE.ilog2() as _,
    reserv3: [0; 3],
    reserv2: [0; 18],
};
