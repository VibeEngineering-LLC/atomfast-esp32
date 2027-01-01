//! M1 measurement data pages only (af08-capacity.md 18, 267–271).
//! A single writer supplies one row per group, including a zero row for a
//! new key. Rebuild from the verified plan and actual occupancy after restart.
//! Apply to a candidate generation. Publish promises together with the plan,
//! discard the candidate on a failed transition. Check catalog and status
//! capacity separately. The first time correction shares its primary slot.

use atomfast_core::measurement::Plan;

pub const PAGES: u32 = 248;
const SLOTS: u32 = 15;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Key {
    pub instance: [u8; 24],
    pub dictionary_revision: u64,
}

#[derive(Clone, Copy, Default, Debug, Eq, PartialEq)]
pub struct Counts {
    pub primary: u32,
    pub continuation: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Group {
    pub key: Key,
    pub occupied: Counts,
    pub promised: Counts,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Duplicate,
    Missing,
    Plan,
    State,
    Full,
}

impl Group {
    fn pages(&self) -> Result<u32, Error> {
        let count = |used: u32, held: u32| {
            used.checked_add(held)
                .map(|n| n.div_ceil(SLOTS))
                .ok_or(Error::Full)
        };
        let a = count(self.occupied.primary, self.promised.primary)?;
        let l = count(self.occupied.continuation, self.promised.continuation)?;
        // Even two ceil(u32::MAX / 15) values fit u32.
        Ok(a + l)
    }
}

pub struct Space<'a> {
    active: &'a mut Group,
    other_pages: u32,
}

impl<'a> Space<'a> {
    /// Hold the whole table exclusively while using the cached cost of other keys.
    pub fn open(groups: &'a mut [Group], key: Key) -> Result<Self, Error> {
        let mut selected = None;
        let mut total = 0;
        for (i, g) in groups.iter().enumerate() {
            if groups[..i].iter().any(|other| other.key == g.key) {
                return Err(Error::Duplicate);
            }
            let pages = g.pages()?;
            total += pages;
            if total > PAGES {
                return Err(Error::Full);
            }
            if g.key == key {
                selected = Some((i, pages));
            }
        }
        let (i, pages) = selected.ok_or(Error::Missing)?;
        Ok(Self {
            active: &mut groups[i],
            other_pages: total - pages,
        })
    }

    pub(crate) fn candidate<T, E>(
        &mut self,
        f: impl FnOnce(&mut Space<'_>) -> Result<T, E>,
    ) -> Result<T, E> {
        let mut next = *self.active;
        let result = f(&mut Space {
            active: &mut next,
            other_pages: self.other_pages,
        })?;
        *self.active = next;
        Ok(result)
    }

    pub(crate) fn group(&self) -> Group {
        *self.active
    }
    pub(crate) fn restored(active: &'a mut Group, other_pages: u32) -> Result<Self, Error> {
        if other_pages > PAGES || active.pages()? > PAGES - other_pages {
            return Err(Error::Full);
        }
        Ok(Self {
            active,
            other_pages,
        })
    }
    pub fn promised(&self) -> Counts {
        self.active.promised
    }

    fn apply(&mut self, next: Group) -> Result<(), Error> {
        if self.other_pages + next.pages()? > PAGES {
            return Err(Error::Full);
        }
        *self.active = next;
        Ok(())
    }

    /// Supply the result to Series::new. For continuous operation this
    /// reserves the minimum one attempt defined by Plan::required_slots.
    pub fn reserve_plan(&mut self, plan: &Plan) -> Result<u32, Error> {
        let n = plan.required_slots().map_err(|_| Error::Plan)?;
        let mut next = *self.active;
        next.promised.primary = next.promised.primary.checked_add(n).ok_or(Error::Full)?;
        self.apply(next)?;
        Ok(n)
    }

    /// Call once per accepted resume, with the current attempt's segment
    /// count before resuming. Earlier segments already own their places.
    /// Pass the returned increment to Event::Resume { slots }.
    pub fn reserve_resume(&mut self, segments: u64) -> Result<u32, Error> {
        if segments == 0 || self.active.promised.primary == 0 {
            return Err(Error::State);
        }
        let after = segments.checked_add(1).ok_or(Error::Full)?;
        let needed = (after - 1).div_ceil(3);
        let previous = (segments - 1).div_ceil(3);
        if needed > u64::from(PAGES * SLOTS) {
            return Err(Error::Full);
        }
        let mut next = *self.active;
        let held = next.promised.continuation;
        if previous > u64::from(next.occupied.continuation) + u64::from(held) {
            return Err(Error::State);
        }
        let extra = (needed - previous) as u32;
        next.promised.continuation = held.checked_add(extra).ok_or(Error::Full)?;
        self.apply(next)?;
        Ok(extra)
    }

    /// Settle only promises owned by the current plan. Committed slots
    /// become occupied. Release unused promises only on proven cancellation.
    pub fn settle(&mut self, committed: Counts, cancelled: Counts) -> Result<(), Error> {
        let mut next = *self.active;
        let remaining = |held: u32, used: u32, released: u32| {
            held.checked_sub(used)
                .and_then(|n| n.checked_sub(released))
                .ok_or(Error::State)
        };
        next.promised.primary =
            remaining(next.promised.primary, committed.primary, cancelled.primary)?;
        next.promised.continuation = remaining(
            next.promised.continuation,
            committed.continuation,
            cancelled.continuation,
        )?;
        // Both sums are bounded by the previously validated page capacity.
        next.occupied.primary += committed.primary;
        next.occupied.continuation += committed.continuation;
        self.apply(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atomfast_core::measurement::{Start, Stop};

    const KEY: Key = Key {
        instance: [1; 24],
        dictionary_revision: 1,
    };
    const PLAN: Plan = Plan {
        start: Start::Now,
        stop: Stop::Duration(10),
        results: 1000,
        pause_s: 0,
        retry_invalid: true,
        lost_max: 0,
    };

    fn empty(key: Key) -> Group {
        Group {
            key,
            occupied: Counts::default(),
            promised: Counts::default(),
        }
    }

    #[test]
    fn promised_attempts_cannot_be_consumed_by_a_resume() {
        let mut groups = [empty(KEY)];
        let mut space = Space::open(&mut groups, KEY).unwrap();
        assert_eq!(space.reserve_plan(&PLAN), Ok(3000));
        for _ in 0..720 {
            assert_eq!(space.reserve_resume(1), Ok(1));
            assert_eq!(space.reserve_resume(2), Ok(0));
            space
                .settle(
                    Counts {
                        primary: 1,
                        continuation: 1,
                    },
                    Counts::default(),
                )
                .unwrap();
        }
        let before = space.promised();
        assert_eq!(before.primary, 2280);
        assert_eq!(space.reserve_resume(1), Err(Error::Full));
        assert_eq!(space.promised(), before);
        assert_eq!(groups[0].pages(), Ok(248));
        assert_eq!(groups[0].occupied.continuation, 720);
    }

    #[test]
    fn page_rounding_is_per_key_and_per_kind() {
        for other in [
            Key {
                instance: [2; 24],
                ..KEY
            },
            Key {
                dictionary_revision: 1 + (1 << 32),
                ..KEY
            },
        ] {
            let mut rows = [empty(KEY), empty(other)];
            rows[1].promised.primary = 246 * 15 + 1;
            let mut space = Space::open(&mut rows, KEY).unwrap();
            let one = Plan {
                results: 1,
                retry_invalid: false,
                ..PLAN
            };
            assert_eq!(space.reserve_plan(&one), Ok(1));
            assert_eq!(space.reserve_resume(1), Err(Error::Full));
            assert_eq!(space.promised().continuation, 0);
            rows[1].promised.primary -= 1;
            let mut space = Space::open(&mut rows, KEY).unwrap();
            for (segments, extra) in [(1, 1), (2, 0), (3, 0), (4, 1), (5, 0), (6, 0), (7, 1)] {
                assert_eq!(space.reserve_resume(segments), Ok(extra));
            }
            assert_eq!(
                space.promised(),
                Counts {
                    primary: 1,
                    continuation: 3
                }
            );
        }
    }

    #[test]
    fn invalid_or_over_budget_requests_do_not_change_state() {
        let mut rows = [empty(KEY)];
        rows[0].occupied.primary = 721;
        let initial = rows;
        let mut space = Space::open(&mut rows, KEY).unwrap();
        assert_eq!(space.reserve_plan(&PLAN), Err(Error::Full));
        assert_eq!(
            space.reserve_plan(&Plan {
                results: 1001,
                ..PLAN
            }),
            Err(Error::Plan)
        );
        assert_eq!(space.reserve_resume(1), Err(Error::State));
        assert_eq!(rows, initial);
        let mut space = Space::open(&mut rows, KEY).unwrap();
        assert_eq!(
            space.reserve_plan(&Plan {
                retry_invalid: false,
                ..PLAN
            }),
            Ok(1000)
        );
        let before = space.promised();
        assert_eq!(space.reserve_resume(0), Err(Error::State));
        assert_eq!(space.reserve_resume(u64::MAX), Err(Error::Full));
        assert_eq!(space.settle(before, before), Err(Error::State));
        assert_eq!(space.promised(), before);
        space.settle(Counts::default(), before).unwrap();
        assert_eq!(rows, initial);
    }

    #[test]
    fn refuse_duplicate_missing_and_overflowed_recovered_groups() {
        let mut rows = [empty(KEY), empty(KEY)];
        assert!(matches!(Space::open(&mut rows, KEY), Err(Error::Duplicate)));
        assert!(matches!(Space::open(&mut [], KEY), Err(Error::Missing)));
        rows[0].occupied.primary = u32::MAX;
        rows[0].promised.primary = 1;
        assert!(matches!(Space::open(&mut rows[..1], KEY), Err(Error::Full)));
    }
}
