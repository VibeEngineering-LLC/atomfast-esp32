//! Recover local original and time-corrected raw rows from the local journal without a live session.
use super::*;
use atomfast_core::{batch::Raw, raw};

impl<'a> Held<'a> {
    pub fn local_raw(slot: usize, original: &'a Slot, source_revision: u64) -> Option<Self> {
        let m = raw::decode(original).ok()?.meta;
        if slot >= status::SLOTS
            || m.stream != 1
            || m.seq == 0
            || !matches!(m.version, 1 | 2)
            || m.dictionary_index == 0
            || source_revision == 0
            || matches!(m.timestamp, raw::Timestamp::Derived(_)) != (m.version == 2)
        {
            return None;
        }
        // The append-only dictionary entry fixes both revisions. Version 1
        // always denotes the original insert, even during reconciliation.
        let reference = (u64::from(m.dictionary_index) << 32) | (slot as u64 + 1);
        let (checksum, digest) = Raw::fingerprint(original[32..160].try_into().ok()?);
        Some(Self {
            slot,
            original,
            source_revision,
            reference,
            checksum,
            digest,
        })
    }
}

fn internal_only(s: Status) -> bool {
    s.internal && !s.card
}

pub struct BootBuffers<'a> {
    pub pair: &'a mut Pair,
    pub patches: &'a mut [Patch; MAX_ROWS],
}

impl<F: Flash> Store<'_, F> {
    pub(super) fn local_position(
        &mut self,
        h: &Held<'_>,
        op: Operation,
        p: &mut Page,
    ) -> Result<Position, Error<F::Error>> {
        if h.original[..24] != self.instance() {
            return Err(Error::Conflict);
        }
        let index = (h.reference >> 32) as u32;
        let (source, dictionary) = if h.original[36..40] == 2u32.to_le_bytes() {
            let evidence = self.active_clock(index, p)?;
            (
                self.source(evidence.source_index, p)?,
                evidence.binding.dictionary_revision,
            )
        } else {
            let s = self.source(index, p)?;
            (s, s.dictionary_revision)
        };
        let item = Raw::local(h.original, dictionary, source.source_revision, op)
            .filter(|v| v.body_valid())
            .ok_or(Error::Dependencies)?;
        self.verify_source(h.original, h.source_revision, p)?;
        Ok(item.position)
    }
    pub(super) fn claim_local(
        &mut self,
        b: &Batch<'_>,
        patches: &mut [Patch; MAX_ROWS],
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        let changes = &mut patches[..b.held.len()];
        for ((h, pos), change) in b.held.iter().zip(b.positions).zip(changes.iter_mut()) {
            let canonical = Held::local_raw(h.slot, h.original, h.source_revision)
                .ok_or(Error::Dependencies)?;
            if h.reference != canonical.reference
                || h.digest != canonical.digest
                || h.checksum != canonical.checksum
                || self.local_position(&canonical, pos.operation, p)? != *pos
            {
                return Err(Error::Conflict);
            }
            self.check_original(h, p)?;
            let old = self.status(b.binding, h.slot, true, d, p)?;
            if !internal_only(old)
                || !matches!(
                    (old.state, pos.operation),
                    (State::Ready, Operation::Insert | Operation::CorrectTime)
                        | (State::Unknown | State::Stored, Operation::Verify)
                )
            {
                return Err(Error::Conflict);
            }
            *change = Patch {
                slot: h.slot,
                expected: old,
                next: Status {
                    state: State::Sending,
                    ..old
                },
            };
        }
        changes.sort_unstable_by_key(|q| q.slot);
        self.prepare_status(self.generation(), b.binding, changes, d, p)
    }

    /// Only at cold start. Publish each release together with its remaining
    /// debts. A cut leaves either the link or all replacement statuses.
    pub fn recover_local_batches(
        &mut self,
        binding: Binding,
        work: Scratch<'_>,
    ) -> Result<usize, Error<F::Error>> {
        self.recover_counted(binding, work).map(|v| v.0)
    }
    pub(crate) fn recover_counted(
        &mut self,
        binding: Binding,
        work: Scratch<'_>,
    ) -> Result<(usize, usize), Error<F::Error>> {
        let mut reset = 0;
        let Scratch {
            pair,
            descriptor: d,
            page: p,
            patches,
        } = work;
        if self.live_batches.iter().any(Option::is_some) {
            return Err(Error::Conflict);
        }
        let mut count = 0;
        for worker in 0..2 {
            self.status_root(binding, d, p)?;
            let k = offset(worker);
            if d[k..k + 24] == [0; 24] {
                continue;
            }
            if self.staged() {
                return Err(Error::Conflict);
            }
            let changed = self.inspect_batch(binding, worker, pair, d, p, patches, false)?;
            if changed != 0 {
                let changes = &mut patches[..changed];
                changes.sort_unstable_by_key(|q| q.slot);
                self.prepare_status(self.generation(), binding, changes, d, p)?;
            }
            d[k..k + 24].fill(0);
            self.publish_status(d, p)?;
            count += 1;
            reset += changed;
        }
        Ok((count, reset))
    }

    /// Read-only part of recovery. Inventory also rejects abandoned loss
    /// snapshots whose original can no longer be compared.
    pub(crate) fn inspect_batch(
        &mut self,
        binding: Binding,
        worker: u8,
        pair: &mut Pair,
        d: &mut Descriptor,
        p: &mut Page,
        patches: &mut [Patch; MAX_ROWS],
        inventory: bool,
    ) -> Result<usize, Error<F::Error>> {
        for (part, dst) in pair.iter_mut().enumerate() {
            read_part(self.media, d, worker, part, self.root.generation, p)?;
            dst.copy_from_slice(p);
        }
        let head = &pair[0][64..256];
        let n = head[120] as usize;
        let a = Attempt {
            target: binding.target,
            database_generation: binding.database_generation,
            binding_revision: binding.revision,
            session: head[24..48].try_into().unwrap(),
            grant: head[48..72].try_into().unwrap(),
            attempt: head[72..96].try_into().unwrap(),
            batch_generation: wide(&head[112..]),
            worker,
        };
        if inventory
            && (a.grant == [0; 24]
                || a.session == [0; 24]
                || a.attempt == [0; 24]
                || a.database_generation == 0
                || a.batch_generation == 0)
        {
            return Err(Error::Dependencies);
        }
        let header = a.response_header(n).ok_or(Error::Dependencies)?;
        let prog = pair_progress(pair, &header, n, worker)?;
        if matches!(row(pair, 0)[64], 7 | 8 | 10 | 15..=17) {
            // The installation and append-only catalog remain a complete
            // independent basis for rechecking every part on this boot.
            if !self.abandoned_loss(pair, d, p)? {
                self.check_manifest_pair(binding, &a, pair, d, p, None)?;
            } else if inventory {
                return Err(Error::Dependencies);
            }
            return Ok(0);
        }
        let mut changed = 0;
        for i in 0..n {
            let mut r = [0; ROW];
            r.copy_from_slice(row(pair, i));
            if (0..i).any(|j| {
                let prev = row(pair, j);
                prev[..36] == r[..36] || prev[44..48] == r[44..48]
            }) {
                return Err(Error::Conflict);
            }
            let slot = (wide(&r[44..]) as u32)
                .checked_sub(1)
                .ok_or(Error::Dependencies)? as usize;
            if slot >= status::SLOTS {
                return Err(Error::Dependencies);
            }
            self.read_page((slot / 21) as u16, p)?;
            let start = 64 + 192 * (slot % 21);
            let original: Slot = p[start..start + 192].try_into().unwrap();
            let h = Held::local_raw(slot, &original, wide(&r[52..])).ok_or(Error::Dependencies)?;
            let op = match r[40] {
                1 => Operation::Insert,
                2 => Operation::CorrectTime,
                3 => Operation::Verify,
                _ => return Err(Error::Dependencies),
            };
            let pos = self.local_position(&h, op, p)?;
            compare_row(&r, &h, &pos, prog, i)?;
            let old = self.status(binding, slot, true, d, p)?;
            if !internal_only(old) || old.state as u8 != r[41] {
                return Err(Error::Conflict);
            }
            if prog.applied & (1 << i) == 0 {
                patches[changed] = Patch {
                    slot,
                    expected: old,
                    next: Status {
                        state: State::Unknown,
                        ..old
                    },
                };
                changed += 1;
            }
        }
        Ok(changed)
    }
}
