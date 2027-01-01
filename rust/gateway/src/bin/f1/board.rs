//! F02: sole service owner after authenticated fixture boot. The PC must
//! verify all five staged objects before allowing the fixture to start.
use super::*;
use atomfast_gateway::{
    f1_pins,
    idf_access::Access,
    idf_flash, idf_identity, idf_start,
    provision::Mode,
    rom_verify::{Candidate, Evidence, RomSdk, WorkingPin},
    s1,
    signed_stream::SignedStream,
    target_s3::Chip,
    update::{
        log,
        upload::{Authenticated, Verifier},
    },
};
use esp_idf_sys as sys;
use std::ptr;

const WORK: Option<Hash> = match option_env!("AF_F1_WORK_SHA256") {
    Some(hex) => Some(f1_pins::parse(hex)),
    None => None,
};
unsafe extern "C" {
    fn esp_flash_encryption_enabled() -> bool;
    fn f1_uart_init() -> i32;
    fn f1_uart_read() -> i32;
    fn f1_uart_write(byte: u8) -> i32;
    fn f1_uart_idle() -> i32;
    fn f1_uart_clear() -> i32;
}
struct NoUpload;
impl Evidence for NoUpload {
    fn collect(self, _: Candidate<'_>) -> Option<Authenticated> {
        None
    }
}
struct Port;
// SAFETY: the only Port is used after a successful f1_uart_init and
// clear. The dedicated F1 FIFO owner has no console or driver peers.
impl wire::Io for Port {
    fn now(&mut self) -> i64 {
        unsafe { sys::esp_timer_get_time() }
    }
    fn read(&mut self) -> i32 {
        unsafe { f1_uart_read() }
    }
    fn write(&mut self, byte: u8) -> i32 {
        unsafe { f1_uart_write(byte) }
    }
    fn idle(&mut self) -> bool {
        unsafe { f1_uart_idle() == 1 }
    }
    fn wait(&mut self) {
        unsafe { sys::vTaskDelay(1) }
    }
}
struct Service {
    wire: wire::Wire<Port>,
    nvs: Hash,
    length: usize,
    work: Hash,
}

fn read(at: u32, buf: &mut Page) -> Option<()> {
    // SAFETY: all ranges are word-aligned sectors from the inspected S1 map.
    (unsafe { sys::esp_flash_read(ptr::null_mut(), buf.as_mut_ptr().cast(), at, PAGE as u32) }
        == sys::ESP_OK)
        .then_some(())
}

fn nvs(p: &mut Page) -> Option<Hash> {
    let part = s1::expected(0)?;
    let mut h = Sha256::new();
    for off in (0..part.bytes).step_by(PAGE) {
        read(part.base + off, p)?;
        h.update(&p[..]);
    }
    p.fill(0);
    Some(h.finalize().into())
}
impl Service {
    fn installed(&self, p: &mut Page) -> Option<()> {
        let slot = s1::expected(10)?;
        let service = s1::expected(11)?;
        // SAFETY: the boot owner prohibits mapping changes. As in live_s1,
        // translate an SDK code address without invoking an asserting getter.
        let pc = u32::try_from(unsafe {
            sys::spi_flash_cache2phys(sys::esp_ota_get_running_partition as *const _)
        })
        .ok()?;
        if !(service.base..service.base + service.bytes).contains(&pc)
            || self.length > slot.bytes as usize
        {
            return None;
        }
        let mut w = SignedStream::new(self.length, RomSdk::<WorkingPin, _>::new(NoUpload))?;
        for i in 0..self.length / PAGE {
            read(slot.base + (i * PAGE) as u32, p)?;
            if !w.feed(i, p) {
                return None;
            }
        }
        (w.verified_install(Chip::read())? == self.work).then_some(())
    }
}
impl log::Pages for Service {
    fn read(&self, at: u32, buf: &mut [u8]) -> bool {
        let Some(ota) = s1::expected(2) else {
            return false;
        };
        let Some(end) = at.checked_add(buf.len() as u32) else {
            return false;
        };
        if !(at >= ota.base && end <= ota.base + ota.bytes || at >= log::BASE && end <= log::END) {
            return false;
        }
        // SAFETY: this read is confined to the authenticated static S1 selector or journal.
        unsafe {
            sys::esp_flash_read(
                ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                at,
                buf.len() as u32,
            ) == sys::ESP_OK
        }
    }
    fn erase_sector(&mut self, at: u32) -> bool {
        // initialize asks for an erased sector. F02 may only confirm an
        // already erased first sector. There is no physical erase here.
        let mut part = [0; 128];
        Self::WRITES
            && at == log::BASE
            && (0..PAGE)
                .step_by(128)
                .all(|i| self.read(at + i as u32, &mut part) && part == [255; 128])
    }
    fn program(&mut self, at: u32, data: &[u8]) -> bool {
        if !Self::WRITES || !short_write(at, data, self.work()) {
            return false;
        }
        #[cfg(af_f1_stage_writer)]
        {
            self.stage_program(at, data)
        }
        #[cfg(not(af_f1_stage_writer))]
        {
            false
        }
    }
}
#[cfg(af_f1_stage_writer)]
impl Service {
    #[inline(never)]
    fn stage_program(&mut self, at: u32, data: &[u8]) -> bool {
        use log::Pages;
        let mut buf = [0; 128];
        let span = &mut buf[..data.len()];
        if !self.read(at, span) || span.iter().any(|&x| x != 255) || !self.boundary() {
            return false;
        }
        // SAFETY: exclusive S1 owner. The only possible destinations are
        // the first OTA entry, journal record zero and its commit seal.
        let rc = unsafe {
            sys::esp_flash_write(ptr::null_mut(), data.as_ptr().cast(), at, data.len() as u32)
        };
        rc == sys::ESP_OK && self.read(at, span) && span == data
    }
}
impl Link for Service {
    #[cfg(af_f1_stage_writer)]
    const WRITES: bool = true;
    fn work(&self) -> Image {
        Image {
            slot: Slot::Zero,
            sha256: self.work,
        }
    }
    fn guard(&mut self, p: &mut Page) -> Option<Board> {
        let mut access = Access::default();
        access.load()?;
        if access.install_mode() != Some(Mode::Fresh) || nvs(p)? != self.nvs {
            return None;
        }
        self.installed(p)?;
        idf_identity::factory_board()
    }
    fn fresh(&mut self) -> Option<Volume> {
        // SAFETY: only after S0 preflight with continuous controller entropy.
        unsafe { idf_identity::fresh(&[]) }
    }
    fn nonce(&mut self) -> Option<Hash> {
        // SAFETY: service owns the controller, with modem sleep disabled.
        unsafe { idf_identity::random() }
    }
    fn send(&mut self, bytes: &[u8]) -> Option<()> {
        self.wire.send(bytes)
    }
    fn receive(&mut self, bytes: &mut [u8]) -> Option<()> {
        self.wire.receive(bytes)
    }
    fn boundary(&mut self) -> bool {
        self.wire.boundary()
    }
}

pub(crate) fn run() -> Option<()> {
    let length = option_env!("AF_F1_WORK_BYTES")?.parse().ok()?;
    let work = WORK?;
    // SAFETY: only the fixture boot path calls run. S1 is static and all
    // media and controller access belongs to this task for its lifetime.
    let mut media = unsafe {
        if esp_flash_encryption_enabled() {
            return None;
        }
        idf_flash::mount().ok()?
    };
    // SAFETY: one boot-lifetime, aligned, internal allocation for two pages.
    let pages = unsafe {
        sys::heap_caps_calloc(
            1,
            core::mem::size_of::<Pair>(),
            sys::MALLOC_CAP_INTERNAL | sys::MALLOC_CAP_8BIT,
        )
        .cast::<Pair>()
        .as_mut()?
    };
    let mut service = Service {
        wire: wire::Wire::new(Port),
        nvs: nvs(&mut pages[0])?,
        length,
        work,
    };
    service.installed(&mut pages[0])?;
    // SAFETY: verified isolated service startup, no application network or
    // acquisition tasks. UART0 is reserved exclusively for binary traffic.
    unsafe {
        sys::esp_log_level_set(c"*".as_ptr(), 0);
        if f1_uart_init() != 1 {
            return None;
        }
        idf_start::installation_entropy().ok()?;
        if f1_uart_clear() != 1 {
            return None;
        }
    }
    loop {
        let result = attempt(&mut media, &mut service, pages);
        for page in pages.iter_mut() {
            page.fill(0);
        }
        result?;
    }
}
