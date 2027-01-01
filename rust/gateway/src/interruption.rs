//! Single-writer interruption of a live local raw claim. Only phase zero
//! is exposed between owner turns. Recovery handles interrupted reply steps.
use super::*;

pub(crate) struct Interruption {
    worker: u8,
    generation: u64,
    number: u64,
    victim: usize,
    slots: [u32; MAX_ROWS],
    count: usize,
}
impl Interruption {
    pub(crate) fn number(&self) -> u64 {
        self.number
    }
    pub(crate) fn others(&self) -> impl Iterator<Item = usize> + '_ {
        self.slots[..self.count]
            .iter()
            .map(|&v| v as usize)
            .filter(|&v| v != self.victim)
    }
    pub(in crate::afm_store) fn permits(
        &self,
        active: &Descriptor,
        d: &Descriptor,
        edits: &[super::super::Edit],
        generation: u64,
    ) -> bool {
        let k = offset(self.worker);
        generation == self.generation
            && edits.len() == 1
            && edits[0].change == atomfast_core::afm::Change::Replace
            && edits[0].page as usize * 21 + edits[0].index == self.victim
            && active[status::SIZE..k] == d[status::SIZE..k]
            && active[k + 24..END] == d[k + 24..END]
            && wide(&active[k + 8..]) == self.number
            && d[k..k + 24] == [0; 24]
    }
    pub(in crate::afm_store) fn retire<F: Flash>(&self, store: &mut Store<'_, F>) {
        store.live_batches[self.worker as usize] = None;
    }
    pub(crate) fn prepare<F: Flash>(
        &self,
        store: &mut Store<'_, F>,
        binding: Binding,
        patch: Patch,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        if patch.slot != self.victim
            || self.generation != store.generation()
            || !store.claim_live(self.worker, self.number)
        {
            return Err(Error::Conflict);
        }
        let mut changes: [Patch; MAX_ROWS] = core::array::from_fn(|_| Patch {
            slot: 0,
            expected: Status::EMPTY,
            next: Status::EMPTY,
        });
        let mut group = None;
        for (i, &slot) in self.slots[..self.count].iter().enumerate() {
            let slot = slot as usize;
            if group != Some(slot / status::WORDS) {
                store.placement_group(binding, slot / status::WORDS, d, p)?;
                group = Some(slot / status::WORDS);
            }
            let old = status::placement_status(p, slot / 21, slot % 21).ok_or(Error::Conflict)?;
            if old.state != State::Sending
                || !old.internal
                || old.card
                || (slot == patch.slot && old != patch.expected)
            {
                return Err(Error::Conflict);
            }
            changes[i] = Patch {
                slot,
                expected: old,
                next: if slot == patch.slot {
                    patch.next
                } else {
                    Status {
                        state: State::Unknown,
                        ..old
                    }
                },
            };
        }
        store.prepare_status(self.generation, binding, &changes[..self.count], d, p)?;
        let k = offset(self.worker);
        d[k..k + 24].fill(0);
        Ok(())
    }
}
impl<F: Flash> Store<'_, F> {
    pub(crate) fn claim_live(&self, worker: u8, number: u64) -> bool {
        self.live_batches.get(worker as usize) == Some(&Some(number))
    }
    pub(crate) fn interruption(
        &mut self,
        binding: Binding,
        victim: usize,
        body: &Slot,
        d: &mut Descriptor,
        p: &mut Page,
        buf: &mut Page,
    ) -> Result<Interruption, Error<F::Error>> {
        self.status_root(binding, d, p)?;
        for worker in 0..2 {
            let k = offset(worker);
            if d[k..k + 24] == [0; 24] {
                continue;
            }
            let mut slots = [0u32; MAX_ROWS];
            let mut found = false;
            let mut first = [0; 192];
            let mut count = 0;
            let number = wide(&d[k + 8..]);
            for part in 0..2 {
                read_part(self.media, d, worker, part, self.generation(), p)?;
                if part == 0 {
                    first.copy_from_slice(&p[64..256]);
                    count = first[120] as usize;
                    if !(1..=MAX_ROWS).contains(&count) {
                        return Err(Error::Dependencies);
                    }
                    if matches!(p[START + 64], 7 | 8 | 10 | 15..=17) {
                        break;
                    }
                }
                first[122] = part as u8;
                if p[64..256] != first
                    || first[120..128] != [count as u8, 0, part as u8, 0, 1, worker, 0, count as u8]
                    || first[128..144] != [0; 16]
                    || first[144] != 2
                    || first[145..] != [0; 47]
                {
                    return Err(Error::Dependencies);
                }
                for i in part * 32..count.min(part * 32 + 32) {
                    let start = START + (i % 32) * ROW;
                    let r = &p[start..start + ROW];
                    let slot = (wide(&r[44..]) as u32)
                        .checked_sub(1)
                        .ok_or(Error::Dependencies)?;
                    if slot as usize >= status::SLOTS
                        || r[41] != State::Sending as u8
                        || r[42] != 0
                        || r[64] != 1
                    {
                        return Err(Error::Conflict);
                    }
                    slots[i] = slot;
                    if slot as usize == victim {
                        let h =
                            Held::local_raw(victim, body, wide(&r[52..])).ok_or(Error::Conflict)?;
                        let op = match r[40] {
                            1 => Operation::Insert,
                            2 => Operation::CorrectTime,
                            3 => Operation::Verify,
                            _ => return Err(Error::Conflict),
                        };
                        let pos = self.local_position(&h, op, buf)?;
                        compare_row(r, &h, &pos, progress(p), i)?;
                        found = true;
                    }
                }
            }
            if !found {
                continue;
            }
            let volume = crate::volume::Volume::load(self.media, p)?;
            if volume.instance != self.instance() || volume.effective(d) != Some(binding) {
                return Err(Error::Conflict);
            }
            slots[..count].sort_unstable();
            if slots[..count].windows(2).any(|s| s[0] == s[1])
                || !self.claim_live(worker, number)
                || first[..24] != binding.target
                || wide(&first[96..]) != binding.database_generation
                || wide(&first[104..]) != binding.revision
                || wide(&first[112..]) != number
                || atomfast_core::loss::attempt_number(
                    volume.accounting_area.unwrap_or(volume.instance),
                    first[72..96].try_into().unwrap(),
                ) != Some(number)
            {
                return Err(Error::Conflict);
            }
            return Ok(Interruption {
                worker,
                generation: self.generation(),
                number,
                victim,
                slots,
                count,
            });
        }
        Err(Error::Conflict)
    }
}
