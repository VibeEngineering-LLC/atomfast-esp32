// A verified block starts at first and covers at least 129 consecutive
// distinct local stream-1 keys. All earlier pages have smaller sequences.
// Keep at least 65 visible keys, including one for the continuation flag.
pub(crate) fn start(
    page: u16, sealed: u16, pages: u16,
    first: u64, last: u64, before: u64,
    max_order: u64, high: u64, versions: bool,
) -> u16 {
    if versions || page >= sealed || sealed > pages || first == 0
        || max_order == 0 || max_order > high
        || last < first || last - first < 128
        || (before != 0 && (before <= first || before - first <= 64))
    {
        return 0;
    }
    page
}
