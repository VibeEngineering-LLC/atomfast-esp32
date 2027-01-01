//! One serialized M1 or wired F1 operation (docs/08 §§05, 09, 11, 16).
//! No credential store, network transport, flash writer or automatic retry.
#![cfg(any(test, target_os = "espidf", feature = "f1"))]
#![forbid(unsafe_code)]
#[cfg(feature = "f1")]
use crate::f1_service::UsbSession as Facts;
#[cfg(not(feature = "f1"))]
use crate::inventory::{Checks, Report};
use crate::{
    live_s1::{Owner, Pin},
    update::{
        upload::{
            Checked, Destination, Error, First, Prepared, Proposal, Second, Verifier, BLOCK,
            MAX_BLOCKS,
        },
        Image, Phase, Slot,
    },
    working_image::Inventory,
};
use core::cell::Cell;

#[cfg(not(feature = "f1"))]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Asset<'a> {
    pub repository: &'a str,
    pub release: u64,
    pub asset: u64,
    pub name: &'a str,
}
/// File/Blob handles must refer to one retained immutable object. Never
/// recycle a handle within the session or resolve "latest" after selection.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg(not(feature = "f1"))]
pub enum Origin<'a> {
    File(u64),
    Blob(u64, Asset<'a>),
    Board(Asset<'a>),
}
#[cfg(feature = "f1")]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Origin<'a> {
    pub board: &'a [u8; 6],
    pub file: u64,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Binding<'a> {
    /// Includes the independent signed-file byte count and SHA-256 for all routes.
    pub pin: Pin,
    pub origin: Origin<'a>,
    /// Non-reusable generation of the authenticated access and selection.
    pub epoch: u64,
}
impl Binding<'_> {
    pub(crate) fn valid(self) -> bool {
        let p = self.pin.selection;
        let a = self.pin.selected_at;
        #[cfg(not(feature = "f1"))]
        let asset = |v: Asset<'_>| {
            v.release != 0
                && v.asset != 0
                && !v.repository.trim().is_empty()
                && !v.name.trim().is_empty()
        };
        let size = |n: usize| (17 * BLOCK..=MAX_BLOCKS * BLOCK).contains(&n) && n % 65536 == BLOCK;
        #[cfg(feature = "f1")]
        let source = self.origin.file != 0
            && ![[0; 6], [255; 6]].contains(self.origin.board)
            && a.generation.checked_add(4).is_some()
            && p.candidate.sha256 != a.working.sha256
            && [a.working.sha256, p.candidate.sha256]
                .iter()
                .all(|h| ![[0; 32], [255; 32]].contains(h));
        #[cfg(not(feature = "f1"))]
        let source = match self.origin {
            Origin::File(id) => id != 0,
            Origin::Blob(id, v) => id != 0 && asset(v),
            Origin::Board(v) => asset(v),
        };
        source
            && ![self.epoch, p.session.boot, p.session.client, a.generation].contains(&0)
            && a.phase == Phase::Accepted
            && a.operation < p.session.operation
            && a.working.slot == p.working
            && p.working != p.candidate.slot
            && size(p.bytes)
            && size(self.pin.working_bytes)
            && (1..=0x8000).contains(&self.pin.loader_bytes)
    }
}
#[cfg(not(feature = "f1"))]
pub struct Conditions {
    pub wifi: bool,
    pub resources: bool,
    pub repeatable: bool,
    /// Live second response, exact pinned metadata and an available body.
    pub second_available: bool,
    /// Executing W, journal A and selector agree, no stale NEW.
    pub working_agrees: bool,
}
/// Trusted local adapter. Never derive these facts from a request body.
/// Unknowns, expiry, cancellation and ambiguity fail closed. All snapshots
/// must be bounded, fresh, and serialized with changes to the operation.
#[cfg(not(feature = "f1"))]
pub trait Facts {
    /// Atomically reserve a fresh operation once per boot, even if abandoned.
    /// Refuse reuse and unresolved earlier effects. Keep one authority per boot.
    fn reserve(&mut self, b: Binding<'_>) -> bool;
    /// Recheck local authorization and expiry, boot, client, operation, W,
    /// live source identity and access, including TLS and redirect policy for
    /// board fetches. Invalidate the epoch even for a switch away and back.
    fn current(&self) -> Option<Binding<'_>>;
    fn conditions(&self, b: Binding<'_>) -> Option<Conditions>;
    /// Fresh §16 inventory for this pair, including incomplete operations.
    fn inventory<'a>(&'a self, b: Binding<'a>) -> Option<(Report, Checks<'a>)>;
}
/// Send the exact authenticated stream. Propagate the first failure and
/// only return success after checking framing and end of body. Derive the
/// binding independently from each actual response and local session.
pub trait Transfer {
    fn send(
        &mut self,
        accept: &mut dyn FnMut(Binding<'_>, usize, &[u8]) -> Result<(), Error>,
    ) -> Result<(), Error>;
}
/// One explicit local action, including the operator's declaration of
/// external power. No sensor or retained approval.
#[derive(Clone, Copy)]
pub struct Consent<'a> {
    pub binding: Binding<'a>,
    pub external_power: bool,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    Selected,
    Checked,
    Confirmed,
    Closed,
    SelectedForTrial,
}

#[derive(Clone, Copy)]
struct Watch<'a> {
    facts: &'a dyn Facts,
    b: Binding<'a>,
    #[cfg(feature = "f1")]
    snapshot: crate::f1_service::Evidence,
}
impl Watch<'_> {
    fn live(self) -> bool {
        self.facts.current() == Some(self.b)
    }
    fn inventory(self) -> Option<Inventory> {
        if !self.live() {
            return None;
        }
        #[cfg(not(feature = "f1"))]
        let i = {
            let (report, checks) = self.facts.inventory(self.b)?;
            report.finish(self.b, checks)?
        };
        #[cfg(feature = "f1")]
        let i = {
            let now = self.facts.evidence(self.b)?;
            if now != self.snapshot {
                return None;
            }
            now.validate(self.b)?
        };
        self.live().then_some(i)
    }
    #[cfg(feature = "f1")]
    fn ready(self, replay: bool) -> bool {
        self.live()
            && self.facts.permission() == Some(self.b)
            && self.facts.external_power() == Some(self.b)
            && self.facts.exclusive(self.b, replay)
            && self.live()
    }
    #[cfg(not(feature = "f1"))]
    fn ready(self, replay: bool) -> bool {
        self.live()
            && self.facts.conditions(self.b).is_some_and(|c| {
                c.wifi
                    && c.resources
                    && c.repeatable
                    && c.working_agrees
                    && (!replay || c.second_available)
            })
    }
}

pub struct Operation<'a, 't> {
    watch: Watch<'a>,
    status: Cell<Status>,
    checked: Option<Checked<'t>>,
}
impl Owner for Operation<'_, '_> {
    fn current(&self) -> Option<Pin> {
        match self.status() {
            Status::Closed | Status::SelectedForTrial => None,
            _ => Some(self.watch.b.pin),
        }
    }
    fn inventory(&self, p: &Proposal, w: Image) -> Option<Inventory> {
        let pin = self.current()?;
        if *p != pin.selection || w != pin.selected_at.working {
            return None;
        }
        self.watch.inventory()
    }
}
impl<'a, 't> Operation<'a, 't> {
    pub fn select(facts: &'a mut dyn Facts, b: Binding<'a>) -> Result<Self, Error> {
        if !b.valid() {
            return Err(Error::Denied);
        }
        #[cfg(feature = "f1")]
        if facts.current() != Some(b)
            || facts.permission() != Some(b)
            || facts.external_power() != Some(b)
        {
            return Err(Error::Denied);
        }
        if !facts.reserve(b) {
            return Err(Error::Denied);
        }
        let watch = Watch {
            facts,
            b,
            #[cfg(feature = "f1")]
            snapshot: facts.evidence(b).ok_or(Error::Denied)?,
        };
        #[cfg(feature = "f1")]
        watch.inventory().ok_or(Error::Denied)?;
        if !watch.ready(false) {
            return Err(Error::Denied);
        }
        Ok(Self {
            watch,
            status: Cell::new(Status::Selected),
            checked: None,
        })
    }
    pub fn status(&self) -> Status {
        let s = self.status.get();
        if !matches!(s, Status::Closed | Status::SelectedForTrial) && !self.watch.live() {
            self.status.set(Status::Closed);
        }
        self.status.get()
    }
    pub fn cancel(&mut self) {
        self.checked = None;
        if self.status.get() != Status::SelectedForTrial {
            self.status.set(Status::Closed)
        }
    }
    #[cfg(feature = "f1")]
    pub(crate) fn wired_consent(&self) -> Result<Consent<'a>, Error> {
        if self.status() != Status::Checked || !self.watch.ready(true) {
            return Err(Error::Denied);
        }
        Ok(Consent {
            binding: self.watch.b,
            external_power: self.watch.facts.external_power() == Some(self.watch.b),
        })
    }
    /// Open a scoped Reader on the supplied owner inside each callback. Neither
    /// the Reader nor its verifier survives the callback.
    pub(crate) fn check(
        &mut self,
        table: &'t mut [[u8; 32]],
        input: &mut dyn Transfer,
        verify: impl for<'r> FnOnce(&mut dyn Owner, Initial<'r, 't>) -> Result<Verified<'r, 't>, Error>,
    ) -> Result<(), Error> {
        let watch = self.watch;
        if self.status() != Status::Selected || !watch.ready(false) {
            self.cancel();
            return Err(Error::Denied);
        }
        let result = verify(
            self,
            Initial {
                watch,
                table,
                input,
            },
        );
        self.cancel();
        let checked = result?.0;
        if checked.proposal() != watch.b.pin.selection
            || checked.baseline().0 != watch.b.pin.selected_at.working
            || !watch.live()
        {
            return Err(Error::Verification);
        }
        self.checked = Some(checked);
        self.status.set(Status::Checked);
        Ok(())
    }
    /// Consume the only Checked value before admitting the second transfer.
    /// A failed attempt cannot be retried. Reconcile durable effects separately.
    pub(crate) fn confirm<D: Destination + ?Sized>(
        &mut self,
        claim: Consent<'_>,
        dest: &mut D,
        input: &mut dyn Transfer,
        readback: impl for<'r, 'd> FnOnce(
            &mut dyn Owner,
            Readback<'r, 'd, 't, D>,
        ) -> Result<AuthenticatedReadback<'r, 'd, D>, Error>,
    ) -> Result<(), Error> {
        let watch = self.watch;
        if self.status() != Status::Checked || claim.binding != watch.b || !claim.external_power {
            self.cancel();
            return Err(Error::Denied);
        }
        let checked = self.checked.take().ok_or(Error::Denied)?;
        self.status.set(Status::Confirmed);
        let mut gate = Gate {
            watch,
            dest,
            observed: checked.baseline().1,
        };
        let result = (|| {
            let mut second = checked.confirm(claim.binding.pin.selection, &mut gate)?;
            input.send(&mut |actual, n, b| {
                if actual != watch.b {
                    return Err(Error::Denied);
                }
                second.accept(actual.pin.selection.session, n, b)
            })?;
            readback(self, Readback { second })?.0.publish()
        })();
        self.cancel();
        result?;

        self.status.set(Status::SelectedForTrial);
        Ok(())
    }
}
pub struct Initial<'a, 't> {
    watch: Watch<'a>,
    table: &'t mut [[u8; 32]],
    input: &'a mut dyn Transfer,
}
pub struct Verified<'r, 't>(Checked<'t>, core::marker::PhantomData<&'r ()>);
impl<'r, 't> Initial<'r, 't> {
    pub fn run(self, verify: impl Verifier) -> Result<Verified<'r, 't>, Error> {
        let p = self.watch.b.pin.selection;
        let mut first = First::new(p.session, p.working, p.bytes, self.table, verify)?;
        self.input.send(&mut |actual, n, b| {
            if actual != self.watch.b || !self.watch.live() {
                return Err(Error::Denied);
            }
            first.accept(actual.pin.selection.session, n, b)
        })?;
        Ok(Verified(first.finish()?, core::marker::PhantomData))
    }
}
pub struct Readback<'a, 'd, 't, D: ?Sized> {
    second: Second<'t, 'a, Gate<'d, D>>,
}
pub struct AuthenticatedReadback<'r, 'd, D: ?Sized>(Prepared<'r, Gate<'d, D>>);
impl<'r, 'd, D: Destination + ?Sized> Readback<'r, 'd, '_, D> {
    pub fn finish(
        self,
        verify: impl Verifier,
        scratch: &mut [u8; BLOCK],
    ) -> Result<AuthenticatedReadback<'r, 'd, D>, Error> {
        Ok(AuthenticatedReadback(self.second.verify(verify, scratch)?))
    }
}
// The writer is borrowed independently of the exclusive Reader. During
// readback it only reads candidate blocks until the verifier is consumed.
struct Gate<'a, D: ?Sized> {
    watch: Watch<'a>,
    dest: &'a mut D,
    observed: [Option<u32>; 12],
}
impl<D: Destination + ?Sized> Gate<'_, D> {
    fn ready(&self, replay: bool) -> bool {
        self.watch.ready(replay)
            && self
                .watch
                .inventory()
                .is_some_and(|v| v.observed == self.observed)
    }
}
impl<D: Destination + ?Sized> Destination for Gate<'_, D> {
    fn authorize_once(&mut self, p: &Proposal) -> bool {
        self.ready(false) && self.dest.authorize_once(p)
    }
    fn replay_matches(&mut self, p: &Proposal, w: Image) -> bool {
        w == self.watch.b.pin.selected_at.working
            && self.ready(true)
            && self.dest.replay_matches(p, w)
    }
    fn publish_started(&mut self, p: &Proposal) -> bool {
        if !self.ready(true) || p != &self.watch.b.pin.selection {
            return false;
        }
        #[cfg(feature = "f1")]
        if !self.watch.ready(true)
            || !self.watch.facts.consume_pair(self.watch.b)
            || !self.watch.live()
        {
            return false;
        }
        self.dest.publish_started(p)
    }
    fn erase(&mut self, s: Slot) -> bool {
        self.watch.live() && self.dest.erase(s)
    }
    fn write(&mut self, s: Slot, n: usize, b: &[u8; BLOCK]) -> bool {
        self.watch.live() && self.dest.write(s, n, b)
    }
    fn read(&mut self, s: Slot, n: usize, b: &mut [u8; BLOCK]) -> bool {
        self.watch.live() && self.dest.read(s, n, b)
    }
    fn publish_ready(&mut self, p: &Proposal) -> bool {
        self.watch.live() && self.dest.publish_ready(p)
    }
    fn select_new(&mut self, p: &Proposal) -> bool {
        self.watch.live() && self.dest.select_new(p)
    }
}

#[cfg(all(test, not(feature = "f1")))]
#[path = "update_owner_tests.rs"]
pub(crate) mod tests;
