//! AFM1 handoff for an accepted BLE reading. The allocation owner supplies
//! persistent identities, the prior generation and a verified dependency
//! image. Keep the same prepared operation across I/O failure and remount.
//! Neither a queue overflow nor a timer constitutes a sample.
use crate::{
    afm_store::{self, Descriptor, Edit, Store},
    media::Flash,
    radio_task::{Driver, Pending, Record, Task},
};
use atomfast_core::{
    afm::{Change, Page, Slot, SLOTS},
    ledger::{Arrival, Reading},
    raw::{self, Metadata, RawSlot, SLOT_SIZE},
};

#[derive(Debug, PartialEq, Eq)]
pub enum Error<E> {
    Store(afm_store::Error<E>),
    Encoding(raw::Error),
    NotReading,
    Identity,
    Location,
    Dependencies,
    Conflict,
}
impl<E> From<afm_store::Error<E>> for Error<E> {
    fn from(e: afm_store::Error<E>) -> Self {
        Self::Store(e)
    }
}
#[derive(Debug, PartialEq, Eq)]
pub enum Receipt {
    Written,
    Recovered,
}

pub struct Plan<'a> {
    pub generation: u64,
    pub page: u16,
    pub index: usize,
    /// Exact displaced image. None permits insertion into an empty slot only.
    pub displaced: Option<&'a Slot>,
    pub meta: Metadata,
    pub descriptor: &'a Descriptor,
}

pub struct Prepared<'a> {
    pending: Pending,
    plan: Plan<'a>,
    slot: Slot,
    pub(crate) interruption: Option<&'a crate::afm_store::batch::Interruption>,
    pub(crate) link: Option<[u8; 6]>,
}

impl<'a> Prepared<'a> {
    /// The proof must bind the actual source and persistent session, validate
    /// allocation, dictionary, status, eviction and any simultaneous gap.
    /// A new boot must recover by the persistent key, never by ticket alone.
    pub fn prepare<D: Driver>(
        task: &Task<D>,
        plan: Plan<'a>,
        verify: impl FnOnce(&Plan<'_>, &Reading, Option<&Reading>) -> bool,
    ) -> Result<Self, Error<core::convert::Infallible>> {
        let pending = task.pending().ok_or(Error::NotReading)?;
        let Record::Update(update) = pending.record else {
            return Err(Error::NotReading);
        };
        let Arrival::Reading(reading, interval) = update.arrival else {
            return Err(Error::NotReading);
        };
        if pending.session != reading.session
            || plan.meta.version != 1
            || interval.is_some_and(|v| v.elapsed_us != plan.meta.interval_us)
        {
            return Err(Error::Identity);
        }
        if plan.index >= SLOTS
            || plan.page >= 4665
            || plan.generation == 0
            || plan.generation.checked_add(2).is_none()
        {
            return Err(Error::Location);
        }
        let slot = RawSlot::from_reading(plan.meta, &reading)
            .encode(&reading)
            .map_err(Error::Encoding)?;
        if !verify(&plan, &reading, update.gap_after.as_ref()) {
            return Err(Error::Dependencies);
        }
        Ok(Self {
            pending,
            plan,
            slot,
            link: None,
            interruption: None,
        })
    }

    fn matches(&self, buf: &Page, expected: &Slot) -> bool {
        let offset = 64 + self.plan.index * SLOT_SIZE;
        buf[offset..offset + SLOT_SIZE] == expected[..]
    }

    /// Recheck durable dependencies before publishing or recovering. The
    /// sole writer cannot start another transaction until this one resolves.
    pub fn persist<D: Driver, F: Flash>(
        &self,
        task: &mut Task<D>,
        store: &mut Store<'_, F>,
        buf: &mut Page,
        verify: impl FnOnce(&Descriptor) -> bool,
    ) -> Result<Receipt, Error<F::Error>> {
        self.persist_observed(
            task,
            store,
            buf,
            verify,
            None,
            crate::placement::Reason::Free,
            0,
        )
    }

    pub(crate) fn persist_observed<D: Driver, F: Flash>(
        &self,
        task: &mut Task<D>,
        store: &mut Store<'_, F>,
        buf: &mut Page,
        verify: impl FnOnce(&Descriptor) -> bool,
        scratch: Option<&mut Page>,
        reason: crate::placement::Reason,
        status: u32,
    ) -> Result<Receipt, Error<F::Error>> {
        let outcome = self.persist_inner(task, store, buf, verify, (scratch, reason, status));
        #[cfg(feature = "f1")]
        {
            let (code, key) = match &outcome {
                Ok(_) => (0, Some(self.plan.meta)),
                Err(Error::Store(e))
                    if !store.uncertain()
                        && store.generation() == self.plan.generation
                        && !matches!(e, afm_store::Error::Reload | afm_store::Error::Uncertain) =>
                {
                    (13, None)
                }
                Err(_) => (14, None),
            };
            crate::f1_observer::live::finish(
                self.pending.observed,
                crate::f1_observer::records::time(self.pending.at_us),
                store.generation(),
                code,
                key,
            );
        }
        outcome
    }

    #[inline]
    fn persist_inner<D: Driver, F: Flash>(
        &self,
        task: &mut Task<D>,
        store: &mut Store<'_, F>,
        buf: &mut Page,
        verify: impl FnOnce(&Descriptor) -> bool,
        _context: (Option<&mut Page>, crate::placement::Reason, u32),
    ) -> Result<Receipt, Error<F::Error>> {
        let p = &self.plan;
        if task.pending() != Some(self.pending) || store.instance() != p.meta.instance {
            return Err(Error::Identity);
        }
        if store.uncertain() {
            return Err(afm_store::Error::Uncertain.into());
        }
        let delta = store
            .generation()
            .checked_sub(p.generation)
            .ok_or(Error::Conflict)?;
        if delta > 2 || store.staged() != (delta == 1) {
            return Err(Error::Conflict);
        }
        if !verify(p.descriptor) {
            return Err(Error::Dependencies);
        }
        if delta == 0 {
            let change = if let Some(old) = p.displaced {
                store.read_page(p.page, buf)?;
                if !self.matches(buf, old) || old == &self.slot {
                    return Err(Error::Conflict);
                }
                Change::Replace
            } else {
                Change::Insert
            };
            let edit = Edit {
                page: p.page,
                index: p.index,
                change,
                slot: &self.slot,
            };
            store.commit_raw(
                p.generation,
                &[edit],
                p.descriptor,
                |d| d == p.descriptor,
                buf,
                self.link,
                self.interruption,
            )?;
        }
        // A different writer's generation or a matching key with changed
        // bytes is never an acknowledgment of this operation.
        if !store.single_change(p.page) || store.active_descriptor(buf)? != p.descriptor {
            return Err(Error::Conflict);
        }
        store.read_page(p.page, buf)?;
        if buf[48..56] != (p.generation + 1).to_le_bytes() || !self.matches(buf, &self.slot) {
            return Err(Error::Conflict);
        }
        #[cfg(feature = "f1")]
        let observed = if self.link.is_none() && self.interruption.is_none() {
            crate::f1_observer::records::raw(store, p, self.pending, &self.slot, buf, _context)
        } else {
            None
        };
        store.restore(buf)?;
        if store.generation() != p.generation + 2 || store.active_descriptor(buf)? != p.descriptor {
            return Err(Error::Conflict);
        }
        #[cfg(feature = "f1")]
        let restored = observed.map(|old| (old, crate::f1_observer::records::Root::checked(buf)));
        store.read_page(p.page, buf)?;
        if !self.matches(buf, &self.slot) || !task.acknowledge(self.pending.ticket) {
            return Err(Error::Conflict);
        }
        #[cfg(feature = "f1")]
        if let Some((old, new)) = restored {
            crate::f1_observer::records::copy_back(old, new, buf, self.pending.at_us)
        } else if self.pending.observed != 0 {
            crate::f1_observer::live::lost(crate::f1_observer::records::time(self.pending.at_us))
        }
        Ok(if delta == 0 {
            Receipt::Written
        } else {
            Receipt::Recovered
        })
    }
}
