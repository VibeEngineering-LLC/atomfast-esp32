// Adjacent page only. The physical page must already be present.
pub(crate) fn extend(sealed: u16, page: u16, count: u16) -> Option<u16> {
    if page == sealed && page < count {
        Some(page + 1)
    } else {
        None
    }
}

// No wrap at u64::MAX. The caller also checks stream and instance.
pub(crate) fn follows(last: u64, next: u64, version: u32, order: u64) -> bool {
    version == 1 && order != 0 && next > last && next - last == 1
}

// For a marker 1,129,257,... return the preceding marker, or zero.
pub(crate) fn previous(seq: u64) -> u64 {
    if seq > 128 { seq - 128 } else { 0 }
}
