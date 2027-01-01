//! First publication of a local environmental reading (08 §§24, 52).
use super::*;
use crate::{afm_store::Edit, poll::record, registration::Boot};
use atomfast_core::{afm::Change, raw::Timestamp};

impl Directory<'_> {
    /// The owner supplies the sensor snapshot at acquisition. Match it to
    /// the published dictionary. This path handles uncorrected, undated samples.
    /// No new dictionary object is allocated here. Resolve the same dependencies
    /// and call record::decode in the cold-open check before resuming acquisition.
    ///
    /// A storage error can follow publication. Remount, reconcile the original
    /// key and bytes and complete copy-back before issuing another registration.
    pub fn append_environment<'s, 'a: 's, F: Flash>(
        &mut self,
        store: &mut Store<'_, F>,
        boot: &Boot,
        body: &Slot,
        targets: [u32; 3],
        resolve: impl FnOnce(&Descriptor, &Slot) -> Option<record::Context<'s, 'a>>,
        d: &mut Descriptor,
        map: &mut Page,
        p: &mut Page,
    ) -> Result<Choice, Failure<F::Error>> {
        let r = self.reserve(store, Stream::Environment, targets, d, map, p)?;
        let ctx = resolve(d, body).ok_or(StorageError::Dependencies)?;
        let binding = store.resolve_environment(ctx.dictionary_index, d, p)?;
        if ctx.binding != binding.binding
            || ctx.revision != binding.revision
            || ctx.source != binding.source
            || ctx.channels != binding.channels
            || ctx.config_revision != binding.config_revision
            || ctx.corrections.is_some()
            || ctx.correction_revision != 0
            || ctx.source.instance != self.instance
            || ctx.read_us == 0
            || ctx.boot != boot.number()
            || !matches!(ctx.timestamp, Timestamp::Unknown)
            || record::decode(body, &ctx).is_err()
        {
            return Err(StorageError::Dependencies.into());
        }
        // Only the selected local victim may be replaced. Never skip
        // the selected victim or erase a row whose obligations cannot be closed.
        if let Some(old) = r.displaced() {
            if !matches!(old[24], 1 | 3) || old[..24] != self.instance || r.expected.card {
                return Err(StorageError::Dependencies.into());
            }
        }
        let register = |scratch: &mut Descriptor| {
            boot.register_environment(scratch, ctx.source.stream)
                == Some((ctx.seq, ctx.registration_order))
        };
        // Check the next numbers before any writes. Status preparation reloads
        // the active descriptor, so repeat the transition on the actual shadow.
        if !register(d) {
            return Err(Failure::Mismatch);
        }
        let c = r.choice;
        let patch = Patch {
            slot: usize::from(c.page) * SLOTS + c.index,
            expected: r.expected,
            next: Status {
                state: State::Ready,
                internal: true,
                card: false,
                correction: matches!(ctx.timestamp, Timestamp::Unknown),
            },
        };
        if let Some(v) = &r.interruption {
            v.prepare(store, self.binding, patch, d, p)?;
        } else {
            store.prepare_status(self.generation, self.binding, &[patch], d, p)?;
        }
        if !register(d) {
            return Err(Failure::Mismatch);
        }
        let change = if let Some(old) = r.displaced() {
            if let Some(v) = &r.interruption {
                store.stage_interrupted(old, r.expected, d, p, v.number(), c.reason)?;
            } else {
                store.stage_loss(old, r.expected, d, p, c.reason)?;
            }
            store.read_page(c.page, p)?;
            if slot(p, c.index) != old {
                return Err(Failure::Mismatch);
            }
            Change::Replace
        } else {
            Change::Insert
        };
        let edit = Edit {
            page: c.page,
            index: c.index,
            change,
            slot: body,
        };
        store.commit_raw(
            self.generation,
            &[edit],
            d,
            |candidate| {
                self.binding.matches(candidate)
                    && crate::registration::last(candidate, self.instance, ctx.source.stream)
                        == Some(ctx.seq)
                    && crate::registration::read(candidate, self.instance).is_some_and(|head| {
                        (head.boot, head.order) == (ctx.boot, ctx.registration_order)
                    })
            },
            p,
            None,
            r.interruption.as_ref(),
        )?;
        for step in 1..=2 {
            if step == 2 {
                store.restore(p)?;
            }
            if store.generation() != self.generation + step
                || !store.single_change(c.page)
                || store.active_descriptor(p)? != d
            {
                return Err(Failure::Mismatch);
            }
            store.read_page(c.page, p)?;
            if p[48..56] != (self.generation + 1).to_le_bytes() || slot(p, c.index) != body {
                return Err(Failure::Mismatch);
            }
        }
        self.install_registration(&r, Stream::Environment, ctx.registration_order)?;
        self.generation = store.generation();
        Ok(c)
    }
}
