//! Durable holds for the first local source and its immutable configurations.
use super::*;
use crate::{manifest::Profile, volume::Volume};
use atomfast_core::{
    batch::crc32c,
    exchange::HEADER,
    fragment::{self, Fragment, WIDTH},
};

fn record(r: &mut [u8], f: &Fragment, index: u32) {
    r.fill(0);
    let id = f.identity();
    r[..40].copy_from_slice(&id[..40]);
    r[40] = id[57];
    r[41] = State::Sending as u8;
    r[44..52].copy_from_slice(&u64::from(index).to_le_bytes());
    r[52..60].copy_from_slice(&id[40..48]);
    r[60..64].copy_from_slice(&crc32c(&f.encode()).to_le_bytes());
    r[64] = id[56];
    r[68..76].copy_from_slice(&id[48..56]);
    r[76..80].copy_from_slice(&(f.total() as u32).to_le_bytes());
    r[80..112].copy_from_slice(&f.digest());
}

impl<F: Flash> Store<'_, F> {
    /// Do not replace or settle the original while either lane owns a reference.
    pub(in crate::afm_store) fn ensure_no_loss_hold(
        &mut self,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        d.copy_from_slice(self.active_descriptor(p)?);
        for worker in 0..2 {
            let k = offset(worker);
            if d[k..k + 24] != [0; 24] {
                read_part(self.media, d, worker, 0, self.generation(), p)?;
                if matches!(p[START + 64], 15..=17) {
                    return Err(Error::Conflict);
                }
            }
        }
        Ok(())
    }

    // Eviction of an exact interval invalidates the snapshot. Only discard the
    // abandoned link, never apply the response or clear the remaining debt.
    pub(super) fn abandoned_loss(
        &mut self,
        pair: &Pair,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<bool, Error<F::Error>> {
        if !matches!(pair[0][START + 64], 15..=17) {
            return Ok(false);
        }
        let state = self.loss_debt(d, p)?;
        Ok(state.pinned == 0 && state.pending != 0)
    }
    pub(super) fn check_manifest_pair(
        &mut self,
        b: Binding,
        a: &Attempt,
        pair: &mut Pair,
        d: &mut Descriptor,
        p: &mut Page,
        wire: Option<&[u8]>,
    ) -> Result<(), Error<F::Error>> {
        let n = usize::from(pair[0][184]);
        let header = a.response_header(n).ok_or(Error::Dependencies)?;
        let progress = pair_progress(pair, &header, n, a.worker)?;
        if progress.phase > 1
            || pair[0][188] != 1
            || !b.accepts(a)
            || a.database_generation == 0
            || a.batch_generation == 0
            || a.grant == [0; 24]
            || a.session == [0; 24]
            || a.attempt == [0; 24]
        {
            return Err(Error::Dependencies);
        }
        if let Some(bytes) = wire {
            if bytes.len() != HEADER + n * WIDTH || fragment::request(a, bytes).is_none() {
                return Err(Error::Conflict);
            }
        }
        let first = row(pair, 0);
        let index = u32::try_from(wide(&first[44..])).map_err(|_| Error::Dependencies)?;
        let kind = first[64];
        let operation = match first[40] {
            1 => Operation::Insert,
            3 => Operation::Verify,
            _ => return Err(Error::Dependencies),
        };
        let volume = Volume::load(self.media, p)?;
        if volume.instance != self.instance()
            || volume.effective(self.active_descriptor(p)?) != Some(b)
        {
            return Err(Error::Dependencies);
        }
        if matches!(kind, 15..=17) {
            let area = volume.accounting_area.ok_or(Error::Dependencies)?;
            if (kind != 16 && n > 15)
                || atomfast_core::loss::attempt_number(area, a.attempt) != Some(a.batch_generation)
            {
                return Err(Error::Conflict);
            }
            if kind == 16 && n > 1 {
                // A full batch occupies both pages. Do not overwrite any held
                // reference during recovery, even when the network copy is gone.
                extern crate alloc;
                let mut bytes = alloc::vec::Vec::new();
                bytes
                    .try_reserve_exact(2944)
                    .map_err(|_| Error::Dependencies)?;
                bytes.resize(2944, 0u8);
                let buf: &mut [u8; 2944] = bytes.as_mut_slice().try_into().unwrap();
                let tx = self.held_delivery(buf, d, p)?;
                let checked =
                    tx.visit_details(self, index, operation, n, u16::MAX, d, p, |i, fragment| {
                        let id = index.checked_add(i as u32).ok_or(Error::Dependencies)?;
                        check_record(row(pair, i), i, progress, operation, id, fragment, wire)
                    })?;
                if checked != n {
                    return Err(Error::Dependencies);
                }
                return Ok(());
            }
            // At most 15 rows. Pair validation proved the second payload empty.
            // Borrow it as scratch and restore canonical padding on all exits.
            let [records, scratch] = pair;
            let buf: &mut [u8; 2944] = (&mut scratch[START..START + 2944]).try_into().unwrap();
            let checked = (|| {
                let object = self.held_loss(kind, index, buf, d, p)?;
                check_rows(
                    core::slice::from_ref(records),
                    n,
                    progress,
                    operation,
                    index,
                    object,
                    wire,
                )
            })();
            buf.fill(0);
            return checked;
        }
        let (first_index, first_raw) = self.first_raw_source(p)?;
        if kind == 7 && index != first_index {
            return Err(Error::Dependencies);
        }
        let profile = Profile {
            accounting_area: volume.accounting_area,
            instance: volume.instance,
            board: volume.board,
            first: first_raw,
        };
        let mut bytes = [0; 1024];
        let object = if kind == 7 && wide(&first[28..]) == 8 {
            profile.event_source(&mut bytes)
        } else if kind == 10 {
            let evidence = self.active_clock(index, p)?;
            profile.clock_object(self.source(evidence.source_index, p)?, evidence, &mut bytes)
        } else {
            profile.object(self.source(index, p)?, kind, &mut bytes)
        }
        .ok_or(Error::Dependencies)?;
        check_rows(pair, n, progress, operation, index, object, wire)
    }

    #[cfg(any(test, not(feature = "f1-local")))]
    pub(crate) fn claim_manifest(
        &mut self,
        b: Binding,
        a: &Attempt,
        index: u32,
        wire: &[u8],
        mut authorized: impl FnMut() -> bool,
        w: Scratch<'_>,
    ) -> Result<(), Error<F::Error>> {
        let Scratch {
            pair,
            page: p,
            descriptor: d,
            ..
        } = w;
        let body = fragment::request(a, wire).ok_or(Error::InvalidEdit)?;
        let n = body.len() / WIDTH;
        if !self.settled()
            || self.root.successor()?.generation != a.batch_generation
            || !authorized()
        {
            return Err(Error::Conflict);
        }
        self.status_root(b, d, p)?;
        let k = offset(a.worker);
        if d[k..k + 24] != [0; 24] || d[5] as usize != status::PAGES {
            return Err(Error::Conflict);
        }
        let other = a.worker ^ 1;
        let link = offset(other);
        if d[link..link + 24] != [0; 24] {
            read_part(self.media, d, other, 0, self.root.generation, p)?;
            // Only adjacent detail ranges on distinct grants of one
            // snapshot may coexist. Never overlap a context or summary.
            if matches!(body[44], 15..=17) && matches!(p[START + 64], 15..=17) {
                let prev = wide(&p[START + 44..]);
                if a.worker != 1
                    || body[44] != 16
                    || p[START + 64] != 16
                    || !(1..=44).contains(&p[184])
                    || n > 44
                    || prev.checked_add(u64::from(p[184])) != Some(u64::from(index))
                    || p[START + 40] != body[45]
                    || p[START..START + 24] != body[..24]
                    || p[START + 52..START + 60] != body[56..64]
                    || p[64 + 48..64 + 72] == a.grant
                {
                    return Err(Error::Conflict);
                }
            }
            // Never overlap a verification
            // and an insertion for the same immutable key.
            if p[START + 64] == body[44]
                && p[START..START + 24] == body[..24]
                && p[START + 28..START + 36] == body[48..56]
                && p[START + 52..START + 60] == body[56..64]
            {
                return Err(Error::Conflict);
            }
        }
        init_pair(
            pair,
            &a.response_header(n).ok_or(Error::InvalidEdit)?,
            n,
            a.worker,
        );
        for (i, chunk) in body.chunks_exact(WIDTH).enumerate() {
            record(
                row(pair, i),
                &Fragment::decode(chunk).ok_or(Error::InvalidEdit)?,
                if body[44] == 16 {
                    index.checked_add(i as u32).ok_or(Error::InvalidEdit)?
                } else {
                    index
                },
            )
        }
        self.check_manifest_pair(b, a, pair, d, p, Some(wire))?;
        self.stage_pair(a.worker, 0, d, pair)?;
        if !authorized() {
            return Err(Error::Dependencies);
        }
        self.publish_status(d, p)?;
        self.live_batches[a.worker as usize] = Some(a.batch_generation);
        Ok(())
    }

    #[cfg(any(test, not(feature = "f1-local")))]
    pub(crate) fn close_manifest(
        &mut self,
        b: Binding,
        a: &Attempt,
        wire: &[u8],
        reply: Option<&[u8]>,
        mut authorized: impl FnMut() -> bool,
        w: Scratch<'_>,
    ) -> Result<bool, Error<F::Error>> {
        let Scratch {
            pair,
            page: p,
            descriptor: d,
            ..
        } = w;
        let worker = a.worker;
        if !self.settled()
            || worker > 1
            || self.live_batches[worker as usize] != Some(a.batch_generation)
        {
            return Err(Error::Conflict);
        }
        self.status_root(b, d, p)?;
        let k = offset(worker);
        for (part, dst) in pair.iter_mut().enumerate() {
            read_part(self.media, d, worker, part, self.root.generation, p)?;
            dst.copy_from_slice(p);
        }
        if self.abandoned_loss(pair, d, p)? {
            pair_progress(
                pair,
                &a.response_header(pair[0][184] as usize)
                    .ok_or(Error::Dependencies)?,
                pair[0][184] as usize,
                worker,
            )?;
            d[k..k + 24].fill(0);
            self.publish_status(d, p)?;
            self.live_batches[worker as usize] = None;
            return Ok(false);
        }
        self.check_manifest_pair(b, a, pair, d, p, Some(wire))?;
        if progress(&pair[0]).phase != 0 {
            return Err(Error::Conflict);
        }
        let mut accepted = false;
        // The caller has already checked every identity, reason and index
        // against the pending transfer. Keep outcomes in request order.
        if let Some(bytes) = reply.filter(|_| authorized()) {
            for r in bytes[HEADER..].chunks_exact(atomfast_core::exchange::ROW) {
                let i = u32::from_le_bytes(r[60..64].try_into().unwrap()) as usize;
                if i >= pair[0][184] as usize {
                    return Err(Error::Conflict);
                }
                row(pair, i)[42] = r[58];
            }
            set_progress(
                pair,
                Progress {
                    phase: 1,
                    applied: 0,
                    step: 0,
                },
            );
            self.check_manifest_pair(b, a, pair, d, p, Some(wire))?;
            self.stage_pair(worker, d[k] ^ 1, d, pair)?;
            if authorized() {
                self.publish_status(d, p)?;
                accepted = authorized();
            }
        }
        // The catalog is independent of the pair. Reboot always verifies
        // all fragments, including those whose answer was only staged.
        d[k..k + 24].fill(0);
        self.publish_status(d, p)?;
        self.live_batches[worker as usize] = None;
        Ok(accepted)
    }
}

fn check_rows<E>(
    pages: &[Page],
    n: usize,
    progress: Progress,
    operation: Operation,
    index: u32,
    object: fragment::Object<'_>,
    wire: Option<&[u8]>,
) -> Result<(), Error<E>> {
    let mut last = None;
    for i in 0..n {
        let start = START + (i % 32) * ROW;
        let r = &pages[i / 32][start..start + ROW];
        let part = u32::try_from(wide(&r[68..])).map_err(|_| Error::Dependencies)?;
        if last.is_some_and(|prev| prev >= part) {
            return Err(Error::Conflict);
        }
        last = Some(part);
        let f = object.part(part, operation).ok_or(Error::Dependencies)?;
        check_record(r, i, progress, operation, index, f, wire)?;
    }
    Ok(())
}
fn check_record<E>(
    r: &[u8],
    i: usize,
    progress: Progress,
    operation: Operation,
    index: u32,
    f: Fragment,
    wire: Option<&[u8]>,
) -> Result<(), Error<E>> {
    let mut expected = [0; ROW];
    record(&mut expected, &f, index);
    if progress.phase == 1 {
        if !matches!(r[42], 1..=5 | 7 | 8) || r[42] == 8 && operation != Operation::Verify {
            return Err(Error::Conflict);
        }
        expected[42] = r[42];
    }
    let start = HEADER + i * WIDTH;
    if *r != expected || wire.is_some_and(|w| w[start..start + WIDTH] != f.encode()) {
        return Err(Error::Conflict);
    }
    Ok(())
}
