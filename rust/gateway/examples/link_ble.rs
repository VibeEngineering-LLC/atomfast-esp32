//! Offline linker check only. Never initialize or access hardware here.
//! Passing function addresses through black_box retains their native imports.
#[cfg(target_os = "espidf")]
fn main() {
    use atomfast_gateway::{discovery::Gateway, idf_scan::Gap};
    use atomfast_gateway::{idf_flash::Chip, placement::Directory};
    use atomfast_gateway::{idf_gatt::radio::Radio, idf_start, radio_task::Task};
    esp_idf_sys::link_patches();
    let _ = core::hint::black_box(Directory::rebuild::<Chip> as *const ());
    let _ = core::hint::black_box(Directory::reserve_raw::<Chip> as *const ());
    let _ = core::hint::black_box(publish as *const ());
    let _ = core::hint::black_box(idf_start::Runtime::turn as *const ());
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
