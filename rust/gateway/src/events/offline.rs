//! No card and no DB connection. Evidence is immutable for one serialized
//! transaction. The address of the victim is always derived from the journal.
use super::*;

#[derive(Clone, Copy)]
pub struct Witness<'a> {
    pub instance: [u8; 24],
    pub target: [u8; 24],
    pub database_generation: u64,
    pub revision: u64,
    pub acknowledged: &'a Slot,
    pub restored: Option<&'a Slot>,
}
pub struct Independent<'a> {
    pub instance: [u8; 24],
    pub generation: u64,
    pub before: &'a Slot,
    pub after: &'a Slot,
    pub closure_checked: bool,
}
pub struct Evidence<'a> {
    pub acknowledgements: &'a [Witness<'a>],
    pub copy: Option<Independent<'a>>,
}
#[derive(Clone, Copy)]
pub(super) struct Choice {
    pub at: usize,
    pub seq: u64,
    pub confirmed: bool,
    pub charge: bool,
    rank: (bool, u64),
}
impl Choice {
    pub(super) fn oldest(at: usize, seq: u64) -> Self {
        Self {
            at,
            seq,
            confirmed: false,
            charge: true,
            rank: (true, 0),
        }
    }
}

impl<F: Flash> Store<'_, F> {
    /// Mixed fixture traces use at most two laps. Read all active sectors and
    /// reject holes, duplicates and stale cross-links before selecting a slot.
    pub(super) fn choose_offline(
        &mut self,
        prev: u64,
        d: &Descriptor,
        map: &Page,
        p: &mut Page,
        proof: &Evidence<'_>,
    ) -> Result<Choice, Error<F::Error>> {
        if !(CAPACITY as u64..2 * CAPACITY as u64).contains(&prev)
            || proof.acknowledgements.len() > CAPACITY
        {
            return Err(Error::InvalidEdit);
        }
        let head = registration::read(d, self.instance()).ok_or(Error::Dependencies)?;
        let mut seen = [0u8; (2 * CAPACITY).div_ceil(8)];
        let mut choice: Option<Choice> = None;
        self.event_read_page(map, DATA, p)?;
        self.event_read_page(map, DATA + 1, p)?;
        let mut matches = 0;
        let mut copied = false;
        for i in 0..DATA {
            self.event_read_page(map, i, p)?;
            for j in 0..21 {
                let s = body(p, j);
                let seq = get(s, 8);
                if seq == 0 || seq > prev || !valid_key(s, seq, head.boot, head.order) {
                    return Err(Error::Dependencies);
                }
                let bit = 1 << (seq % 8);
                let mark = &mut seen[seq as usize / 8];
                if *mark & bit != 0 {
                    return Err(Error::Dependencies);
                }
                *mark |= bit;
                let mut confirmed = false;
                let mut recovered = false;
                for w in proof.acknowledgements {
                    if get(w.acknowledged, 8) != seq {
                        continue;
                    }
                    if confirmed
                        || w.instance != self.instance()
                        || w.target == [0; 24]
                        || w.target != d[8..32]
                        || w.database_generation == 0
                        || w.revision != get(d, 40)
                        || w.acknowledged != s
                    {
                        return Err(Error::Conflict);
                    }
                    matches += 1;
                    confirmed = true;
                    recovered = w.database_generation == get(d, 32) && w.restored == Some(s);
                }
                let independent = proof.copy.as_ref().is_some_and(|x| {
                    x.instance == self.instance()
                        && x.generation != 0
                        && x.before == s
                        && x.after == s
                        && x.closure_checked
                });
                copied |= independent;
                let candidate = Choice {
                    at: i * 21 + j,
                    seq,
                    confirmed,
                    charge: !recovered && !independent,
                    rank: (!recovered, get(s, 16)),
                };
                if choice.is_none_or(|c| candidate.rank < c.rank) {
                    choice = Some(candidate)
                }
            }
        }
        if matches != proof.acknowledgements.len() || proof.copy.is_some() != copied {
            return Err(Error::Conflict);
        }
        choice.ok_or(Error::Dependencies)
    }

    #[cfg(feature = "f1-fixture")]
    pub fn fixture_append(
        &mut self,
        expected: u64,
        event: Event<'_>,
        d: &mut Descriptor,
        map: &mut Page,
        p: &mut Page,
        proof: &Evidence<'_>,
        verify: impl FnOnce(&Slot, u64) -> bool,
    ) -> Result<Slot, Error<F::Error>> {
        self.event_inner(
            expected,
            event,
            d,
            map,
            p,
            verify,
            |_| {},
            Some(proof),
            None,
        )
    }

    /// Read by the actual key after a non-FIFO fixture replacement.
    #[cfg(feature = "f1-fixture")]
    pub fn fixture_lookup(
        &mut self,
        seq: u64,
        d: &mut Descriptor,
        map: &mut Page,
        p: &mut Page,
    ) -> Result<Option<Slot>, Error<F::Error>> {
        d.copy_from_slice(self.active_descriptor(p)?);
        let last = self.event_map(d, map)?;
        let head = registration::read(d, self.instance()).ok_or(Error::Dependencies)?;
        let mut found = None;
        for i in 0..used(last).div_ceil(HALF) {
            self.event_read_page(map, DATA + i, p)?
        }
        for i in 0..used(last).div_ceil(21) {
            self.event_read_page(map, i, p)?;
            for j in 0..(used(last) - 21 * i).min(21) {
                let s = body(p, j);
                if get(s, 8) == seq {
                    if found.is_some() || !valid_key(s, seq, head.boot, head.order) {
                        return Err(Error::Dependencies);
                    }
                    found = Some(*s)
                }
            }
        }
        Ok(found)
    }
}
