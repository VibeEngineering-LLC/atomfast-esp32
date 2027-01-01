//! F07: exclusive USB-UART return to an archived, approved working image.
//! No network entry, automatic retry or implicit power declaration.
#![forbid(unsafe_code)]
#[path = "f1_service/recovery.rs"]
pub mod recovery;
#[path = "f1_service/startup.rs"]
pub mod startup;
#[path = "f1_service/storage.rs"]
pub mod storage;
pub use crate::update_owner::{Binding, Origin, Status, Transfer};
use crate::{
    update::{
        log, otadata,
        upload::{Destination, Error, Proposal, BLOCK},
        Image, Journal, Selection, Slot,
    },
    update_owner::Operation,
    working_image::Inventory,
};

type Hash = [u8; 32];

/// Receipt from a trusted decoder run on the same frozen snapshot. A missing
/// result, incomplete coverage or interrupted F1ER continuation is not success.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Scan {
    pub image: Hash,
    pub data: Hash,
    pub settings: Hash,
    pub observed: [Option<u32>; 12],
    pub full_coverage: bool,
    pub continued_f1er: bool,
}

/// The snapshot owner verifies independent stored copies and the signed F1ER
/// allowlist. Never deserialize this type from a USB command.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Evidence {
    pub data: Hash,
    pub settings: Hash,
    pub saved_images: [Hash; 2],
    pub approved_f1er_images: [Hash; 2],
    pub scans: [Scan; 2],
}
impl Evidence {
    pub(crate) fn validate(&self, b: Binding<'_>) -> Option<Inventory> {
        let images = [
            b.pin.selected_at.working.sha256,
            b.pin.selection.candidate.sha256,
        ];
        if self.saved_images != images
            || self.approved_f1er_images != images
            || [self.data, self.settings]
                .iter()
                .any(|h| *h == [0; 32] || *h == [255; 32])
            || self.scans[0].observed != self.scans[1].observed
        {
            return None;
        }
        for (scan, hash) in self.scans.iter().zip(images) {
            if scan.image != hash
                || scan.data != self.data
                || scan.settings != self.settings
                || !scan.full_coverage
                || !scan.continued_f1er
            {
                return None;
            }
        }
        let observed = self.scans[0].observed;
        for (i, mask) in observed.iter().enumerate() {
            let mask = (*mask)?;
            let valid = match i {
                3 | 8 | 10 | 11 => mask == 0,
                6 => matches!(mask, 0 | 2),
                9 => mask == 1,
                _ => mask <= 1,
            };
            if !valid {
                return None;
            }
        }
        Some(Inventory {
            observed,
            database: false,
            service: false,
            modes: true,
            rollback: true,
        })
    }
}

/// One local authority per boot. Values are independently obtained from
/// physical session state, never copied from the caller's request.
pub trait UsbSession {
    /// Return None on disconnect, cancellation, expiry or identity change.
    /// The active lease survives consumption, the two approvals do not.
    fn current(&self) -> Option<Binding<'_>>;
    fn permission(&self) -> Option<Binding<'_>>;
    fn external_power(&self) -> Option<Binding<'_>>;
    /// Reject reuse and unreconciled attempts. Acquire the sole writer,
    /// stop acquisition at its agreed boundary, drain it and record the gap.
    fn reserve(&mut self, request: Binding<'_>) -> bool;
    /// Recheck ownership, durable drain and gap, resources, W/A/selector,
    /// retained immutable file and (for replay) the open second transfer.
    fn exclusive(&self, request: Binding<'_>, replay: bool) -> bool;
    fn evidence(&self, request: Binding<'_>) -> Option<Evidence>;
    /// Atomically recheck and spend both approvals immediately before B.
    /// No reissue on failure. Reconcile the journal before a new request.
    fn consume_pair(&self, request: Binding<'_>) -> bool;
}

/// A request cannot name a destination address. The adapter must exclusively
/// map the checked slot and block index through the installed S1 table.
pub trait Slots: otadata::Device {
    fn erase_slot(&mut self, slot: Slot) -> bool;
    fn write_block(&mut self, slot: Slot, index: usize, bytes: &[u8; BLOCK]) -> bool;
    fn read_block(&mut self, slot: Slot, index: usize, bytes: &mut [u8; BLOCK]) -> bool;
}

pub struct Return<'a, 't> {
    pub(crate) operation: Operation<'a, 't>,
    binding: Binding<'a>,
}
impl<'a, 't> Return<'a, 't> {
    pub fn select(session: &'a mut dyn UsbSession, binding: Binding<'a>) -> Result<Self, Error> {
        Ok(Self {
            operation: Operation::select(session, binding)?,
            binding,
        })
    }
    pub fn status(&self) -> Status {
        self.operation.status()
    }
    pub fn cancel(&mut self) {
        self.operation.cancel();
    }
    /// Host only. Exercise the actual two passes against supplied storage
    /// and a verifier. ESP-IDF exposes only wired_return with WorkingPin.
    #[cfg(not(target_os = "espidf"))]
    pub fn inspect(
        &mut self,
        table: &'t mut [[u8; 32]],
        first: &mut dyn Transfer,
        verifier: impl crate::update::upload::Verifier,
    ) -> Result<(), Error> {
        self.operation
            .check(table, first, |_, pass| pass.run(verifier))
    }
    #[cfg(not(target_os = "espidf"))]
    pub fn apply(
        mut self,
        pages: &mut impl log::Pages,
        slots: &mut impl Slots,
        second: &mut dyn Transfer,
        verifier: impl crate::update::upload::Verifier,
        block: &mut [u8; BLOCK],
    ) -> Result<Status, Error> {
        let consent = self.operation.wired_consent()?;
        let mut writer = self.destination(pages, slots);
        self.operation
            .confirm(consent, &mut writer, second, |_, pass| {
                pass.finish(verifier, block)
            })?;
        Ok(self.status())
    }
    pub(crate) fn destination<'b, P: log::Pages, S: Slots>(
        &self,
        pages: &'b mut P,
        slots: &'b mut S,
    ) -> Writer<'b, P, S> {
        Writer {
            pages,
            slots,
            old: self.binding.pin.selected_at,
            p: self.binding.pin.selection,
            started: None,
            authorized: false,
            erased: false,
            ready: false,
        }
    }
}

struct View<'a, S>(&'a S, Journal);
impl<S: Slots> log::Platform for View<'_, S> {
    fn selection(&self) -> Selection {
        self.0
            .entries()
            .map(|pair| otadata::inspect(self.1, &pair))
            .unwrap_or(Selection::Unknown)
    }
    fn verified(&self, image: Image) -> bool {
        self.0.verified(image)
    }
    fn select(&mut self, _: Selection) -> bool {
        false
    }
}
pub(crate) struct Writer<'a, P, S> {
    pages: &'a mut P,
    slots: &'a mut S,
    old: Journal,
    p: Proposal,
    started: Option<log::Started>,
    authorized: bool,
    erased: bool,
    ready: bool,
}
impl<P: log::Pages, S: Slots> Destination for Writer<'_, P, S> {
    fn authorize_once(&mut self, p: &Proposal) -> bool {
        *p == self.p && !core::mem::replace(&mut self.authorized, true)
    }
    fn replay_matches(&mut self, p: &Proposal, w: Image) -> bool {
        self.authorized
            && *p == self.p
            && w == self.old.working
            && p.candidate.slot != w.slot
            && log::load(self.pages) == Some(self.old)
            && self
                .slots
                .entries()
                .is_some_and(|pair| otadata::inspect(self.old, &pair) == Selection::Working)
            && self.slots.verified(w)
    }
    fn publish_started(&mut self, p: &Proposal) -> bool {
        if !self.authorized || *p != self.p || self.started.is_some() {
            return false;
        }
        self.authorized = false;
        self.started = log::start(self.pages, &View(self.slots, self.old), self.old, p);
        self.started.is_some()
    }
    fn erase(&mut self, slot: Slot) -> bool {
        if self.started.is_none() || slot != self.p.candidate.slot || self.erased {
            return false;
        }
        self.erased = self.slots.erase_slot(slot);
        self.erased
    }
    fn write(&mut self, slot: Slot, index: usize, b: &[u8; BLOCK]) -> bool {
        self.erased
            && self.started.is_some()
            && slot == self.p.candidate.slot
            && index < self.p.bytes / BLOCK
            && self.slots.write_block(slot, index, b)
    }
    fn read(&mut self, slot: Slot, index: usize, b: &mut [u8; BLOCK]) -> bool {
        self.erased
            && self.started.is_some()
            && slot == self.p.candidate.slot
            && index < self.p.bytes / BLOCK
            && self.slots.read_block(slot, index, b)
    }
    fn publish_ready(&mut self, p: &Proposal) -> bool {
        let Some(started) = self.started.take() else {
            return false;
        };
        self.ready = self.erased
            && *p == self.p
            && log::ready(self.pages, &View(self.slots, self.old), started, p);
        self.ready
    }
    fn select_new(&mut self, p: &Proposal) -> bool {
        *p == self.p
            && core::mem::take(&mut self.ready)
            && log::load(self.pages).is_some_and(|j| {
                j.operation == p.session.operation
                    && j.working == self.old.working
                    && j.generation == self.old.generation + 2
                    && j.phase == crate::update::Phase::Ready(p.candidate)
            })
            && otadata::choose_new(self.pages, self.slots)
    }
}
