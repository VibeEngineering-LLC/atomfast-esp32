//! Offline linker check only. Never initialize or access hardware here.
//! Passing function addresses through black_box retains their native imports.
#[cfg(target_os = "espidf")]
fn main() {
    use atomfast_gateway::{discovery::Gateway, idf_scan::Gap};
    use atomfast_gateway::{idf_flash::Chip, placement::Directory};
    use atomfast_gateway::{idf_gatt::radio::Radio, idf_start, radio_task::Task};
    esp_idf_sys::link_patches();
    let _ = core::hint::black_box(atomfast_gateway::idf_identity::fresh as *const ());
    let _ = core::hint::black_box(
        atomfast_gateway::volume::Volume::resume_install::<Chip> as *const (),
    );
    let _ = core::hint::black_box(
        atomfast_gateway::runtime::Owner::<Radio, Gap, Chip>::open_local as *const (),
    );
    let _ = core::hint::black_box(atomfast_gateway::volume::Volume::prepare::<Chip> as *const ());
    let _ = core::hint::black_box(atomfast_gateway::idf_service::Network::start as *const ());
    let _ = core::hint::black_box(atomfast_gateway::idf_service::turn as *const ());
    let _ = core::hint::black_box(
        atomfast_gateway::runtime::Running::<Radio, Gap, Chip>::station as *const (),
    );
    let _ = core::hint::black_box(atomfast_gateway::transport::Server::restart_due as *const ());
    let _ = core::hint::black_box(atomfast_gateway::idf_wifi::State::apply as *const ());
    let _ = core::hint::black_box(atomfast_gateway::transport::Server::local as *const ());
    let _ = core::hint::black_box(atomfast_gateway::idf_wifi::Wifi::start as *const ());
    let _ = core::hint::black_box(atomfast_gateway::idf_wifi::Wifi::poll as *const ());
    let _ = core::hint::black_box(atomfast_gateway::transport::Server::bind as *const ());
    let _ = core::hint::black_box(
        atomfast_gateway::transport::Server::turn::<Radio, Gap, Chip> as *const (),
    );
    let _ = core::hint::black_box(
        atomfast_gateway::runtime::Running::<Radio, Gap, Chip>::http as *const (),
    );
    let _ = core::hint::black_box(
        atomfast_gateway::runtime::Running::<Radio, Gap, Chip>::cycle as *const (),
    );
    let _ = core::hint::black_box(
        atomfast_gateway::cold::Journal::<Chip>::append_event::<
            fn(&atomfast_core::afm::Slot, u64) -> bool,
        > as *const (),
    );
    let _ = core::hint::black_box(publish_refinement as *const ());
    let _ = core::hint::black_box(atomfast_gateway::cold::Journal::<Chip>::save_clock as *const ());
    let _ = core::hint::black_box(
        atomfast_gateway::afm_store::Store::<Chip>::project_time as *const (),
    );
    let _ = core::hint::black_box(cold_start as *const ());
    let _ = core::hint::black_box(
        atomfast_gateway::runtime::Running::<Radio, Gap, Chip>::turn as *const (),
    );
    let _ = core::hint::black_box(Directory::rebuild::<Chip> as *const ());
    let _ = core::hint::black_box(Directory::reserve_raw::<Chip> as *const ());
    let _ = core::hint::black_box(publish as *const ());

    let _ = core::hint::black_box(Gateway::<Radio, Gap>::post as *const ());
    let _ = core::hint::black_box(atomfast_gateway::discovery::Reply::body as *const ());
    let _ = core::hint::black_box(Gateway::<Radio, Gap>::render_candidates as *const ());
    let _ = core::hint::black_box(Gateway::<Radio, Gap>::choose as *const ());
    let _ = core::hint::black_box(Gateway::<Radio, Gap>::begin as *const ());
    let _ = core::hint::black_box(Gateway::<Radio, Gap>::poll as *const ());
    let _ = core::hint::black_box(idf_start::start as *const ());
    let _ = core::hint::black_box(idf_start::restore as *const ());
    let _ = core::hint::black_box(Task::<Radio>::poll as *const ());
}
#[cfg(not(target_os = "espidf"))]
fn main() {}

#[cfg(target_os = "espidf")]
fn publish(
    write: &atomfast_gateway::placement::Write<'_>,
    directory: &mut atomfast_gateway::placement::Directory<'_>,
    task: &mut atomfast_gateway::radio_task::Task<atomfast_gateway::idf_gatt::radio::Radio>,
    store: &mut atomfast_gateway::afm_store::Store<'_, atomfast_gateway::idf_flash::Chip>,
    buf: &mut atomfast_core::afm::Page,
    verify: fn(&atomfast_gateway::afm_store::Descriptor) -> bool,
) -> bool {
    write.persist(directory, task, store, buf, verify).is_ok()
}

#[cfg(target_os = "espidf")]
fn cold_start(
    owner: &mut atomfast_gateway::idf_start::Runtime,
    fmt: atomfast_core::afm::Format,
    instance: [u8; 24],
    binding: atomfast_gateway::afm_store::status::Binding,
    pages: &mut [atomfast_gateway::placement::PageSummary],
    d: &mut atomfast_gateway::afm_store::Descriptor,
    statuses: &mut atomfast_core::afm::Page,
    buf: &mut atomfast_core::afm::Page,
    verify: fn(&atomfast_gateway::afm_store::Descriptor) -> bool,
    check: fn(&atomfast_core::afm::Slot) -> bool,
) -> Option<u64> {
    owner
        .open(
            fmt, instance, binding, pages, d, statuses, buf, verify, check,
        )
        .ok()
        .map(|v| v.boot())
}

#[cfg(target_os = "espidf")]
fn publish_refinement(
    journal: &mut atomfast_gateway::cold::Journal<atomfast_gateway::idf_flash::Chip>,
    r: &atomfast_gateway::placement::Reservation,
    idx: usize,
    b: &atomfast_core::afm::Slot,
    clock: u32,
    d: &mut atomfast_gateway::afm_store::Descriptor,
    buf: &mut atomfast_core::afm::Page,
    dependencies: fn(
        &mut [u8],
        &atomfast_core::afm::Slot,
        Option<&atomfast_core::afm::Slot>,
        atomfast_gateway::placement::Reason,
    ) -> bool,
    verify: fn(&atomfast_gateway::afm_store::Descriptor) -> bool,
) -> bool {
    journal
        .refine_raw(r, idx, b, clock, d, buf, dependencies, verify)
        .is_ok()
}
