//! Single-writer delivery of local raw records and time corrections. A lane is
//! retained by the owner, while the transport only borrows the wire bytes.
extern crate alloc;
use super::*;
use crate::afm_store::batch::{Action, Batch, Held, Scratch};
use crate::catalog::Source;
use alloc::vec::Vec;
use atomfast_core::{
    batch::{self, Raw},
    exchange::{Attempt, Operation, Position, HEADER, MAX_ROWS},
};

// AF-08 capacity §02. The flash journal remains authoritative. These
// bounded hints accelerate new registrations during an ongoing scan.
const BURST: usize = 80;
const CURRENT: usize = 20;
#[derive(Default)]
pub(super) struct Recent(alloc::collections::VecDeque<(u64, usize)>);
impl Recent {
    pub(super) fn published(&mut self, order: u64, slot: usize) {
        if self.0.capacity() < BURST {
            return;
        }
        if self.0.len() == BURST {
            self.0.pop_front();
        }
        self.0.push_back((order, slot));
    }
}
#[derive(Default)]
struct Priority {
    boundary: Option<u64>,
    after: u64,
    pending: bool,
}

struct Row {
    slot: usize,
    original: Slot,
    dictionary: u64,
}
#[derive(Default)]
pub struct Lane {
    limit: Option<usize>,
    pass: Option<(usize, usize)>,
    cursor: usize,
    pass_source: Option<Source>,
    priority: Priority,
    pub(crate) needed: Option<(u32, Source, Option<u32>)>,
    // Scoped to one verified dispatch. Bare lanes are original-only.
    pub(crate) approved_clock: Option<u32>,
    records: Vec<Row>,
    positions: Vec<Position>,
    wire: Vec<u8>,
    active: Option<Attempt>,
    previous: Option<Attempt>,
    issued: bool,
}

fn scratch<'a>(w: &'a mut Scratch<'_>) -> Scratch<'a> {
    Scratch {
        pair: w.pair,
        page: w.page,
        descriptor: w.descriptor,
        patches: w.patches,
    }
}
fn capacity<T, E>(v: &mut Vec<T>, n: usize) -> Result<(), Failure<E>> {
    v.clear();
    v.try_reserve_exact(n).map_err(|_| Failure::Mismatch)
}

impl Lane {
    // The journal owner serializes claims. Only the scan moves between
    // workers. Held originals and admission history stay with the request.
    pub(crate) fn swap_scan(&mut self, other: &mut Self) {
        use core::mem::swap;
        swap(&mut self.cursor, &mut other.cursor);
        swap(&mut self.pass, &mut other.pass);
        swap(&mut self.priority, &mut other.priority);
        swap(&mut self.pass_source, &mut other.pass_source);
        swap(&mut self.needed, &mut other.needed);
    }
    pub(crate) fn begin_pass(&mut self, first: Source) {
        self.priority = Priority::default();
        self.pass_source = Some(first);
        self.needed = None;
        self.pass = Some((0, usize::MAX));
    }
    pub(crate) fn freeze<F: Flash>(
        &mut self,
        dir: &mut Directory<'_>,
        store: &mut Store<'_, F>,
        page: &mut Page,
    ) -> Result<(), Failure<F::Error>> {
        if self.priority.boundary.is_none() {
            if !dir.valid(store) {
                return Err(Failure::Mismatch);
            }
            let head = crate::registration::read(store.active_descriptor(page)?, dir.instance)
                .ok_or(Failure::Mismatch)?;
            if dir.recent.0.capacity() < BURST {
                dir.recent
                    .0
                    .try_reserve_exact(BURST)
                    .map_err(|_| Failure::Mismatch)?;
            }
            let slots = store.count() as usize * SLOTS;
            self.pass = Some((slots, slots));
            self.priority.boundary = Some(head.order);
            self.priority.after = head.order;
        }
        Ok(())
    }
    pub(crate) fn retire_interrupted(&mut self) {
        self.previous = self.active.take();
        self.wire.clear();
    }
    pub(crate) fn refresh(&mut self, dir: &Directory<'_>) {
        self.priority.pending = self.priority.boundary.is_some()
            && dir
                .recent
                .0
                .back()
                .is_some_and(|r| r.0 > self.priority.after);
    }
    pub(crate) fn more(&self) -> bool {
        self.priority.pending || self.pass.is_some_and(|(_, left)| left != 0)
    }
    pub(crate) fn set_limit(&mut self, n: usize) {
        self.limit = Some(n);
    }

    pub(crate) fn attempt(&self) -> Option<Attempt> {
        self.active
    }
    pub(crate) fn expected(&self) -> &[Position] {
        &self.positions
    }
    fn holds<E>(&self) -> Result<Vec<Held<'_>>, Failure<E>> {
        let mut held = Vec::new();
        capacity(&mut held, self.records.len())?;
        for (r, pos) in self.records.iter().zip(&self.positions) {
            held.push(
                Held::local_raw(r.slot, &r.original, pos.source_revision)
                    .ok_or(Failure::Mismatch)?,
            );
        }
        Ok(held)
    }
    /// Visit at most 84 slots per call. Zero means no eligible row in
    /// this window, not proof that the complete journal has drained.
    pub fn start<F: Flash>(
        &mut self,
        dir: &mut Directory<'_>,
        store: &mut Store<'_, F>,
        a: Attempt,
        mut active: impl FnMut() -> Option<Attempt>,
        mut confirmed: impl FnMut(Source) -> bool,
        mut w: Scratch<'_>,
    ) -> Result<usize, Failure<F::Error>> {
        if self.active.is_some()
            || !dir.valid(store)
            || dir.next != PAGES
            || !dir.binding.accepts(&a)
            || a.worker > 1
            || a.database_generation == 0
            || a.target == [0; 24]
            || a.session == [0; 24]
            || a.grant == [0; 24]
            || a.attempt == [0; 24]
            || a.batch_generation == 0
            || active() != Some(a)
            || self.previous.is_some_and(|v| {
                v.session == a.session
                    && (v.attempt == a.attempt || v.batch_generation >= a.batch_generation)
            })
        {
            return Err(Failure::Mismatch);
        }
        // Physical history stays fixed. New raw slots may be on later pages
        // or may replace a slot already visited in this pass.
        self.needed = None;
        let available = store.count() as usize * SLOTS;
        let (total, mut left) = match self.pass {
            Some((_, usize::MAX)) | None => (available, available),
            Some((n, left)) if n <= available => (n, left),
            _ => return Err(Failure::Mismatch),
        };
        self.refresh(dir);
        if left == 0 && !self.priority.pending {
            if self.pass.is_some() {
                self.pass = Some((total, 0));
            }

            return Ok(0);
        }
        capacity(&mut self.records, MAX_ROWS)?;
        capacity(&mut self.positions, MAX_ROWS)?;
        let [statuses, data] = &mut *w.pair;
        let mut previous = None;
        let mut cursor = self.cursor % total.max(1);
        let limit = self.limit.unwrap_or(MAX_ROWS);
        let reserved = (limit * CURRENT).div_ceil(MAX_ROWS);
        let mut picked = 0;
        let mut after = self.priority.after;
        let recent = &dir.recent.0;
        let mut next = if self.priority.pending {
            recent.partition_point(|&(order, _)| order <= after)
        } else {
            recent.len()
        };
        let mut cached = None;
        let mut prior = [State::Empty; MAX_ROWS];
        let mut examined = 0;
        while examined < 4 * SLOTS {
            let live = next < recent.len() && (picked < reserved || left == 0);
            let before = after;
            let at = if live {
                let (order, position) = recent[next];
                next += 1;
                after = order;
                if position >= available {
                    return Err(Failure::Mismatch);
                }
                position
            } else {
                if left == 0 {
                    break;
                }
                let at = cursor;
                if self.pass.is_some()
                    && dir.index.pages[at / SLOTS].oldest[Stream::Raw as usize] == NONE
                {
                    let skip = (SLOTS - at % SLOTS).min(left);
                    cursor = (cursor + skip) % total;
                    left -= skip;
                    continue;
                }
                left -= 1;
                cursor = (cursor + 1) % total;
                at
            };
            let page = at / SLOTS;
            examined += 1;
            if previous != Some(page) {
                store.placement_group(dir.binding, page / status::GROUP, w.descriptor, statuses)?;
                store.read_page(page as u16, data)?;
                previous = Some(page);
            }
            let s =
                status::placement_status(statuses, page, at % SLOTS).ok_or(Failure::Mismatch)?;
            if !s.internal || s.card {
                continue;
            }
            let op = match s.state {
                State::Ready => Operation::Insert,
                State::Unknown | State::Stored => Operation::Verify,
                _ => continue,
            };
            let b = slot(data, at % SLOTS);
            if b[24] != 1 || b[..24] != dir.instance {
                continue;
            }
            let raw = atomfast_core::raw::decode(b).map_err(|_| Failure::Mismatch)?;
            let meta = raw.meta;
            if meta.stream != 1
                || !(meta.version == 1 || (meta.version == 2 && self.pass_source.is_some()))
            {
                continue;
            }
            if live {
                // A reused slot does not inherit its former priority.
                if meta.registration_order != after {
                    continue;
                }
            } else if self
                .priority
                .boundary
                .is_some_and(|cut| meta.registration_order > cut)
            {
                continue;
            }
            let clock = (meta.version == 2).then_some(meta.dictionary_index);
            let (idx, dict) = if let Some(c) = clock {
                let e = store.active_clock(c, w.page)?;
                (
                    e.derived_source(&raw).ok_or(Failure::Mismatch)?,
                    Some(e.binding.dictionary_revision),
                )
            } else {
                (meta.dictionary_index, None)
            };
            let op = if clock.is_some() && op == Operation::Insert {
                Operation::CorrectTime
            } else {
                op
            };
            let source = match cached {
                Some((id, v)) if id == idx => v,
                _ => {
                    let v = store.source(idx, w.page)?;
                    cached = Some((idx, v));
                    v
                }
            };
            let ready = confirmed(source);
            // Never put two versions of one sequence in the same claim.
            let duplicate = self.positions.iter().any(|v| v.seq == meta.seq);
            if !ready || (clock.is_some() && clock != self.approved_clock) || duplicate {
                // Flush any preceding rows first. Leave this position in
                // the frozen pass until its own configuration is verified.
                if self.pass_source.is_some_and(|first| {
                    first.device == source.device
                        && first.source_id == source.source_id
                        && first.source_revision == source.source_revision
                }) {
                    if live {
                        after = before;
                    } else {
                        cursor = at;
                        left += 1;
                    }
                    if self.records.is_empty() {
                        self.needed = Some((idx, source, if ready { clock } else { None }));
                    }
                    break;
                }
                continue;
            }
            let dictionary = dict.unwrap_or(source.dictionary_revision);
            let item = Raw::local(b, dictionary, source.source_revision, op)
                .filter(Raw::valid_row)
                .ok_or(Failure::Mismatch)?;
            // Check each source bucket before publishing any claim.
            let earlier = self
                .records
                .iter()
                .zip(&prior)
                .filter(|(r, state)| r.slot / SLOTS == page && **state == s.state)
                .count();
            if earlier >= usize::from(dir.index.pages[page].raw[bucket(s.state)]) {
                return Err(Failure::Mismatch);
            }
            prior[self.records.len()] = s.state;
            self.records.push(Row {
                slot: at,
                original: *b,
                dictionary,
            });
            self.positions.push(item.position);
            picked += usize::from(live);
            if self.records.len() == limit {
                break;
            }
        }
        let n = self.records.len();
        if n == 0 {
            self.cursor = cursor;
            self.priority.after = after;
            self.refresh(dir);
            if self.pass.is_some() {
                self.pass = Some((total, left));
            }
            return Ok(0);
        }
        let size = HEADER + n * batch::WIDTH;
        capacity(&mut self.wire, size)?;
        self.wire.resize(size, 0);
        {
            let mut rows = Vec::new();
            capacity(&mut rows, n)?;
            for (r, pos) in self.records.iter().zip(&self.positions) {
                rows.push(
                    Raw::local(
                        &r.original,
                        r.dictionary,
                        pos.source_revision,
                        pos.operation,
                    )
                    .ok_or(Failure::Mismatch)?,
                );
            }
            if batch::encode(&a, &rows, &mut self.wire) != Some(size) {
                return Err(Failure::Mismatch);
            }
        }
        {
            let held = self.holds()?;
            let b = Batch {
                attempt: &a,
                binding: dir.binding,
                positions: &self.positions,
                held: &held,
            };
            store.batch_step(
                dir.generation,
                &b,
                Action::Claim,
                Some(&a),
                || active() == Some(a),
                scratch(&mut w),
            )?;
        }
        dir.generation = store.generation();
        // Update both levels only after the durable transition to Sending.
        for (r, state) in self.records.iter().zip(&prior) {
            let counters = &mut dir.index.pages[r.slot / SLOTS].raw;
            counters[bucket(*state)] -= 1;
            counters[bucket(State::Sending)] += 1;
            dir.index.raw[bucket(*state)] -= 1;
            dir.index.raw[bucket(State::Sending)] += 1;
        }
        self.active = Some(a);
        self.issued = false;
        self.cursor = cursor;
        self.priority.after = after;
        self.refresh(dir);
        if self.pass.is_some() {
            self.pass = Some((total, left));
        }
        Ok(n)
    }

    /// Sample the authenticated connection again at handoff. A lost
    /// connection burns this handoff even if the old session later returns.
    pub fn take_request(&mut self, active: Option<&Attempt>) -> Option<&[u8]> {
        let a = self.active.as_ref()?;
        if self.issued {
            return None;
        }
        self.issued = true;
        if active != Some(a) {
            self.wire.clear();
            return None;
        }
        Some(&self.wire)
    }

    /// Only a complete transport-validated body may enter this method.
    /// On loss of connection use None. No late answer is applied on revoke.
    pub fn finish<F: Flash>(
        &mut self,
        dir: &mut Directory<'_>,
        store: &mut Store<'_, F>,
        reply: Option<&[u8]>,
        mut active: impl FnMut() -> Option<Attempt>,
        mut w: Scratch<'_>,
    ) -> Result<(), Failure<F::Error>> {
        let a = self.active.ok_or(Failure::Mismatch)?;
        if !dir.valid(store) || dir.next != PAGES || !dir.binding.accepts(&a) {
            return Err(Failure::Mismatch);
        }
        {
            let held = self.holds()?;
            let b = Batch {
                attempt: &a,
                binding: dir.binding,
                positions: &self.positions,
                held: &held,
            };
            let usable = reply.filter(|bytes| {
                self.issued
                    && !self.wire.is_empty()
                    && active() == Some(a)
                    && crate::delivery::match_reply(Some(&a), &a, &self.positions, bytes).is_ok()
            });
            let mut applied = false;
            if let Some(body) = usable {
                for action in [Action::Reply(body), Action::Apply] {
                    let mut revoked = false;
                    let result = store.batch_step(
                        dir.generation,
                        &b,
                        action,
                        Some(&a),
                        || {
                            revoked = active() != Some(a);
                            !revoked
                        },
                        scratch(&mut w),
                    );
                    if revoked {
                        break;
                    }
                    let prog = result?;
                    dir.generation = store.generation();
                    applied = prog.phase == 3;
                }
            }
            if !applied {
                let prog = store.batch_step(
                    dir.generation,
                    &b,
                    Action::Abandon,
                    None,
                    || true,
                    scratch(&mut w),
                )?;
                dir.generation = store.generation();
                if prog.phase != 3 {
                    return Err(Failure::Mismatch);
                }
            }
            // Re-read all touched pages before releasing. The index must
            // include newly witnessed slots and any intervening appends.
            let mut prev = None;
            let [statuses, data] = &mut *w.pair;
            for r in &self.records {
                let id = r.slot / SLOTS;
                if prev != Some(id) {
                    store.placement_group(
                        dir.binding,
                        id / status::GROUP,
                        w.descriptor,
                        statuses,
                    )?;
                    dir.index
                        .replace(id as u16, rows(store, id, statuses, data)?)?;
                    prev = Some(id);
                }
                let s = status::placement_status(statuses, id, r.slot % SLOTS)
                    .ok_or(Failure::Mismatch)?;
                if !s.internal
                    || s.card
                    || s.state == State::Sending
                    || slot(data, r.slot % SLOTS) != &r.original
                {
                    return Err(Failure::Mismatch);
                }
            }
            store.release_batch(dir.generation, &b, scratch(&mut w), |_| true)?;
        }
        dir.generation = store.generation();
        self.previous = self.active.take();
        self.wire.clear();
        Ok(())
    }
}
