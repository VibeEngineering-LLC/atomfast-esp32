#![no_std]
#![deny(unsafe_code, unsafe_op_in_unsafe_fn)]
#![cfg_attr(not(target_os = "espidf"), forbid(unsafe_code))]

//! Pure gateway modules and a target-only Bluedroid interface.
#[forbid(unsafe_code)]
pub mod ring_ack;
#[forbid(unsafe_code)]
pub mod ble;
#[forbid(unsafe_code)]
pub mod ble_frame;
#[forbid(unsafe_code)]
pub mod clock;
#[forbid(unsafe_code)]
pub mod compatibility;
#[forbid(unsafe_code)]
pub mod config;
#[forbid(unsafe_code)]
pub mod delivery;
#[forbid(unsafe_code)]
pub mod gatt;
#[forbid(unsafe_code)]
pub mod inbox;
#[forbid(unsafe_code)]
pub mod poll;
#[forbid(unsafe_code)]
pub mod power;
#[cfg(any(test, target_os = "espidf"))]
mod sntp;
#[cfg(any(test, target_os = "espidf"))]
mod network_worker;
#[forbid(unsafe_code)]
pub mod supervisor;
#[cfg(any(test, target_os = "espidf"))]
mod time_inbox;
mod time_request;
#[cfg(any(test, target_os = "espidf"))]
#[cfg(not(feature = "f1-local"))]
mod tls_window;
#[forbid(unsafe_code)]
pub mod update;
mod wall;
mod wall_page;

#[cfg(all(
    feature = "f1-local",
    any(
        not(any(feature = "f1", feature = "f1-install", feature = "f1-fixture")),
        all(feature = "f1", any(feature = "f1-install", feature = "f1-fixture")),
        all(feature = "f1-install", feature = "f1-fixture"),
        feature = "m1cp-test-w",
        feature = "host-transport"
    )
))]
compile_error!("select exactly one F1 image and no M1 transport or measurement features");

#[cfg(all(feature = "f1-local", target_os = "espidf"))]
pub mod f1_pins;
#[cfg(feature = "f1")]
pub mod f1_window;
#[cfg(all(target_os = "espidf", feature = "f1"))]
#[allow(unsafe_code)]
pub mod idf_f1_start;
#[cfg(feature = "f1-local")]
pub mod f1_baseline;
#[cfg(feature = "f1-local")]
pub mod f1_observer;
#[cfg(feature = "f1-local")]
pub mod f1_ap;

// Only the target boundary can invoke the vendor C ABI.
#[cfg(target_os = "espidf")]
#[allow(unsafe_code)]
pub mod idf_gatt;

#[cfg(any(test, target_os = "espidf", feature = "host-transport", feature = "f1"))]
extern crate std;
#[forbid(unsafe_code)]
pub mod media;
#[cfg(any(test, target_os = "espidf"))]
#[forbid(unsafe_code)]
mod radio_pipe;

#[forbid(unsafe_code)]
pub mod afm_store;
#[forbid(unsafe_code)]
pub mod candidates;
#[forbid(unsafe_code)]
pub mod candidates_json;
#[forbid(unsafe_code)]
pub mod discovery;
#[cfg(target_os = "espidf")]
#[allow(unsafe_code)]
pub mod idf_flash;
#[cfg(target_os = "espidf")]
#[allow(unsafe_code)]
pub mod idf_scan;
#[cfg(target_os = "espidf")]
#[allow(unsafe_code)]
pub mod idf_start;
#[forbid(unsafe_code)]
pub mod radio_task;
#[forbid(unsafe_code)]
pub mod raw_writer;
#[forbid(unsafe_code)]
pub mod s1;
#[forbid(unsafe_code)]
pub mod selection_record;
#[forbid(unsafe_code)]
pub mod settings;

#[forbid(unsafe_code)]
mod ble_request;

#[forbid(unsafe_code)]
pub mod runtime;

#[forbid(unsafe_code)]
pub mod placement;

pub use afm_store::registration;

#[forbid(unsafe_code)]
pub mod cold;

pub use afm_store::catalog;

#[forbid(unsafe_code)]
pub mod http;
pub mod memory;
#[forbid(unsafe_code)]
mod status_json;

#[cfg(any(test, target_os = "espidf"))]
#[forbid(unsafe_code)]
pub mod transport;

#[cfg(target_os = "espidf")]
#[allow(unsafe_code)]
pub mod idf_wifi;
#[forbid(unsafe_code)]
pub mod network;
#[forbid(unsafe_code)]
pub mod wifi;

#[forbid(unsafe_code)]
pub mod wifi_record;
#[forbid(unsafe_code)]
pub mod wifi_request;

#[cfg(target_os = "espidf")]
#[allow(unsafe_code)]
pub mod idf_service;

#[forbid(unsafe_code)]
pub mod blank;
#[forbid(unsafe_code)]
pub mod volume;

#[forbid(unsafe_code)]
mod identity_page;

#[cfg(target_os = "espidf")]
#[allow(unsafe_code)]
pub mod idf_identity;

#[cfg(target_os = "espidf")]
#[allow(unsafe_code)]
pub mod idf_access;
#[forbid(unsafe_code)]
pub mod provision;

#[cfg(not(feature = "f1-local"))]
pub mod batch_http;
mod measure_numbers;
pub mod measure_query;
pub mod measure_request;
pub mod measure_session;
pub mod measure_space;
pub mod measure_summary;

#[forbid(unsafe_code)]
pub mod manifest;

#[forbid(unsafe_code)]
#[cfg(not(feature = "f1-local"))]
pub mod flight;

#[cfg(any(test, target_os = "espidf", feature = "host-transport"))]
#[forbid(unsafe_code)]
#[cfg(not(feature = "f1-local"))]
pub mod batch_socket;

#[cfg(target_os = "espidf")]
#[allow(unsafe_code)]
#[cfg(not(feature = "f1-local"))]
pub mod idf_batch_tls;

#[cfg(not(feature = "f1-local"))]
mod pg_config;

#[cfg(not(feature = "f1-local"))]
pub mod pg_control;

#[cfg(any(test, target_os = "espidf", feature = "host-transport"))]
#[forbid(unsafe_code)]
#[cfg(not(feature = "f1-local"))]
pub mod pg_bridge;
#[cfg(any(test, target_os = "espidf", feature = "host-transport"))]
#[forbid(unsafe_code)]
#[cfg(not(feature = "f1-local"))]
pub mod pg_pair;

#[cfg(any(test, target_os = "espidf"))]
#[forbid(unsafe_code)]
mod flash_read;

#[cfg_attr(all(feature = "f1", target_os = "espidf"), allow(unsafe_code))]
mod stream_hash;
#[forbid(unsafe_code)]
pub mod signed_stream;

#[cfg_attr(target_os = "espidf", allow(unsafe_code))]
pub mod rom_verify;
#[cfg(any(test,not(feature="f1-local")))]
pub mod working_image;
pub mod target_s3;
#[cfg(any(test,not(feature="f1-local")))]
pub mod live_s1;
#[cfg(not(feature = "f1-local"))]
pub mod inventory;
#[cfg(any(test, target_os = "espidf"))]
#[cfg(not(feature = "f1-local"))]
pub mod contract_evidence;
#[cfg(not(feature = "f1-local"))]
pub mod update_owner;
// F1 admits only the selected accepted image. No application update owner.
#[cfg(feature = "f1")]
pub mod f1_service {
    #[path = "accepted.rs"]
    pub mod startup;
}
#[cfg(target_os = "espidf")]
#[allow(unsafe_code)]
#[cfg(not(feature = "f1-local"))]
pub mod update_owner_idf;
#[cfg(any(test, target_os = "espidf"))]
mod net_wait;

#[cfg(all(test, feature = "f1", not(target_os = "espidf")))]
mod first_start;

// Host model of the F1 diagnostics. There is no UART on a desktop.
#[cfg(not(target_os = "espidf"))]
pub(crate) mod idf_f1_start {

    pub fn report(_: core::fmt::Arguments<'_>) {}
    pub struct Hex(pub [u8; 13]);
    impl core::fmt::Display for Hex {
        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            for b in self.0 { write!(f, "{b:02x}")?; }
            Ok(())
        }
    }
}
