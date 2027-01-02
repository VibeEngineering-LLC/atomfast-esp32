//! M1 local acquisition application. A normal boot cannot install or erase
//! a journal. Initial installation belongs to the separate service workflow.
#[cfg(target_os = "espidf")]
mod description;
#[cfg(any(feature = "f1-install", feature = "f1-fixture"))]
compile_error!("service features cannot build the working gateway");
#[cfg(not(feature = "f1-local"))]
#[cfg(any(test, all(target_os = "espidf", feature = "m1cp-test-w")))]
mod m1cp_test_w;
#[cfg(target_os = "espidf")]
const IMAGE_NAME: &str = atomfast_gateway::update::upload::PROFILE;
#[cfg(not(target_os = "espidf"))]
fn main() {}

#[cfg(target_os = "espidf")]
fn main() {
    esp_idf_sys::link_patches();
    // SAFETY: the application is the sole owner of the default partition
    // table, radio and network. Deployment requires board qualification.
    if let Err(reason) = unsafe { board::run() } {
        atomfast_gateway::idf_f1_start::report(format_args!("STOP {reason}"));
        std::eprintln!("M1 stopped: {reason}")
    }
}

#[cfg(target_os = "espidf")]
mod board {
    use atomfast_core::afm::Page;
    use atomfast_gateway::idf_f1_start::report;
    #[cfg(not(feature = "f1-local"))]
    use atomfast_gateway::afm_store::batch;
    use atomfast_gateway::{
        afm_store::{status, Descriptor},
        http::System,
        idf_access::Access,
        idf_identity,
        idf_service::{Network, Work},
        idf_start, memory,
        placement::{PageSummary, PAGES},
        runtime::LocalProfile,
        settings,
        transport::Buffers,
    };
    use core::mem::{align_of, size_of};
    use esp_idf_sys as sys;
    use std::time::Duration;
    type Fault = &'static str;
    /// SAFETY: T must admit the all-zero bit pattern. Each allocation is
    /// uniquely owned until reset; no stack-sized temporaries are created.
    unsafe fn zero<T>(caps: u32) -> Result<&'static mut T, Fault> {
        let ptr = unsafe {
            sys::heap_caps_aligned_calloc(
                align_of::<T>().max(8),
                1,
                size_of::<T>(),
                caps | sys::MALLOC_CAP_8BIT,
            )
        };
        unsafe { ptr.cast::<T>().as_mut() }.ok_or("memory")
    }
    fn now() -> Result<u64, Fault> {
        // SAFETY: ESP-IDF starts the monotonic timer before entering main.
        u64::try_from(unsafe { sys::esp_timer_get_time() }).map_err(|_| "clock")
    }
    // Observer posts generation-checked requests. It cannot touch the journal, call the radio
    // driver, acknowledge recovery or authorize a reboot.
    fn observe(boot: u64, start: u64) -> bool {
        use atomfast_gateway::supervisor::{Monitor, Prior, Report, Unit, PROGRESS};
        // Private boot slot, initialized before spawning. try_lock once
        // per side, no contending user or locking in the sampling loop.
        type State = (Monitor, Option<Report>, memory::Interval, Option<u64>, u64);
        static STATE: std::sync::Mutex<Option<State>> = std::sync::Mutex::new(None);
        let Ok(mut slot) = STATE.try_lock() else {
            std::eprintln!("M1 observer unavailable");
            return false;
        };
        *slot = Some((
            Monitor::new(boot, start, PROGRESS.snapshot(), Prior::BootClock),
            None,
            memory::Interval(start),
            None,
            boot,
        ));
        drop(slot);
        let started = std::thread::Builder::new().stack_size(memory::OBSERVER_STACK).spawn(|| {
            let Ok(mut slot) = STATE.try_lock() else {
                std::eprintln!("M1 observer unavailable");
                return;
            };
            let Some((monitor, report, sample, last_notice, boot)) = slot.as_mut() else { return };
            loop {
                std::thread::sleep(Duration::from_millis(100));
                let Ok(at) = now() else {
                    std::eprintln!("M1 observer clock unavailable");
                    return;
                };
                *report = monitor.observe_board(at);
                let Some(r) = report.as_ref() else { continue };
                if r.gap {
                    std::eprintln!("M1 observer gap boot={boot} at_us={at}");
                }
                let Some((activity, since)) = &r.operation else { continue };
                if let Some(reason) = r.inhibit {
                    if last_notice.is_none_or(|last| at.saturating_sub(last) >= 30_000_000) {
                        *last_notice = Some(at);
                        std::eprintln!("M1 diagnostic boot={boot} at_us={at} automatic_restart=blocked reason={reason:?} observed={activity:?} observed_since_us={since}");
                    }
                }
                if let Some(outage) = &r.outage {
                    std::eprintln!("M1 common stall boot={boot} at_us={at} status={outage:?} observed={activity:?} observed_since_us={since} cause=unknown");
                }
                for (i, unit) in Unit::ALL.into_iter().enumerate() {
                    if r.local[i].is_some() {
                        std::eprintln!("M1 stalled boot={boot} unit={unit:?} at_us={at} observed={activity:?} observed_since_us={since} cause=unknown");
                    }
                    if let Some((last, back)) = &r.recovered[i] {
                        std::eprintln!("M1 progress resumed boot={boot} unit={unit:?} last_us={last} back_us={back}");
                    }
                }
                if sample.due(at) {
                    memory::observer_sample(at);
                }
            }
        });
        if started.is_err() {
            std::eprintln!("M1 observer unavailable");
        }
        started.is_ok()
    }
    pub unsafe fn run() -> Result<(), Fault> {
        let ext = sys::MALLOC_CAP_SPIRAM;
        let internal = sys::MALLOC_CAP_INTERNAL;
        // SAFETY: these fixed arrays contain only bytes, unsigned integers
        // and bools (zero means false). External memory is mandatory.
        let pages = unsafe { zero::<[PageSummary; PAGES]>(ext) }?;
        #[cfg(feature = "f1")]
        let pair = unsafe { zero::<[Page; 2]>(internal) }?;
        #[cfg(not(feature = "f1"))]
        let (page, statuses) = (unsafe { zero::<Page>(internal) }?, unsafe {
            zero::<Page>(internal)
        }?);
        let descriptor = unsafe { zero::<Descriptor>(ext) }?;
        #[cfg(feature = "f1")]
        use atomfast_gateway::f1_observer::{RING_BYTES, TX_BYTES};
        #[cfg(feature = "f1")]
        let (mut admission, observer, tx) = unsafe {
            // SAFETY: byte arrays in dedicated PSRAM, sole boot owner before all writers.
            let ring = zero::<[u8; RING_BYTES]>(ext)?;
            let tx = zero::<[u8; TX_BYTES]>(ext)?;
            let admission =
                atomfast_gateway::idf_f1_start::check(pair, descriptor).ok_or("F1 startup")?;
            let observer = ring;
            (admission, observer, tx)
        };
        #[cfg(feature = "f1")]
        let [page, statuses] = pair;
        let mut work = Work {
            descriptor,
            page,
            statuses,
            scratch: unsafe { zero::<[u8; settings::CAPACITY]>(ext) }?,
        };
        // SAFETY: single boot owner, no other code can access the chip or BLE.
        report(format_args!("stack start"));
        let mut startup = unsafe { idf_start::restore(work.page) }.map_err(|e| {
            report(format_args!("restore error {e:?}")); "restore"
        })?;
        report(format_args!("stack ready"));
        #[cfg(not(feature = "f1"))]
        let volume = startup.installed(work.page).map_err(|_| "installation")?;
        #[cfg(feature = "f1")]
        // SAFETY: exclusive boot owner, continuous BLE entropy since restore.
        let volume = unsafe { admission.provision(&mut startup, work.descriptor, work.page) }
            .ok_or("F1 installation")?;
        // SAFETY: Pair contains bytes. Patch contains integers, bools and
        // repr(u8) State whose zero discriminant denotes Empty.
        #[cfg(not(feature = "f1-local"))]
        let delivery = batch::BootBuffers {
            pair: unsafe { zero::<batch::Pair>(ext) }?,
            patches: unsafe { zero::<[status::Patch; 64]>(ext) }?,
        };
        #[cfg(not(feature = "f1-local"))]
        let mut owner = startup
            .open_local_with_delivery(
                volume,
                pages,
                work.descriptor,
                work.statuses,
                work.page,
                Some(batch::BootBuffers {
                    pair: delivery.pair,
                    patches: delivery.patches,
                }),
            )
            .map_err(|_| "journal")?;
        #[cfg(feature = "f1-local")]
        let mut owner = startup
            .open_local(volume, pages, work.descriptor, work.statuses, work.page)
            .map_err(|_| "journal requires service")?;
        #[cfg(feature = "f1")]
        {
            // SAFETY: the sole journal owner retains this byte pool throughout the boot.
            let pool = unsafe { zero::<[u8; atomfast_gateway::cold::history_cut::POOL]>(ext) }?;
            if !owner.attach_history_pool(pool, volume.board) {
                return Err("history pool");
            }
        }
        // SAFETY: zero is valid for Segment counters and false flags.
        let trail = unsafe {
            zero::<
                [atomfast_core::measurement::Segment;
                    atomfast_gateway::afm_store::measure_store::checkpoint::MAX_SEGMENTS],
            >(ext)
        }?;
        if !owner.attach_segments(trail) {
            return Err("measurements");
        }
        report(format_args!("journal ready"));
        owner.bench_history(work.page)?;
        let mut access = Access::default();
        let storage = &mut access;
        let launch = |owner: &mut atomfast_gateway::idf_service::Owner<'_>, page: &mut Page| {
            // Keep the long-lived network state off the acquisition stack.
            // Reserve one slot before starting Wi-Fi. On allocation failure
            // remain offline, with no partially started network to unwind.
            let mut slot = std::vec::Vec::new();
            slot.try_reserve_exact(1).ok()?;
            let access = storage;
            #[cfg(not(feature = "f1"))]
            let (ap, basic) = access.load()?;
            // SAFETY: boot-only initialization, radio stays on. All-zero
            // receive/transmit buffers and settings bytes are valid.
            unsafe {
                let nonce = idf_identity::random::<16>()?;
                let buffers = zero::<Buffers>(ext).ok()?;
                let boot = zero::<[u8; settings::CAPACITY]>(ext).ok()?;
                #[cfg(feature = "f1")]
                let (ap, basic) = access.portable(matches!(
                    owner.station(boot, page).ok()?, atomfast_gateway::wifi_record::Saved::Verified(_)
                ))?;
                slot.push(
                    Network::start(
                        now().ok()?,
                        owner,
                        boot,
                        page,
                        ap,
                        buffers,
                        basic,
                        nonce,
                        #[cfg(not(feature = "f1-local"))]
                        delivery,
                        #[cfg(not(feature = "f1-local"))]
                        zero::<[[u8; 1024]; 2]>(ext).ok()?,
                        #[cfg(not(feature = "f1-local"))]
                        zero::<[[u8; 2944]; 2]>(ext).ok()?,
                    )
                    .ok()?,
                );
                Some(slot)
            }
        };
        #[cfg(not(feature = "f1"))]
        let mut network = launch(&mut owner, work.page);
        #[cfg(feature = "f1")]
        let mut network = None;
        #[cfg(feature = "f1")]
        {
            let mut launch = Some(launch);
            admission
                .finish(
                    &mut owner,
                    work.descriptor,
                    work.page,
                    work.scratch,
                    observer,
                    tx,
                    &mut |owner, page| {
                        let Some(run) = launch.take() else {
                            return false;
                        };
                        network = run(owner, page);
                        let Ok(start) = now() else { return false };
                        observe(owner.boot(), start) && network.is_some()
                    },
                )
                .ok_or("F1 readback")?;
        }
        #[cfg(feature = "f1")]
        if let Some(net) = network.as_mut().and_then(|slots| slots.first_mut()) {
            net.attach_observer(tx);
        }
        if network.is_none() {
            std::eprintln!("M1 offline")
        }
        let system = System {
            wifi_connected: false,
            setup_active: false,
            setup_closing: false,
            ble_ready: true,
            session: 0,
            boot_count: owner.boot(),
            fs_mounted: false,
            fs_mount_failed: false,
            fs_mount_err: 0,
        };
        // Local raw placement is independent of the measurement pages. S1 separates
        // its protected reserve from the placement capacity.
        let profile = LocalProfile {
            first_dictionary: 1,
            event_dictionary: atomfast_gateway::manifest::EVENT_DICTIONARY,
            targets: [status::SLOTS as u32, 0, 0],
        };
        let start = now()?;
        #[cfg(not(feature = "f1"))]
        observe(owner.boot(), start);
        let mut sample = memory::Interval(start);
        report(format_args!("startup done network={}",network.is_some()));
        let mut scan=0;
        let mut failed = false;
        loop {
            #[cfg(feature = "f1")]
            atomfast_gateway::f1_observer::live::tick(now()?);
            let records = owner.local_records();
            let at = now()?;
            owner.bench(at,&mut scan)?;
            let outcome = atomfast_gateway::idf_service::turn(
                at,
                &mut owner,
                network.as_mut().and_then(|slot| slot.first_mut()),
                system,
                records,
                profile,
                &mut work,
            )
            .map_err(|e| {report(format_args!("turn error {:?}",core::mem::discriminant(&e))); "acquisition"})?;
            if outcome.network.is_err() && !failed {
                report(format_args!("network error"));
                std::eprintln!("M1 network error")
            }
            failed = outcome.network.is_err();
            if outcome.restart_requested && owner.drain_for_restart() {
                // SAFETY: HTTP reply drained, no outstanding journal handoff,
                // and BLE release observed before restarting.
                unsafe { sys::esp_restart() }
            }
            if sample.ready(at) {
                if let Some(end) = now().ok().filter(|&t| sample.due(t)) {
                    memory::main_sample(end);
                }
            }
            // A history chunk or confirmed STA transfer made progress.
            // Give the scheduler one tick before the next full acquisition turn.
            // usleep(10 ms) may wait for a second tick at 100 Hz.
            #[cfg(feature = "f1-local")]
            if !failed && !outcome.restart_requested
                && network.as_ref().and_then(|slot| slot.first()).is_some_and(Network::short_turn)
            {
                // SAFETY: running main task, scheduler active, outside critical sections.
                unsafe { sys::vTaskDelay(1) }
                continue;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
