//! Production verification adapters. F1 has only a local USB entry.
#[cfg(feature = "f1")]
use crate::{
    f1_service::{Binding, Return, Slots, Status, UsbSession},
    rom_verify::WorkingPin,
    update::log::Pages,
};
use crate::{
    live_s1::Reader,
    rom_verify::{BootPin, RomSdk},
    signed_stream::SignedStream,
    update::upload::{Destination, Error, BLOCK},
    update_owner::{Consent, Operation, Transfer},
    working_image::{Scratch, Source},
};

/// Execute both transfers in one non-reusable physical session. Only a
/// successful return permits a later trial. Never retry a failed request.
///
/// # Safety
/// Meet Reader::open preconditions, including initialized IDF and exclusive
/// S1 ownership. Supply internal scratch RAM, trusted session/snapshot owner
/// and bounded USB frames. No flash mutation outside the writer.
#[cfg(feature = "f1")]
pub unsafe fn wired_return<'a>(
    session: &'a mut dyn UsbSession,
    binding: Binding<'a>,
    pages: &mut impl Pages,
    slots: &mut impl Slots,
    first: &mut dyn Transfer,
    second: &mut dyn Transfer,
    table: &mut [[u8; 32]],
    ram: &mut Scratch,
    block: &mut [u8; BLOCK],
) -> Result<Status, Error> {
    let mut active = Return::select(session, binding)?;
    // SAFETY: the caller supplies exclusive initialized S1 and internal RAM.
    unsafe {
        check::<WorkingPin>(&mut active.operation, table, first, ram)?;
    }
    let consent = active.operation.wired_consent()?;
    let mut writer = active.destination(pages, slots);
    // SAFETY: first Reader dropped; ownership is unchanged across the passes.
    unsafe {
        confirm::<WorkingPin>(
            &mut active.operation,
            consent,
            &mut writer,
            second,
            ram,
            block,
        )?;
    }
    Ok(active.status())
}
/// # Safety
/// Meet Reader::open preconditions for the entire authentication pass.
/// The updater must hold exclusive ownership, use initialized IDF, stable
/// unencrypted S1 and trusted P. Provide internal DRAM and a running scheduler.
/// No transport callback may mutate flash. Only Destination may change
/// update state, outside the scoped reader.
pub unsafe fn check<'a, P: BootPin>(
    op: &mut Operation<'_, 'a>,
    table: &'a mut [[u8; 32]],
    input: &mut dyn Transfer,
    ram: &mut Scratch,
) -> Result<(), Error> {
    op.check(table, input, |owner, pass| {
        let bytes = owner.current().ok_or(Error::Denied)?.selection.bytes;
        let reader = unsafe { Reader::open(owner) }.ok_or(Error::Denied)?;
        let sdk = RomSdk::<P, _>::new(Source::<_, P>::new(&reader, ram));
        pass.run(SignedStream::new(bytes, sdk).ok_or(Error::Verification)?)
    })
}
/// # Safety
/// Meet Reader::open preconditions for the entire authentication pass.
/// The updater must hold exclusive ownership, use initialized IDF, stable
/// unencrypted S1 and trusted P. Provide internal DRAM and a running scheduler.
/// No transport callback may mutate flash. Only Destination may change
/// update state, outside the scoped reader.
pub unsafe fn confirm<P: BootPin>(
    op: &mut Operation<'_, '_>,
    claim: Consent<'_>,
    dst: &mut dyn Destination,
    input: &mut dyn Transfer,
    ram: &mut Scratch,
    block: &mut [u8; BLOCK],
) -> Result<(), Error> {
    op.confirm(claim, dst, input, |owner, pass| {
        let bytes = owner.current().ok_or(Error::Denied)?.selection.bytes;
        let reader = unsafe { Reader::open(owner) }.ok_or(Error::Denied)?;
        let sdk = RomSdk::<P, _>::new(Source::<_, P>::new(&reader, ram));
        pass.finish(
            SignedStream::new(bytes, sdk).ok_or(Error::Verification)?,
            block,
        )
    })
}
