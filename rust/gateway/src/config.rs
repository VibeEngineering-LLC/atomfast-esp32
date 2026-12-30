//! BLE selection for one serialized gateway event loop (K01–03).
//! The storage adapter owns the whole settings record and its integrity checks.
//! Drain old storage and radio callbacks before restoring a new instance.

use crate::ble::Receiver;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    pub revision: u64,
    pub device: Option<u64>,
}

/// Carry this exact token through storage completion. A failed write may be
/// retried with the same selection revision but a different attempt number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub struct Write {
    attempt: u64,
    candidate: Selection,
}

impl Write {
    pub fn candidate(self) -> Selection {
        self.candidate
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    StaleRevision,
    Busy,
    Exhausted,
    StaleWrite,
    NotCommitted,
    ReceiverConflict,
}

pub struct BleConfig {
    active: Selection,
    pending: Option<Write>,
    conflicted: bool,
    last_attempt: u64,
    receiver: Receiver,
}

impl BleConfig {
    /// Use only the verified active record, never an uncommitted candidate.
    pub fn restore(active: Selection) -> Self {
        let mut receiver = Receiver::default();
        // A fresh receiver accepts every initial revision, including zero.
        receiver.select(active.revision, active.device);
        Self {
            active,
            pending: None,
            conflicted: false,
            last_attempt: 0,
            receiver,
        }
    }

    pub fn active(&self) -> Selection {
        self.active
    }

    /// For radio events only. Selection changes must go through finish().
    pub fn receiver(&mut self) -> &mut Receiver {
        &mut self.receiver
    }

    /// None explicitly removes the binding. Do not start a physical write
    /// until this check succeeds.
    pub fn begin(&mut self, expected_revision: u64, device: Option<u64>) -> Result<Write, Error> {
        if expected_revision != self.active.revision {
            return Err(Error::StaleRevision);
        }
        if self.pending.is_some() {
            return Err(Error::Busy);
        }
        let write = Write {
            attempt: self.last_attempt.checked_add(1).ok_or(Error::Exhausted)?,
            candidate: Selection {
                revision: expected_revision.checked_add(1).ok_or(Error::Exhausted)?,
                device,
            },
        };
        self.last_attempt = write.attempt;
        self.pending = Some(write);
        Ok(write)
    }

    /// Pass true only after verifying durable activation of this exact record.
    /// Pass false only on definitive failure. On timeout keep the write pending
    /// until reconciliation. A receiver conflict requires stopping the loop
    /// and restoring the verified record before further use.
    pub fn finish(&mut self, write: Write, committed: bool) -> Result<Selection, Error> {
        if self.conflicted {
            return Err(Error::ReceiverConflict);
        }
        if self.pending != Some(write) {
            return Err(Error::StaleWrite);
        }
        if !committed {
            self.pending = None;
            return Err(Error::NotCommitted);
        }
        let next = write.candidate;
        if !self.receiver.select(next.revision, next.device) {
            self.conflicted = true;
            return Err(Error::ReceiverConflict);
        }
        self.active = next;
        self.pending = None;
        Ok(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ble::StartError;

    const BASE: Selection = Selection {
        revision: 0,
        device: Some(7),
    };

    #[test]
    fn only_verified_commit_replaces_the_session() {
        let mut cfg = BleConfig::restore(BASE);
        let old = cfg.receiver().begin().unwrap();
        let w = cfg.begin(0, Some(8)).unwrap();
        assert_eq!(cfg.active(), BASE);
        assert!(cfg.receiver().subscribed(old));
        assert_eq!(cfg.begin(0, None), Err(Error::Busy));
        assert_eq!(cfg.finish(w, true), Ok(w.candidate()));
        assert!(!cfg.receiver().disconnected(old));
        let new = cfg.receiver().begin().unwrap();
        assert_eq!((new.device, new.selection), (8, 1));
        assert_eq!(cfg.finish(w, true), Err(Error::StaleWrite));
        assert_eq!(cfg.begin(0, None), Err(Error::StaleRevision));
        assert_eq!(cfg.begin(2, None), Err(Error::StaleRevision));
        assert!(cfg.receiver().subscribed(new));
    }

    #[test]
    fn failed_unbind_and_late_completion_preserve_binding() {
        let mut cfg = BleConfig::restore(BASE);
        let old = cfg.receiver().begin().unwrap();
        let first = cfg.begin(0, None).unwrap();
        assert_eq!(cfg.finish(first, false), Err(Error::NotCommitted));
        let retry = cfg.begin(0, None).unwrap();
        assert_eq!(first.candidate(), retry.candidate());
        assert_eq!(cfg.finish(first, true), Err(Error::StaleWrite));
        assert_eq!(cfg.finish(first, false), Err(Error::StaleWrite));
        assert_eq!(cfg.active(), BASE);
        assert!(cfg.receiver().subscribed(old));
        cfg.finish(retry, true).unwrap();
        assert_eq!(cfg.receiver().begin(), Err(StartError::NoSelection));
        let mut restored = BleConfig::restore(cfg.active());
        assert_eq!(restored.receiver().begin(), Err(StartError::NoSelection));
        let select = restored.begin(1, Some(7)).unwrap();
        restored.finish(select, true).unwrap();
        assert_eq!(restored.receiver().begin().unwrap().selection, 2);
    }

    #[test]
    fn receiver_conflict_blocks_new_writes_until_recovery() {
        let mut cfg = BleConfig::restore(BASE);
        let w = cfg.begin(0, Some(8)).unwrap();
        assert!(cfg.receiver().select(2, Some(9)));
        assert_eq!(cfg.finish(w, true), Err(Error::ReceiverConflict));
        assert_eq!(cfg.finish(w, false), Err(Error::ReceiverConflict));
        assert_eq!(cfg.begin(0, None), Err(Error::Busy));
        assert_eq!(cfg.receiver().begin().unwrap().device, 9);
    }

    #[test]
    fn counters_never_wrap() {
        let mut cfg = BleConfig::restore(Selection {
            revision: u64::MAX,
            ..BASE
        });
        assert_eq!(cfg.begin(u64::MAX, None), Err(Error::Exhausted));
        assert_eq!(cfg.receiver().begin().unwrap().selection, u64::MAX);
        let mut cfg = BleConfig::restore(BASE);
        cfg.last_attempt = u64::MAX;
        assert_eq!(cfg.begin(0, None), Err(Error::Exhausted));
        assert_eq!(cfg.active(), BASE);
    }
}
