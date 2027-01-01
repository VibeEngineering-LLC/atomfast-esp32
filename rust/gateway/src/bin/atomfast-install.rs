//! Standalone service image, only for an authorized empty, isolated board.
//! Never starts HTTP or acquisition, never erases an existing installation.
#[cfg(all(af_f1_stage_writer, not(feature = "f1-install")))]
compile_error!("af_f1_stage_writer requires the f1-install profile");
#[cfg(all(af_f1_stage_writer, not(af_f1_verified_inputs)))]
compile_error!("stage writer requires verified W and SDK inputs");

// Exercise the same digest parser in host models without linking IDF.
#[cfg(all(
    af_f1_stage_writer,
    feature = "f1-install",
    af_f1_verified_inputs,
    not(target_os = "espidf")
))]
#[path = "../f1_pins.rs"]
mod f1_pins;
#[cfg(all(
    af_f1_stage_writer,
    af_f1_verified_inputs,
    target_os = "espidf",
    feature = "f1-install"
))]
use atomfast_gateway::f1_pins;
#[cfg(all(af_f1_stage_writer, feature = "f1-install", af_f1_verified_inputs))]
const _: () = {
    assert!(
        matches!(env!("AF_F1_PHY_READONLY").as_bytes(), b"1"),
        "unverified F1 SDK"
    );
    let _ = f1_pins::parse(env!("AF_F1_WORK_SHA256"));
    let bytes = env!("AF_F1_WORK_BYTES").as_bytes();
    assert!(
        !bytes.is_empty() && bytes.len() <= 7 && bytes[0] != b'0',
        "invalid W size"
    );
    let mut n = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        assert!(bytes[i].is_ascii_digit(), "invalid W size");
        n = 10 * n + (bytes[i] - b'0') as usize;
        i += 1;
    }
    assert!(
        atomfast_gateway::signed_stream::valid_size(n),
        "invalid W framing"
    );
};

#[cfg(any(test, target_os = "espidf"))]
#[cfg(feature = "f1-install")]
mod f1;
#[cfg(not(target_os = "espidf"))]
fn main() {}
#[cfg(target_os = "espidf")]
#[path = "../description.rs"]
mod description;
#[cfg(all(target_os = "espidf", not(feature = "f1-local")))]
const IMAGE_NAME: &str = env!("CARGO_BIN_NAME");
#[cfg(all(target_os = "espidf", feature = "f1-local"))]
const IMAGE_NAME: &str = "af-f1-install";

#[cfg(all(
    target_os = "espidf",
    feature = "f1-local",
    not(feature = "f1-install")
))]
compile_error!("atomfast-install requires the f1-install image profile");

#[cfg(all(target_os = "espidf", feature = "f1-install"))]
fn main() {
    esp_idf_sys::link_patches();
    let _ = f1::board::run();
}

#[cfg(all(target_os = "espidf", not(feature = "f1-local")))]
fn main() {
    use atomfast_gateway::{
        afm_store::DESCRIPTOR, idf_access::Access, idf_identity, idf_start, media::PAGE,
    };
    use esp_idf_sys as sys;
    sys::link_patches();
    fn install() -> Result<(), &'static str> {
        // These buffers must stay off the task stack.
        let mut bytes = std::vec::Vec::new();
        bytes
            .try_reserve_exact(PAGE + DESCRIPTOR)
            .map_err(|_| "memory")?;
        bytes.resize(PAGE + DESCRIPTOR, 0u8);
        let (p, d) = bytes.split_at_mut(PAGE);
        let p: &mut [u8; PAGE] = p.try_into().map_err(|_| "page")?;
        let d: &mut [u8; DESCRIPTOR] = d.try_into().map_err(|_| "descriptor")?;
        // SAFETY: dedicated boot owner. Service release requires prior board
        // qualification and isolation from external storage and recipients.
        let mut startup = unsafe { idf_start::restore(p) }.map_err(|_| "restore")?;
        let mut access = Access::default();
        access.load().ok_or("access")?;
        let mode = access.install_mode().ok_or("intent")?;
        let volume = match mode {
            atomfast_gateway::provision::Mode::Fresh
            | atomfast_gateway::provision::Mode::FreshBound => {
                // SAFETY: controller started above. No other accessible
                // histories on this isolated fresh-install route. The storage
                // owner checks every data page before the first write.
                let v = unsafe { idf_identity::fresh(&[]) }.ok_or("installation identity")?;
                let v = if mode == atomfast_gateway::provision::Mode::FreshBound {
                    access.bound_install(v).ok_or("target binding")?
                } else {
                    v
                };
                startup
                    .install(v, d, p)
                    .map_err(|_| "not blank or write failed")?;
                v
            }
            atomfast_gateway::provision::Mode::Resume => {
                let board = idf_identity::factory_board().ok_or("factory identity")?;
                startup
                    .resume_install(board, d, p)
                    .map_err(|_| "cannot resume")?
            }
        };
        if startup.installed(p).map_err(|_| "readback")? != volume {
            return Err("identity");
        }
        Ok(())
    }
    match install() {
        Ok(()) => std::println!("M1 installation verified"),
        Err(reason) => std::eprintln!("M1 installation stopped: {reason}"),
    }
}
