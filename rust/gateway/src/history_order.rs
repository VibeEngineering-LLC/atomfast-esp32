// Each active index denotes a distinct physical group. For a non-full
// page, order[last] is the unused slot last. Otherwise it is the victim.
// Pre: 0 <= pos <= last < 64, order[..=last] permutes 0..=last.
// Post: ranks before pos and after last are unchanged, old[pos..last]
// moves one rank right, rank pos and the return value are old[last].
#[inline]
pub fn promote(order: &mut [u8; 64], pos: usize, last: usize) -> u8 {
    let slot = order[last];
    order.copy_within(pos..last, pos + 1);
    order[pos] = slot;
    slot
}
