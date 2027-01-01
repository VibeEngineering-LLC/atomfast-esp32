//! Read-only F1 startup checks. No writer, BLE stack or NVS initialization.
use crate::{
    afm_store::{batch, status, Descriptor, Store},
    f1_baseline::{
        self,
        registered::{project, Plan},
    },
    f1_window::{self, FirstBoot, Mode, StartIo, Startup, Window},
    idf_flash, idf_identity, registration,
    rom_verify::{Candidate, Evidence, RomSdk, WorkingPin},
    s1,
    signed_stream::SignedStream,
    target_s3,
    update::{
        log::{self, Pages},
        upload::{Authenticated, Verifier, BLOCK, MAX_BLOCKS},
        Image, Slot,
    },
    volume::{Volume, FORMAT},
};
use crate::{
    f1_observer::{Observer, TX_BYTES},
    f1_window::{RegisteredIo, Transition, View},
    idf_service::Owner,
};
use atomfast_core::afm::Page;
use esp_idf_sys as sys;
use sha2::{Digest, Sha256};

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
fn working(dev: &Device, p: &mut Page) -> Option<crate::update::Journal> {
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
    (classify(j, &pair, running, pc)? == Start::Working).then_some(j)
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

struct Wire {
    zero: u64,
    captured: Option<(Window, u64)>,
    projection: Option<[u8; 32]>,
    received: usize,
    session: bool,
    ap: bool,
    prefix_us: Option<u64>,
}
impl Wire {
    fn elapsed(&self) -> Option<u64> {
        now()?.checked_sub(self.zero)
    }
    fn send(&self, bytes: &[u8], end: u64) -> Option<()> {
        for &b in bytes {
            loop {
                if self.elapsed()? > end {
                    return None;
                }
                // SAFETY: exclusive UART, no driver or console.
                match unsafe { f1_uart_write(b) } {
                    1 => break,
                    0 => (),
                    _ => return None,
                }
            }
        }
        // SAFETY: same exclusive owner, no interrupt consumer.
        while unsafe { f1_uart_idle() } == 0 {
            if self.elapsed()? > end {
                return None;
            }
        }
        (self.elapsed()? <= end).then_some(())
    }

    fn capture(mode: Mode) -> Option<Self> {
        // SAFETY: early startup owner. SDK initialization fails closed if
        // either console shares this peripheral or an ISR driver exists.
        if unsafe { f1_uart_init() != 1 || f1_uart_clear() != 1 } {
            return None;
        }
        let mut link = Self {
            zero: now()?,
            captured: None,
            projection: None,
            received: 0,
            session: false,
            ap: false,
            prefix_us: None,
        };
        link.send(mode.request(), 499_999)?;
        let mut window = Window::new(mode);
        loop {
            let lower = link.elapsed()?;
            // SAFETY: sole consumer, raw errors remain latched.
            let sample = unsafe { f1_uart_read() };
            let upper = link.elapsed()?;
            if upper < lower {
                return None;
            }
            match sample {
                -2 if lower >= 500_000 => break,
                -2 => continue,
                0..=255 if upper < 500_000 => {
                    if mode == Mode::Inspect {
                        match link.received {
                            8..=39 => link.session |= sample != 0,
                            110 => link.ap = sample == 1,
                            _ => (),
                        }
                        link.received += 1;
                    }
                    window.byte(upper, sample as u8);
                }
                // A byte obtained after the boundary may have been queued
                // before it. Never infer a silent window from this case.
                _ => return None,
            }
        }
        link.captured = Some((window, link.elapsed()?));
        Some(link)
    }
}
impl StartIo for Wire {
    fn projection(&mut self) -> Option<[u8; 32]> {
        self.projection.take()
    }
    fn receive(&mut self, _: &[u8; 8], window: &mut Window) -> Option<u64> {
        let (captured, at) = self.captured.take()?;
        *window = captured;
        Some(at)
    }
    fn exchange(&mut self, sent: &[u8], reply: &mut [u8], deadline: u64) -> Option<u64> {
        // SAFETY: no unsolicited, stale or late input may precede the request.
        if unsafe { f1_uart_read() } != -2 {
            return None;
        }
        self.send(sent, deadline)?;
        for b in reply {
            loop {
                if self.elapsed()? > deadline {
                    return None;
                }
                // SAFETY: only this boot owner may consume UART0.
                match unsafe { f1_uart_read() } {
                    -2 => continue,
                    value @ 0..=255 => {
                        *b = value as u8;
                        break;
                    }
                    _ => return None,
                }
            }
        }
        // SAFETY: verify the boundary and sticky fault status.
        if unsafe { f1_uart_read() } != -2 {
            return None;
        }
        self.elapsed()
    }
}

/// # Safety
/// Once, before restore. Exclusive default flash, stable mappings, no UART
/// readers or emitters, and a quiet host until the eight-byte request.
pub unsafe fn check(pages: &mut [Page; 2], d: &mut Descriptor) -> Option<Admission> {
    // SAFETY: sole boot owner before all media clients and BLE.
    if unsafe { esp_flash_encryption_enabled() } {
        return None;
    }
    let mut media = unsafe { idf_flash::mount() }.ok()?;
    let journal = working(&Device, &mut pages[0])?;
    let w = journal.working.sha256;
    let v = Volume::load(&mut media, &mut pages[0]).ok()?;
    if v.board != idf_identity::factory_board()?
        || v.binding.target != [0; 24]
        || v.binding.database_generation != 0
        || v.binding.revision != 1
        || v.accounting_area.is_none()
    {
        return None;
    }
    let (generation, boot) = {
        let mut store = Store::mount(&mut media, FORMAT, v.instance, &mut pages[0], |root| {
            root[4] == 1
                && v.effective(root).is_some()
                && root[status::SIZE..batch::END].iter().all(|&b| b == 0)
        })
        .ok()?;
        let head = registration::check_lineage(&mut store, d, &mut pages[0]).ok()?;
        (store.generation(), head.boot)
    };
    let mut expected = None;
    let mode = if boot == 0 {
        if generation != 1
            || journal.operation != 0
            || journal.generation != 1
            || journal.working.slot != Slot::Zero
        {
            return None;
        }
        let [p, q] = &mut *pages;
        v.verify_initial(&mut media, p, q).ok()?;
        // Predict only the two mutations permitted on empty V. Never program
        // this scratch page. The reported digest comes from the live bank.
        p[32..40].copy_from_slice(&2u64.to_le_bytes());
        let at = 64 + batch::END + 32;
        p[at..at + 8].copy_from_slice(&1u64.to_le_bytes());
        p[60..64].fill(0);
        let crc = atomfast_core::afm::page_crc(p);
        p[60..64].copy_from_slice(&crc.to_le_bytes());
        expected = Some(Sha256::digest(&p[..]).into());
        Mode::Release
    } else {
        Mode::Inspect
    };
    // Read the pristine volume while flash ownership is exclusive. The
    // Release scan must finish before GET-REL starts the UART deadlines.
    let release = if mode == Mode::Release {
        Some(f1_baseline::verify(&mut media, v, pages)?)
    } else {
        None
    };
    if mode != Mode::Inspect { return None; }
    let mut wire = Wire::capture(mode)?;
    if wire.received != 0 { return None; }
    let mut plan = None;
    let first = if let Some(digests) = release {
        wire.projection = Some(digests.projection);
        Some(FirstBoot {
            identities: digests.banks,
            media: digests.media,
        })
    } else {
        if wire.received != 0 {
            if wire.received != 119 || !wire.session {
                return None;
            }
            let verified = project(&mut media, v, pages, d)?;
            if (verified.generation, verified.boot) != (generation, boot) {
                return None;
            }
            wire.projection = Some(verified.projection);
            expected = Some(verified.expected);
            plan = Some(verified);
        }
        None
    };
    let permit = f1_window::admit(
        Startup {
            working: w,
            selected: w,
            journal: w,
            board: v.board,
            instance: v.instance,
            generation,
            boot,
            first,
            ap_fixture: plan.is_some_and(|p| p.ap_eligible()),
        },
        &mut wire,
    )?;
    BENCH.store(true, core::sync::atomic::Ordering::Release);
    report(format_args!("OBS silent OK boot={}",boot));
    Some(Admission {
        journal,
        plan,
        wire,
        permit,
        volume: v,
        generation,
        boot: boot.checked_add(1)?,
        expected,
        working: w,
    })
}

pub enum Prepared {
    Ordinary(Observer<'static>),
    Silent(&'static mut [u8],u64,u64),
    Fixture(&'static mut [u8]),
}
pub struct Admission {
    journal: crate::update::Journal,
    plan: Option<Plan>,
    wire: Wire,
    permit: f1_window::Permit,
    volume: Volume,
    generation: u64,
    boot: u64,
    expected: Option<[u8; 32]>,
    working: [u8; 32],
}
impl Admission {
    pub fn journal(&self) -> crate::update::Journal {
        self.journal
    }
    pub fn prepare(&self, ring: &'static mut [u8]) -> Option<Prepared> {
        if !self.current(self.volume) || ring.len() != crate::f1_observer::RING_BYTES {
            return None;
        }
        if self.wire.ap {
            return self.plan?.ap_eligible().then_some(Prepared::Fixture(ring));
        }
        if self.wire.received==0 && self.plan.is_none() && self.expected.is_none() && self.boot>1 {
            return Some(Prepared::Silent(ring,self.generation,self.boot));
        }
        let mut observer = Observer::new(ring, self.volume.instance, self.boot, self.generation)?;
        observer
            .set_board(self.volume.board)
            .then_some(Prepared::Ordinary(observer))
    }
    pub fn current(&self, volume: Volume) -> bool {
        self.volume == volume
            && (self.expected.is_none() || self.wire.elapsed().is_some_and(|t| t <= 5_500_000))
    }
    pub fn finish<'b>(
        self,
        owner: &mut Owner<'b>,
        descriptor: &mut Descriptor,
        page: &mut Page,
        obs: Prepared,
        tx: &mut [u8; TX_BYTES],
        start: &mut dyn FnMut(&mut Owner<'b>, &mut Page) -> bool,
    ) -> Option<()> {
        let first = self.boot == 1;
        let mut io = Registered {
            plan: self.plan,
            wire: self.wire,
            owner,
            descriptor,
            page,
            obs: Some(obs),
            tx,
            start,
            volume: self.volume,
            expected: self.expected,
            working: self.working,
        };
        let view = self.permit.registered(&mut io).or_else(||{report(format_args!("FAIL registered"));None})?;
        if !first {
            match view {
                View::Afo1 => io.enable().or_else(||{report(format_args!("FAIL observer"));None})?,
                View::F1ap => io.enable_ap()?,
            }
            if io.plan.is_some() && io.wire.elapsed()? > 5_500_000 {
                return None;
            }
            if !(io.start)(io.owner, io.page) && io.plan.is_some() {
                return None;
            }
        }
        Some(())
    }
}
struct Registered<'a, 'b> {
    wire: Wire,
    owner: &'a mut Owner<'b>,
    descriptor: &'a mut Descriptor,
    page: &'a mut Page,
    obs: Option<Prepared>,
    plan: Option<Plan>,
    tx: &'a mut [u8; TX_BYTES],
    start: &'a mut dyn FnMut(&mut Owner<'b>, &mut Page) -> bool,
    volume: Volume,
    expected: Option<[u8; 32]>,
    working: [u8; 32],
}
impl Registered<'_, '_> {
    fn enable_ap(&mut self) -> Option<()> {
        let Prepared::Fixture(buf) = self.obs.take()? else {
            return None;
        };
        let plan = self.plan?;
        let a = self.owner.active()?;
        if !plan.ap_eligible() || Some(a) != plan.config || !self.wire.session || !self.wire.ap {
            return None;
        }
        let device = a.peer?.device();
        let config = a.generation;
        let (source_id, source_revision) = self
            .owner
            .journal
            .instrument(device, config, self.page)
            .ok()?;
        let request = crate::catalog::Source {
            device,
            source_id,
            source_revision,
            config_revision: config,
            dictionary_revision: 1,
        };
        let dictionary = self
            .owner
            .journal
            .local_revision(
                request,
                crate::manifest::EVENT_DICTIONARY,
                self.descriptor,
                self.page,
            )
            .ok()?;
        let base = crate::f1_ap::Base {
            boot: self.owner.boot(),
            prefix_us: self.wire.prefix_us?,
            generation: self.owner.journal.generation(),
            order: plan.limit,
            event_seq: 0,
            dictionary,
            config,
            instance: self.volume.instance,
            board: self.volume.board,
            approved: self.wire.ap && self.wire.session,
            empty: plan.limit == 0,
            bound: a.selection.device == Some(device),
            verified: self.transition(3).is_some(),
        };
        crate::f1_ap::Ap::new(buf, base)
            .is_some_and(crate::f1_ap::live::install)
            .then_some(())
    }
    fn enable(&mut self) -> Option<()> {
        let mut obs=match self.obs.take()? {
            Prepared::Ordinary(obs)=>obs,
            Prepared::Silent(ring,admitted,boot)=>{
                let base=self.owner.journal.observer_base(admitted,boot).or_else(||{report(format_args!("FAIL generation"));None})?;
                report(format_args!("RECOVERY mount={} preboot={} current={}",admitted,base,self.owner.journal.generation()));
                let mut o=Observer::new(ring,self.volume.instance,boot,base)?;
                if !o.set_board(self.volume.board) {return None;}
                o
            }
            _=>return None
        };
        if !obs.enable(self.owner.journal.generation()) || !crate::f1_observer::live::install(obs) {
            return None;
        }
        let start = now()?;
        let mut finished = None;
        let n = crate::f1_observer::live::page(0, 0, start, self.tx, || {
            finished = now();
            (finished.unwrap_or(0), self.owner.journal.generation())
        })
        .ok()?;
        (n == 128 && finished? >= start).then_some(())
    }
}
impl StartIo for Registered<'_, '_> {
    fn projection(&mut self) -> Option<[u8; 32]> {
        None
    }
    fn receive(&mut self, _: &[u8; 8], _: &mut Window) -> Option<u64> {
        None
    }
    fn exchange(&mut self, sent: &[u8], reply: &mut [u8], end: u64) -> Option<u64> {
        self.wire.exchange(sent, reply, end)
    }
}
impl RegisteredIo for Registered<'_, '_> {
    fn boot_readback(&mut self) -> Option<u64> {
        if self.owner.journal.instance() != self.volume.instance
            || Volume::load(self.owner.journal.settings_media(), self.page).ok()? != self.volume
        {
            return None;
        }
        self.owner
            .journal
            .registered_page(self.descriptor, self.page)
    }
    fn transition(&mut self, code: u8) -> Option<Transition> {
        if let Some(plan) = self.plan {
            if self.owner.active() != plan.config {
                return None;
            }
            let boot = self.boot_readback()?;
            let head = registration::read(self.descriptor, self.volume.instance)?;
            let root = Sha256::digest(&self.page[..]).into();
            return plan.transition(
                code,
                boot,
                self.owner.journal.generation(),
                head.order,
                root,
            );
        }
        let old = match code {
            1 => 1,
            3 => 2,
            _ => return None,
        };
        if self.boot_readback()? != 1 || self.owner.journal.generation() != 2 {
            return None;
        }
        let root: [u8; 32] = Sha256::digest(&self.page[..]).into();
        (root == self.expected?).then_some(Transition {
            old,
            new: 2,
            limit: 0,
            root,
        })
    }
    fn send_base_c(&mut self, frame: &[u8; 133], end: u64) -> Option<u64> {
        // SAFETY: still the only UART owner. BASE-C has no reply.
        if unsafe { f1_uart_read() } != -2 {
            return None;
        }
        self.wire.send(frame, end)?;
        if frame[92] == 3 {
            self.wire.prefix_us = Some(now()?);
        }
        if unsafe { f1_uart_read() } != -2 {
            return None;
        }
        self.wire.elapsed()
    }
    fn ready_deadline(&mut self) -> Option<u64> {
        if self.transition(3).is_none() {
            return None;
        }
        self.enable()?;
        if !(self.start)(self.owner, self.page)
            || working(&Device, self.page)?.working.sha256 != self.working
            || self.transition(3).is_none()
        {
            return None;
        }
        // The PC times the whole boot including S1. Reserve the entire
        // permitted 500 ms before the UART request for a conservative cap.
        Some(39_500_000)
    }
}

// Diagnostic clone only. Called by the sole application task after the
// silent registered window. Never reads UART or transmits binary responses.
static BENCH:core::sync::atomic::AtomicBool=core::sync::atomic::AtomicBool::new(false);
pub const PEER: [u8; 6] = *include_bytes!(env!("AF_F1_PEER_FILE"));
pub fn report(args:core::fmt::Arguments<'_>) {
    write_report(args, 20000);
}
#[cfg(feature = "f1-local")]
pub(crate) fn try_report(args:core::fmt::Arguments<'_>) {
    // SAFETY: the normal bench UART has already been initialized. Only
    // sample FIFO state; drop this optional line rather than wait for space.
    if BENCH.load(core::sync::atomic::Ordering::Acquire) && unsafe { f1_uart_idle() } == 1 {
        write_report(args, 1);
    }
}
fn write_report(args:core::fmt::Arguments<'_>, attempts:usize) {
    if !BENCH.load(core::sync::atomic::Ordering::Acquire) {return;}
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
