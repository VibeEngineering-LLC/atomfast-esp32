//! Internal AFM1 targets without a card (ХР-02, storage.md §af-quota).
//! Changing targets neither frees disabled history nor selects a victim.

pub const PROFILE_PAGES: u16 = 5_184;
pub const SLOTS_PER_PAGE: u32 = 21;

/// Array order follows the permanent stream numbers 1, 2 and 3.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stream {
    Raw,
    Aggregate,
    Environment,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Quotas {
    pub reserved_pages: u16,
    /// Estimates only. A physical page may contain several streams.
    pub page_targets: [u32; 3],
    /// Includes occupied slots of disabled streams. Excludes M1XC and spare status words.
    pub total_slots: u32,
    /// Flexible targets, not hard limits.
    pub slot_targets: [u32; 3],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuotaError {
    OutsideProfile,
    InactivePriority,
}

/// Supply pages after excluding system partitions. Smaller volumes give
/// arithmetic estimates only, without validating the service area layout.
/// With no explicit priority, prefer raw, then aggregate, then environment.
pub fn quotas(
    pages: u16,
    active: [bool; 3],
    priority: Option<Stream>,
) -> Result<Quotas, QuotaError> {
    if pages > PROFILE_PAGES {
        return Err(QuotaError::OutsideProfile);
    }
    let reserved_pages = pages.div_ceil(10);
    let data_pages = u32::from(pages - reserved_pages);
    let total_slots = data_pages * SLOTS_PER_PAGE;
    let mut result = Quotas {
        reserved_pages,
        page_targets: [0; 3],
        total_slots,
        slot_targets: [0; 3],
    };
    let first = match priority {
        Some(stream) if active[stream as usize] => stream as usize,
        Some(_) => return Err(QuotaError::InactivePriority),
        None => match active.iter().position(|&enabled| enabled) {
            Some(index) => index,
            None => return Ok(result),
        },
    };
    let (major, minor) = match active.iter().filter(|&&enabled| enabled).count() {
        1 => (90, 0),
        2 => (70, 20),
        _ => (60, 15),
    };
    let mut weights = active.map(|enabled| if enabled { minor } else { 0 });
    weights[first] = major;
    // Estimate pages from the original area. Apportion actual slots only
    // after protecting whole reserve pages (af08-capacity.md §01).
    result.page_targets = apportion(u32::from(pages), 100, data_pages, weights, first);
    result.slot_targets = apportion(total_slots, 90, total_slots, weights, first);
    Ok(result)
}

fn apportion(base: u32, divisor: u32, budget: u32, weights: [u32; 3], first: usize) -> [u32; 3] {
    // Largest product is 97_965 * 90. The sum of floors cannot exceed
    // floor(base * 90 / divisor) = budget. At most two units remain.
    let products = weights.map(|weight| base * weight);
    let mut targets = products.map(|value| value / divisor);
    let mut order = [0, 1, 2];
    order.sort_unstable_by_key(|&i| (divisor - products[i] % divisor, i != first, i));
    let remaining = budget - targets.iter().sum::<u32>();
    for &i in order.iter().take(remaining as usize) {
        targets[i] += 1;
    }
    targets
}

#[cfg(test)]
mod tests {
    use super::*;
    use Stream::*;

    #[test]
    fn profile_examples() {
        for (active, pages, slots) in [
            ([false; 3], [0; 3], [0; 3]),
            ([true, false, false], [4665, 0, 0], [97_965, 0, 0]),
            ([true, true, false], [3629, 1036, 0], [76_195, 21_770, 0]),
            ([true; 3], [3110, 778, 777], [65_310, 16_328, 16_327]),
        ] {
            let q = quotas(5184, active, None).unwrap();
            assert_eq!(q.reserved_pages, 519);
            assert_eq!(q.total_slots, 97_965);
            assert_eq!(q.page_targets, pages);
            assert_eq!(q.slot_targets, slots);
        }
    }

    #[test]
    fn all_selections_and_priorities() {
        for mask in 0u8..8 {
            let active = [1, 2, 4].map(|bit| mask & bit != 0);
            for priority in [None, Some(Raw), Some(Aggregate), Some(Environment)] {
                let result = quotas(5184, active, priority);
                if priority.is_some_and(|s| !active[s as usize]) {
                    assert_eq!(result, Err(QuotaError::InactivePriority));
                    continue;
                }
                let q = result.unwrap();
                let first = priority.map_or(mask.trailing_zeros() as usize, |s| s as usize);
                let mut smaller = [16_328, 16_327].into_iter();
                for (i, enabled) in active.into_iter().enumerate() {
                    let expected = match (enabled, mask.count_ones(), i == first) {
                        (false, _, _) => 0,
                        (_, 1, _) => 97_965,
                        (_, 2, true) => 76_195,
                        (_, 2, false) => 21_770,
                        (_, _, true) => 65_310,
                        (_, _, false) => smaller.next().unwrap(),
                    };
                    assert_eq!(q.slot_targets[i], expected);
                }
            }
        }
    }

    #[test]
    fn reserve_and_rounding_boundaries() {
        for pages in 0..=PROFILE_PAGES {
            let q = quotas(pages, [true; 3], Some(Environment)).unwrap();
            let usable = u32::from(pages) * 9 / 10;
            assert_eq!(q.page_targets.iter().sum::<u32>(), usable);
            assert_eq!(u32::from(q.reserved_pages) + usable, u32::from(pages));
            assert_eq!(q.slot_targets.iter().sum::<u32>(), usable * 21);
        }
        for pages in [5185, u16::MAX] {
            assert_eq!(
                quotas(pages, [true; 3], None),
                Err(QuotaError::OutsideProfile)
            );
        }
        let q = quotas(100, [false, true, true], None).unwrap();
        assert_eq!(q.page_targets, [0, 70, 20]);
        assert_eq!(q.reserved_pages, 10);
        // At four pages, 2.8 and 0.8 tie for the last usable page.
        let q = quotas(4, [true, false, true], Some(Environment)).unwrap();
        assert_eq!(q.page_targets, [0, 0, 3]);
        assert_eq!(q.slot_targets, [14, 0, 49]);
    }
}
