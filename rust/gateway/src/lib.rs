#![no_std]
#![deny(unsafe_code, unsafe_op_in_unsafe_fn)]
#![cfg_attr(not(target_os = "espidf"), forbid(unsafe_code))]

//! Pure gateway modules and a target-only Bluedroid interface.
#[forbid(unsafe_code)]
pub mod ble;
#[forbid(unsafe_code)]
pub mod power;
#[forbid(unsafe_code)]
pub mod poll;
#[forbid(unsafe_code)]
pub mod delivery;
#[forbid(unsafe_code)]
pub mod update;
#[forbid(unsafe_code)]
pub mod compatibility;
#[forbid(unsafe_code)]
pub mod ble_frame;
#[forbid(unsafe_code)]
pub mod gatt;
#[forbid(unsafe_code)]
pub mod config;
#[forbid(unsafe_code)]
pub mod inbox;
#[forbid(unsafe_code)]
pub mod clock;

// Only the target boundary can invoke the vendor C ABI.
#[cfg(target_os = "espidf")]
#[allow(unsafe_code)]
pub mod idf_gatt;

#[cfg(any(test, target_os = "espidf"))]
extern crate std;
#[cfg(any(test, target_os = "espidf"))]
#[forbid(unsafe_code)]
mod radio_pipe;
#[forbid(unsafe_code)]
pub mod media;

#[forbid(unsafe_code)]
pub mod s1;
#[cfg(target_os = "espidf")]
#[allow(unsafe_code)]
pub mod idf_flash;
#[forbid(unsafe_code)]
pub mod afm_store;
#[forbid(unsafe_code)]
pub mod radio_task;
#[forbid(unsafe_code)]
pub mod raw_writer;
#[cfg(target_os="espidf")]
#[allow(unsafe_code)]
pub mod idf_start;
#[forbid(unsafe_code)]
pub mod selection_record;
#[forbid(unsafe_code)]
pub mod settings;
#[forbid(unsafe_code)]
pub mod candidates;
#[forbid(unsafe_code)]
pub mod candidates_json;
#[forbid(unsafe_code)]
pub mod discovery;
#[cfg(target_os="espidf")]
#[allow(unsafe_code)]
pub mod idf_scan;

#[forbid(unsafe_code)]
mod ble_request;

#[forbid(unsafe_code)]
pub mod runtime;

#[forbid(unsafe_code)]
pub mod placement;

pub use afm_store::registration;
