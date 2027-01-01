//! Read-only startup. A failed check requires an explicit ROM USB-UART reflash.
use crate::{
    s1,
    update::{
        otadata,
        upload::{BLOCK, MAX_BLOCKS},
        Image, Journal, Slot,
    },
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    Working,
}

/// The caller verifies the signature, both selector tails and exact executable range.
pub fn classify(j: Journal, pair: &otadata::Pair, running: Image, address: u32) -> Option<Start> {
    let base = s1::expected(if running.slot == Slot::Zero { 10 } else { 11 })?.base;
    (address.checked_sub(base)? < ((MAX_BLOCKS - 1) * BLOCK) as u32
        && otadata::accepted(j, pair)? == running)
        .then_some(Start::Working)
}
