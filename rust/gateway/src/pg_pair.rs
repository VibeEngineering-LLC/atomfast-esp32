//! Shared scan, separate grants and durable holds. Each turn either polls
//! one existing request or reserves one new batch, never both.
use crate::{
    afm_store::batch::Scratch,
    cold::dispatch::{Flush, Reception},
    media::Flash,
    pg_bridge::Mailbox,
    pg_control::ResultCode as Code,
    runtime::Running,
};
enum Phase {
    Check,
    Catalog,
    Loss(u8),
    Raw,
    Drain,
    Finish,
}
pub struct Pair {
    phase: Phase,
    fragment_limit: u8,
    mail: [Option<Mailbox>; 2],
    next: u8,
    deferred: bool,
}
impl Pair {
    pub fn new(first: Mailbox, second: Option<Mailbox>) -> Self {
        Self {
            mail: [Some(first), second],
            phase: Phase::Check,
            fragment_limit: 44,
            next: 0,
            deferred: false,
        }
    }
    /// One main-loop turn visits a bounded window. Keep the same connection
    /// until a complete pass, a failure, cancellation or the session deadline.
    pub fn drive<D, S, F: Flash>(
        &mut self,
        owner: &mut Running<'_, D, S, F>,
        q: &mut Flush<'_>,
        tick: impl Fn() -> Result<u64, Code>,
        work: Scratch<'_>,
    ) -> Result<Option<(u64, bool)>, Code> {
        let worker = [self.next, self.next ^ 1].into_iter().find(|&id| {
            self.mail[id as usize].is_some()
                && (q.pending_for(id).is_some()
                    || (!matches!(self.phase, Phase::Drain) && q.available(id)))
        });
        let Some(worker) = worker else {
            return if q.more() {
                Err(Code::Protocol)
            } else {
                Ok(Some((0, !self.deferred)))
            };
        };
        self.next = worker ^ 1;
        let mail = self.mail[worker as usize].as_mut().ok_or(Code::Protocol)?;
        if let Some(sent) = q.pending_for(worker) {
            let Some(reply) = mail.receive(tick()?).map_err(|_| Code::Network)? else {
                return Ok(None);
            };
            let raw = q.raw_pending();
            let counts = q.receipt_summary(worker, &reply.envelope);
            let result = owner
                .flush_reply(
                    q,
                    reply.sent,
                    Some(&reply.envelope),
                    || mail.active(sent, tick().ok()?),
                    work,
                )
                .map_err(|_| Code::Storage)?;
            if result != Reception::Processed {
                return Err(Code::Protocol);
            }
            return if raw {
                let counts = counts.ok_or(Code::Protocol)?;
                // Apply first. Keep the existing scan boundary and let the
                // scheduler back off once, only after other in-flight work.
                self.deferred |= counts.deferred;
                Ok(Some((
                    counts.inserts,
                    !counts.stop && (q.more() || !self.deferred),
                )))
            } else {
                Ok(None)
            };
        }
        let generation = owner.next_delivery_generation().ok_or(Code::Storage)?;
        let a = mail.attempt(tick()?, generation).ok_or(Code::Auth)?;
        if a.worker != worker {
            return Err(Code::Auth);
        }
        let packet = owner
            .flush_request_on(q, a, mail.route(), || mail.active(a, tick().ok()?), work)
            .map_err(|_| Code::Storage)?;
        let Some(packet) = packet else {
            return Ok(Some((0, q.more() || !self.deferred)));
        };
        if !mail.submit(tick()?, packet.binding, a, packet.bytes) {
            return Err(Code::Network);
        }
        Ok(None)
    }
}

impl Pair {
    /// Alternate two loss operations with one wave of raw requests.
    /// Drain both grants before reusing the first for serialized delivery.
    #[allow(clippy::too_many_arguments)]
    pub fn drive_mixed<D: crate::radio_task::Driver, S: crate::discovery::Scanner, F: Flash>(
        &mut self,
        owner: &mut Running<'_, D, S, F>,
        q: &mut Flush<'_>,
        tx: &mut LossQueue<'_>,
        area: [u8; 24],
        epoch: u64,
        tick: impl Fn() -> Result<u64, Code>,
        work: Scratch<'_>,
    ) -> Result<(u64, LossTurn), Code> {
        use Phase::*;
        if q.accounting_area() != Some(area) || owner.active().map(|x| x.generation) != Some(epoch)
        {
            return Err(Code::Auth);
        }
        if matches!(self.phase, Check) {
            self.fragment_limit = q.fragment_limit();
            self.phase = if owner
                .local_loss_debt(work.descriptor, work.page)
                .map_err(|_| Code::Storage)?
                .pending
                == 0
            {
                Finish
            } else {
                Catalog
            };
        }
        if matches!(self.phase, Catalog) && q.prepare_loss_catalog().ok_or(Code::Protocol)? {
            self.phase = Loss(2);
        }
        if let Loss(left) = self.phase {
            if q.pending().is_some() {
                return Err(Code::Protocol);
            }
            let ready = tx.prepared;
            match tx.turn(owner, self, area, epoch, tick, work)? {
                LossTurn::More => {
                    // Bound page preparation too, but let a newly completed
                    // snapshot proceed directly to its first request.
                    if !tx.pending() {
                        self.phase = if !ready && tx.prepared {
                            Loss(2)
                        } else if left > 1 {
                            Loss(left - 1)
                        } else if q.more() {
                            Raw
                        } else {
                            Loss(2)
                        };
                    }
                    return Ok((0, LossTurn::More));
                }
                LossTurn::Deferred => self.deferred = true,
                LossTurn::Done => (),
            }
            self.phase = Finish;
            return Ok((
                0,
                if q.more() {
                    LossTurn::More
                } else if self.deferred {
                    LossTurn::Deferred
                } else {
                    LossTurn::Done
                },
            ));
        }
        let Some((n, ok)) = self.drive(owner, q, tick, work)? else {
            return Ok((0, LossTurn::More));
        };
        if !ok {
            return Ok((n, LossTurn::Deferred));
        }
        if matches!(self.phase, Raw | Drain) {
            self.phase = if q.pending().is_some() {
                Drain
            } else {
                Loss(2)
            };
        }
        Ok((
            n,
            if matches!(self.phase, Finish) && !q.more() {
                LossTurn::Done
            } else {
                LossTurn::More
            },
        ))
    }
    /// One bounded turn. Only adjacent interval ranges can use both
    /// grants. Contexts and summaries remain on the first grant.
    pub fn drive_loss<D, S, F: Flash>(
        &mut self,
        owner: &mut Running<'_, D, S, F>,
        q: &mut crate::cold::dispatch::LossPass<'_>,
        tick: impl Fn() -> Result<u64, Code>,
        access: impl Fn() -> Option<crate::afm_store::loss_store::export::Access>,
        work: Scratch<'_>,
    ) -> Result<bool, Code> {
        if q.settled() {
            return Ok(true);
        }
        let extend = q.can_extend() && self.mail[1].is_some();
        let worker = if extend {
            let first = q.pending_for(0).ok_or(Code::Protocol)?;
            self.mail[0]
                .as_ref()
                .ok_or(Code::Protocol)?
                .active(first, tick()?)
                .ok_or(Code::Auth)?;
            1
        } else {
            [self.next, self.next ^ 1]
                .into_iter()
                .find(|&id| q.pending_for(id).is_some())
                .unwrap_or(0)
        };
        self.next = worker ^ 1;
        let mail = self.mail[worker as usize].as_mut().ok_or(Code::Protocol)?;
        if let Some(a) = q.pending_for(worker) {
            let Some(reply) = mail.receive(tick()?).map_err(|_| Code::Network)? else {
                return Ok(false);
            };
            let result = owner
                .loss_reply(
                    q,
                    reply.sent,
                    Some(&reply.envelope),
                    || Some((mail.active(a, tick().ok()?)?, access()?)),
                    work,
                )
                .map_err(|_| Code::Storage)?;
            if result != Reception::Processed {
                return Err(Code::Protocol);
            }
            return Ok(q.pending().is_none() && q.waiting());
        }
        let g = owner.next_delivery_generation().ok_or(Code::Storage)?;
        let a = mail.attempt(tick()?, g).ok_or(Code::Auth)?;
        if a.worker != worker {
            return Err(Code::Auth);
        }
        let packet = owner
            .loss_request_bounded(
                q,
                a,
                || Some((mail.active(a, tick().ok()?)?, access()?)),
                work,
                self.fragment_limit,
                mail.route(),
            )
            .map_err(|_| Code::Storage)?;
        if !q.authorized(access()) {
            return Err(Code::Auth);
        }
        if !mail.submit(tick()?, packet.binding, a, packet.bytes) {
            return Err(Code::Network);
        }
        Ok(false)
    }
}

use crate::{afm_store::loss_store::export::Access, cold::dispatch::LossPass};
#[derive(PartialEq, Eq)]
pub enum LossTurn {
    More,
    Deferred,
    Done,
}

/// Loss queue of a pass with both source descriptions enabled.
/// Recycle the two board-owned buffers after a disconnect or completion.
pub struct LossQueue<'a> {
    snapshot: Option<&'a mut [u8; 2944]>,
    object: Option<&'a mut [u8; 2944]>,
    pass: Option<(LossPass<'a>, Access)>,
    prepared: bool,
    suspended: bool,
}
impl<'a> LossQueue<'a> {
    pub fn new([snapshot, object]: &'a mut [[u8; 2944]; 2]) -> Self {
        Self {
            snapshot: Some(snapshot),
            object: Some(object),
            pass: None,
            prepared: false,
            suspended: false,
        }
    }
    pub fn pending(&self) -> bool {
        self.pass
            .as_ref()
            .is_some_and(|(q, _)| q.pending().is_some())
    }
    pub fn pending_for(&self, worker: u8) -> Option<atomfast_core::exchange::Attempt> {
        self.pass.as_ref()?.0.pending_for(worker)
    }
    pub fn suspend<D, S, F: Flash>(
        &mut self,
        owner: &mut Running<'_, D, S, F>,
        work: Scratch<'_>,
    ) -> Result<(), Code> {
        if let Some((q, _)) = &mut self.pass {
            while let Some(a) = q.pending() {
                if !matches!(
                    owner.loss_reply(
                        q,
                        a,
                        None,
                        || None,
                        Scratch {
                            descriptor: work.descriptor,
                            page: work.page,
                            pair: work.pair,
                            patches: work.patches
                        }
                    ),
                    Ok(Reception::Lost)
                ) {
                    return Err(Code::Storage);
                }
            }
        }
        if let Some((q, _)) = &mut self.pass {
            if !q.settled() {
                q.disconnect();
                self.suspended = true;
                return Ok(());
            }
        }
        self.clear();
        Ok(())
    }
    pub fn abort<D, S, F: Flash>(
        &mut self,
        owner: &mut Running<'_, D, S, F>,
        work: Scratch<'_>,
    ) -> Result<(), Code> {
        self.suspend(owner, work)?;
        self.clear();
        Ok(())
    }
    fn clear(&mut self) {
        self.suspended = false;
        if let Some((q, _)) = self.pass.take() {
            let (snapshot, object) = q.release();
            snapshot.fill(0);
            object.fill(0);
            self.snapshot = Some(snapshot);
            self.object = Some(object);
        }
        self.prepared = false;
    }
    pub fn turn<D: crate::radio_task::Driver, S: crate::discovery::Scanner, F: Flash>(
        &mut self,
        owner: &mut Running<'_, D, S, F>,
        mail: &mut Pair,
        area: [u8; 24],
        epoch: u64,
        tick: impl Fn() -> Result<u64, Code>,
        work: Scratch<'_>,
    ) -> Result<LossTurn, Code> {
        if owner.active().map(|x| x.generation) != Some(epoch) {
            return Err(Code::Auth);
        }
        if self.suspended {
            let (q, _) = self.pass.as_ref().ok_or(Code::Storage)?;
            if !owner
                .still_pinned(q, area, epoch, work.descriptor, work.page)
                .map_err(|_| Code::Storage)?
            {
                self.clear();
            }
            self.suspended = false;
        }
        if self.pass.is_none() {
            self.pass = owner
                .auto_loss_pass(
                    area,
                    epoch,
                    &mut self.snapshot,
                    &mut self.object,
                    work.descriptor,
                    work.page,
                )
                .map_err(|_| Code::Storage)?;
        }
        let Some((q, access)) = &mut self.pass else {
            return Ok(LossTurn::Done);
        };
        if access.epoch != epoch {
            return Err(Code::Auth);
        }
        if !self.prepared {
            self.prepared = owner
                .prepare_loss_pass(q, Some(*access), work.descriptor, work.page)
                .map_err(|_| Code::Storage)?;
            return Ok(LossTurn::More);
        }
        let waiting = mail.drive_loss(owner, q, tick, || Some(*access), work)?;
        Ok(if q.settled() {
            LossTurn::Done
        } else if waiting {
            LossTurn::Deferred
        } else {
            LossTurn::More
        })
    }
}
