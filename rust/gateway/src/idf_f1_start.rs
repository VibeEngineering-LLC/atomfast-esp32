//! Autonomous first boot after signed image and S1 validation.
#[path = "first_start.rs"]
pub(crate) mod first_start;
use first_start::State;
use crate::{
    afm_store::Descriptor,
    idf_access, idf_flash, idf_identity,
    rom_verify::{Candidate, Evidence, RomSdk, WorkingPin},
    s1,
    signed_stream::SignedStream,
    target_s3,
    update::{
        log::{self, Pages},
        upload::{Authenticated, Verifier, BLOCK, MAX_BLOCKS},
        Image, Slot,
    },
    volume::Volume,
};
use crate::{
    f1_observer::{Observer, TX_BYTES},
    idf_service::Owner,
};
use atomfast_core::afm::Page;
use esp_idf_sys as sys;


unsafe extern "C" {
    fn esp_flash_encryption_enabled() -> bool;
    fn f1_uart_init() -> i32;
    fn f1_uart_clear() -> i32;
    fn f1_uart_read() -> i32;
    fn f1_uart_write(byte: u8) -> i32;
    fn f1_uart_idle() -> i32;
}

struct Device;
impl Pages for Device {
    fn read(&self, at: u32, dst: &mut [u8]) -> bool {
        if at
            .checked_add(dst.len() as u32)
            .is_none_or(|end| end > crate::media::CHIP_BYTES)
        {
            return false;
        }
        // SAFETY: exclusive static S1 owner, bounded synchronous read.
        unsafe {
            sys::esp_flash_read(
                core::ptr::null_mut(),
                dst.as_mut_ptr().cast(),
                at,
                dst.len() as u32,
            ) == sys::ESP_OK
        }
    }
    fn program(&mut self, _: u32, _: &[u8]) -> bool {
        false
    }
    fn erase_sector(&mut self, _: u32) -> bool {
        false
    }
}

struct NoUpload;
impl Evidence for NoUpload {
    fn collect(self, _: Candidate<'_>) -> Option<Authenticated> {
        None
    }
}

// The untrusted headers only bound a candidate read. Require the complete
// signed file to match the accepted journal and the current physical slot.
fn working(dev: &Device, p: &mut Page) -> Option<(crate::update::Journal, usize)> {
    use crate::f1_service::startup::{classify, Start};
    let j = log::load(dev)?;
    // SAFETY: application code mapped by IDF, mappings stable during startup.
    let pc = u32::try_from(unsafe {
        sys::spi_flash_cache2phys(sys::esp_ota_get_running_partition as *const _)
    })
    .ok()?;
    let pair = selector_entries(dev, p)?;
    let mut actual = None;
    for (index, id) in [(10, Slot::Zero), (11, Slot::One)] {
        let part = s1::expected(index)?;
        if (part.base..part.base.checked_add(part.bytes)?).contains(&pc) {
            if actual.is_some() {
                return None;
            }
            actual = Some((id, part));
        }
    }
    let (id, slot) = actual?;
    let (running, body) = authenticate(dev, id, p)?;
    if (pc - slot.base) as usize >= body {
        return None;
    }
    (classify(j, &pair, running, pc)? == Start::Working).then_some((j, body + BLOCK))
}
fn selector_entries(dev: &Device, p: &mut Page) -> Option<crate::update::otadata::Pair> {
    let selector = s1::expected(2)?;
    let mut pair: crate::update::otadata::Pair = [[0; 32]; 2];
    for (i, entry) in pair.iter_mut().enumerate() {
        if !dev.read(selector.base + (i * BLOCK) as u32, p) || p[32..].iter().any(|&b| b != 255) {
            return None;
        }
        entry.copy_from_slice(&p[..32]);
    }
    Some(pair)
}
/// Validate the stored selection without asserting that RAM executes W.
/// This is read-only evidence for the separate wired inspection binary.
/// # Safety
/// Exclusive initialized flash and crypto hardware. No other flash users.
pub unsafe fn inspect_selected(p: &mut Page) -> Option<crate::update::Journal> {
    use crate::update::{otadata, Phase, Selection};
    let dev = Device;
    let j = log::load(&dev)?;
    let pair = selector_entries(&dev, p)?;
    if j.phase != Phase::Accepted
        || j.generation == 0
        || (j.generation == 1) != (j.operation == 0)
        || otadata::inspect(j, &pair) != Selection::Working
        || (j.operation == 0
            && (j.working.slot != Slot::Zero || pair != [otadata::initial(j.working), [255; 32]]))
    {
        return None;
    }
    let (image, _) = authenticate(&dev, j.working.slot, p)?;
    (image == j.working && log::load(&dev)? == j && selector_entries(&dev, p)? == pair).then_some(j)
}
fn authenticate(dev: &Device, id: Slot, p: &mut Page) -> Option<(Image, usize)> {
    let slot = s1::expected(if id == Slot::Zero { 10 } else { 11 })?;
    if slot.bytes < BLOCK as u32
        || !dev.read(slot.base, &mut p[..24])
        || p[0] != 0xe9
        || !(1..=16).contains(&p[1])
        || p[23] != 1
    {
        return None;
    }
    let cap = (MAX_BLOCKS - 1) * BLOCK;
    let mut end = 24usize;
    for _ in 0..p[1] {
        let mut header = [0; 8];
        if end > cap - 8 || !dev.read(slot.base + end as u32, &mut header) {
            return None;
        }
        let length = u32::from_le_bytes(header[4..].try_into().ok()?) as usize;
        if length % 4 != 0 || length > cap - end - 8 {
            return None;
        }
        end += 8 + length;
    }
    let size = ((end + 1).next_multiple_of(16) + 32).next_multiple_of(65536) + BLOCK;
    if size > slot.bytes as usize {
        return None;
    }
    let mut verifier = SignedStream::new(size, RomSdk::<WorkingPin, _>::new(NoUpload))?;
    for i in 0..size / BLOCK {
        if !dev.read(slot.base + (i * BLOCK) as u32, p) || !verifier.feed(i, p) {
            return None;
        }
    }
    let (prefix, segments) = verifier.verified_parts()?;
    target_s3::check(target_s3::Chip::read(), id, size, prefix, segments)?;
    let hash = verifier.verified_hash()?;
    let running = Image {
        slot: id,
        sha256: hash,
    };
    Some((running, size - BLOCK))
}

pub(crate) fn now() -> Option<u64> {
    // SAFETY: read-only monotonic timer initialized by IDF before application startup.
    u64::try_from(unsafe { sys::esp_timer_get_time() }).ok()
}

pub struct Admission {
    state: State,
    wifi: Option<first_start::wifi_import::Pair>,
    board: [u8; 6],
    volume: Option<Volume>,
    generation: u64,
    boot: u64,
}

fn erased(start: u32, end: u32, p: &mut Page) -> bool {
    start <= end && start % BLOCK as u32 == 0 && end % BLOCK as u32 == 0 &&
        (start..end).step_by(BLOCK).all(|at| Device.read(at, p) && p.iter().all(|&b| b == 255))
}

/// # Safety
/// Exclusive default flash and UART before NVS, BLE or any application writers.
pub unsafe fn check(pages: &mut [Page; 2], d: &mut Descriptor) -> Option<Admission> {
    // Diagnostics only. Never require an attached host or log device data.
    UART_READY.store(unsafe { f1_uart_init() == 1 && f1_uart_clear() == 1 },
        core::sync::atomic::Ordering::Release);
    let mut stage = "flash";
    let result = unsafe { check_media(pages, d, &mut stage) };
    if result.is_none() {
        report(format_args!("F1 startup refused: {}", stage));
    }
    result
}

// Same exclusive flash ownership as check().
unsafe fn check_media(pages: &mut [Page; 2], d: &mut Descriptor, stage: &mut &'static str) -> Option<Admission> {
    if unsafe { esp_flash_encryption_enabled() } { return None; }
    let mut media = unsafe { idf_flash::mount() }.ok()?;
    *stage = "image";
    let (journal, size) = working(&Device, &mut pages[0])?;
    *stage = "board";
    let board = idf_identity::factory_board()?;
    *stage = "journal";
    let state = first_start::inspect(&mut media, board, pages, d)?;
    let (generation, previous) = match state {
        State::Installed(_, g, b) => (g, b),
        _ => (1, 0),
    };
    if previous == 0 {
        *stage = "baseline";
        let p = &mut pages[0];
        let tail = s1::expected(10)?.base.checked_add(u32::try_from(size).ok()?)?;
        if journal.operation != 0 || journal.generation != 1 || journal.working.slot != Slot::Zero
            || !erased(tail, s1::expected(12)?.base, p)
            || !erased(0x12000, 0x13000, p)
            || !erased(0xf000, 0x10000, p)
        { return None; }
    }
    let wifi = if state == State::Fresh {
        *stage = "network import";
        let part = s1::expected(0)?;
        if part.base != 0x9000 || part.bytes != 0x6000 { return None; }
        first_start::wifi_import::inspect(&mut pages[0], |offset, p| Device.read(part.base + offset, p))?
    } else { None };
    *stage = "boot counter";
    Some(Admission {state, wifi, board, volume: None, generation, boot: previous.checked_add(1)?})
}

impl Admission {
    /// # Safety
    /// The sole owner keeps BLE entropy running continuously and holds the
    /// same media exclusively from check through the end of installation.
    pub unsafe fn provision(&mut self, startup: &mut crate::idf_start::Runtime,
        d: &mut Descriptor, p: &mut Page) -> Option<Volume> {
        if self.volume.is_some() { return None; }
        let v = match self.state {
            State::Fresh => unsafe { idf_identity::fresh(&[]) }?,
            State::Resume(v) | State::Installed(v, _, _) => v,
        };
        if v.board != self.board { return None; }
        unsafe { idf_access::prepare(v, self.state == State::Fresh) }?;
        if let Some(pair) = self.wifi.take() {
            idf_access::mark_wifi(&pair, v.instance)?;
        }
        match self.state {
            State::Fresh => startup.install(v, d, p).ok()?,
            State::Resume(_) => {
                if startup.resume_install(self.board, d, p).ok()? != v { return None; }
            }
            State::Installed(..) => {}
        }
        if startup.installed(p).ok()? != v { return None; }
        self.volume = Some(v);
        Some(v)
    }

    pub fn finish<'b>(self, owner: &mut Owner<'b>, descriptor: &mut Descriptor,
        page: &mut Page, scratch: &mut [u8], ring: &'static mut [u8], tx: &mut [u8; TX_BYTES],
        start: &mut dyn FnMut(&mut Owner<'b>, &mut Page) -> bool) -> Option<()> {
        let v = self.volume?;
        if owner.journal.instance() != v.instance
            || Volume::load(owner.journal.settings_media(), page).ok()? != v
            || owner.journal.registered_page(descriptor, page)? != self.boot
        { return None; }
        let base = owner.journal.observer_base(self.generation, self.boot)?;
        let mut obs = Observer::new(ring, v.instance, self.boot, base)?;
        if !obs.set_board(v.board) || !obs.enable(owner.journal.generation())
            || !crate::f1_observer::live::install(obs) { return None; }
        let begin = now()?;
        let mut finished = None;
        let n = crate::f1_observer::live::page(0, 0, begin, tx, || {
            finished = now();
            (finished.unwrap_or(0), owner.journal.generation())
        }).ok()?;
        if n != 128 || finished? < begin { return None; }
        idf_access::import_wifi(owner, scratch, page, v.instance)?;
        start(owner, page).then_some(())
    }
}

static UART_READY:core::sync::atomic::AtomicBool=core::sync::atomic::AtomicBool::new(false);
pub fn report(args:core::fmt::Arguments<'_>) {
    write_report(args, 20000);
}
#[cfg(feature = "f1-local")]
pub(crate) fn try_report(args:core::fmt::Arguments<'_>) {
    // SAFETY: the normal bench UART has already been initialized. Only
    // sample FIFO state; drop this optional line rather than wait for space.
    if UART_READY.load(core::sync::atomic::Ordering::Acquire) && unsafe { f1_uart_idle() } == 1 {
        write_report(args, 1);
    }
}
fn write_report(args:core::fmt::Arguments<'_>, attempts:usize) {
    if !UART_READY.load(core::sync::atomic::Ordering::Acquire) {return;}
    struct Tx(usize);
    impl core::fmt::Write for Tx {
        fn write_str(&mut self,s:&str)->core::fmt::Result {
            for b in s.bytes() {
                let mut done=false;
                for _ in 0..self.0 {
                    match unsafe { f1_uart_write(b) } {
                        1=>{done=true;break;},0=>(),_=>return Err(core::fmt::Error)
                    }
                }
                if !done{return Err(core::fmt::Error);}
            }
            Ok(())
        }
    }
    use core::fmt::Write;
    let _=write!(Tx(attempts),"BLE {}\r\n",args);
}

pub struct Hex(pub [u8;13]);
impl core::fmt::Display for Hex {
    fn fmt(&self,f:&mut core::fmt::Formatter<'_>)->core::fmt::Result {
        for b in self.0 {write!(f,"{b:02x}")?;}
        Ok(())
    }
}

#[cfg(feature = "f1-local")]
pub(crate) fn deflate_block(work: &mut [u8], input: &[u8], out: &mut [u8], last: bool, crc: &mut u32) -> usize {
    extern "C" {
        fn f1_deflate_block(work:*mut u8, space:usize, src:*const u8, n:usize,
                            dst:*mut u8, cap:usize, last:i32, crc:*mut u32) -> usize;
    }
    // SAFETY: disjoint live slices, exact capacities, no retained state.
    // The C adapter checks alignment and sizeof against the target SDK.
    unsafe { f1_deflate_block(work.as_mut_ptr(),work.len(),input.as_ptr(),input.len(),
                              out.as_mut_ptr(),out.len(),last.into(),crc) }
}

// Only the application owner reads receipts, after the startup protocol.
pub(crate) fn receipt_byte() -> Option<u8> {
    if !UART_READY.load(core::sync::atomic::Ordering::Acquire) {return None;}
    // SAFETY: same initialized FIFO and owner as the registered boot reader.
    u8::try_from(unsafe {f1_uart_read()}).ok()
}
