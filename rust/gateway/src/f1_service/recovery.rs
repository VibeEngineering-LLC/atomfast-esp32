//! Independent offline recovery triage, first-release/08 F07. This module
//! has no write, erase, reset, boot, or selector interface.
use crate::update::{
    upload::{BLOCK, MAX_BLOCKS},
    Image,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Issue {
    Unverified,
    WriteUncertain,
    Ambiguous,
    Unbootable,
}

/// Independent inspection of the stopped board. A changed live history or
/// settings fingerprint invalidates the approval, including after reconnect.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Case {
    pub board: [u8; 6],
    pub session: u64,
    pub volume: [u8; 24],
    pub history: [u8; 32],
    pub settings: [u8; 32],
    pub layout: [u8; 32],
    pub loader: [u8; 32],
    pub archived: Image,
    pub bytes: usize,
}

/// Supplied only by the independent recovery owner after separate user
/// permission for this case. Cannot substitute a normal return Binding.
pub struct Approval(pub Case);

/// Read-only evidence after independent archive readback, signature, F1CP,
/// F1ER and compatibility checks against the stopped board. None on any gap.
#[derive(Clone, Copy)]
pub struct Archive {
    pub board: [u8; 6],
    pub volume: [u8; 24],
    pub layout: [u8; 32],
    pub loader: [u8; 32],
    pub image: Image,
    pub bytes: usize,
    pub saved_data: [u8; 32],
    pub saved_settings: [u8; 32],
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Assessment {
    Service,
    /// Not a write permit. Current history and settings must be preserved,
    /// even if the backup predates them. No restore of data from the archive.
    ReviewApplicationOnly,
}

pub fn assess(
    issue: Issue,
    current: Case,
    approval: Option<Approval>,
    backup: Option<Archive>,
) -> Assessment {
    let (Issue::Unbootable, Some(Approval(bound)), Some(archive)) = (issue, approval, backup)
    else {
        return Assessment::Service;
    };
    if bound != current
        || current.session == 0
        || [[0; 6], [255; 6]].contains(&current.board)
        || [[0; 24], [255; 24]].contains(&current.volume)
        || !(65536 + BLOCK..=MAX_BLOCKS * BLOCK).contains(&current.bytes)
        || current.bytes % 65536 != BLOCK
        || [
            current.history,
            current.settings,
            current.layout,
            current.loader,
            current.archived.sha256,
            archive.saved_data,
            archive.saved_settings,
        ]
        .iter()
        .any(|h| *h == [0; 32] || *h == [255; 32])
        || archive.board != current.board
        || archive.volume != current.volume
        || archive.layout != current.layout
        || archive.loader != current.loader
        || archive.image != current.archived
        || archive.bytes != current.bytes
    {
        return Assessment::Service;
    }
    Assessment::ReviewApplicationOnly
}
