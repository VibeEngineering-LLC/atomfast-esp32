// The verified prefix has one local stream in physical order, seq=1..last.
// Even with holes, page complete pages can contain at most page*SLOTS
// measurements. Retain 65 keys strictly before the cursor and a span of 129.
const _: () = assert!(atomfast_core::afm::SLOTS == 21);

pub(crate) fn candidate(before: u64, last: u64) -> (u16, u64) {
    if before <= 65 || last <= 128 {
        return (0, 0);
    }
    let first = (before - 65).min(last - 128);
    let page = (first - 1) / atomfast_core::afm::SLOTS as u64;
    if page > u16::MAX as u64 {
        return (0, 0);
    }
    (page as u16, first)
}
