//! Independently stored, append-only intent and settlement log.
//! A pin must never be initialized from a DB snapshot or inferred on open.
use super::{hash, invalid, Event, Head, Id, Journal};
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    path::Path,
};

const WIDTH: u64 = 65;
struct Pins {
    file: File,
    chain: Head,
    len: u64,
}
impl Pins {
    fn start(path: &Path, target: Id, id: Id, generation: u64, create: bool) -> io::Result<Self> {
        let file = OpenOptions::new()
            .create_new(create)
            .read(true)
            .append(true)
            .open(path)?;
        file.try_lock()?;
        let chain = Sha256::new()
            .chain_update(b"AFW1-pin-1")
            .chain_update(target)
            .chain_update(id)
            .chain_update(generation.to_le_bytes())
            .finalize()
            .into();
        Ok(Self {
            file,
            chain,
            len: 0,
        })
    }
    fn digest(&self, status: u8, value: Head) -> Head {
        Sha256::new()
            .chain_update(self.chain)
            .chain_update([status])
            .chain_update(value)
            .finalize()
            .into()
    }
    fn push(&mut self, status: u8, value: Head) -> io::Result<()> {
        if self.file.metadata()?.len() != self.len {
            return Err(invalid());
        }
        let mut bytes = [0; WIDTH as usize];
        bytes[0] = status;
        bytes[1..33].copy_from_slice(&value);
        let next = self.digest(status, value);
        bytes[33..].copy_from_slice(&next);
        self.file.write_all(&bytes)?;
        self.file.sync_all()?;
        self.chain = next;
        self.len += WIDTH;
        Ok(())
    }
    fn replay(&mut self) -> io::Result<(Head, Option<Head>)> {
        let size = self.file.metadata()?.len();
        if size == 0 || size % WIDTH != 0 {
            return Err(invalid());
        }
        let mut current = [0; 32];
        let mut intent = None;
        for i in 0..size / WIDTH {
            let mut bytes = [0; WIDTH as usize];
            self.file.read_exact(&mut bytes)?;
            let value = bytes[1..33].try_into().unwrap();
            self.chain = self.digest(bytes[0], value);
            if bytes[33..] != self.chain {
                return Err(invalid());
            }
            match (i, bytes[0], intent) {
                (0, 0, None) => current = value,
                (_, 1, None) if i != 0 && value != current => intent = Some(value),
                (_, 2, Some(v)) if value == v || value == current => {
                    current = value;
                    intent = None
                }
                _ => return Err(invalid()),
            }
        }
        self.len = size;
        self.file.sync_all()?;
        Ok((current, intent))
    }
}

/// The external controller authorizes an explicit target, journal and generation.
/// Each worker instance owns both locks for its entire lifetime.
pub struct Controlled {
    target: Id,
    id: Id,
    pins: Pins,
    journal: Journal,
    fault: bool,
}
impl Controlled {
    pub(super) fn compare_previous(
        &self,
        rows: impl IntoIterator<Item = ([u8; 176], [u8; 16])>,
    ) -> io::Result<Vec<super::Difference>> {
        if self.fault {
            return Err(invalid());
        }
        self.journal
            .reconcile(self.generation().checked_sub(1).ok_or_else(invalid)?, rows)
    }
    pub(crate) fn review_eviction(
        &self,
        instance: Id,
        encoded: &[u8; 64],
        row: Option<([u8; 176], [u8; 16])>,
    ) -> io::Result<super::Review> {
        if self.fault {
            return Err(invalid());
        }
        self.journal
            .review_eviction(self.target, self.generation(), instance, encoded, row)
    }
    /// Last observation in the current generation. This is not a fresh lookup.
    pub fn saved_review(&self, e: &super::Eviction) -> io::Result<Option<super::Review>> {
        if self.fault || self.journal.fault {
            return Err(invalid());
        }
        self.journal.index.saved(e)
    }
    pub(crate) fn record_review(
        &mut self,
        source: super::Eviction,
        result: super::Review,
    ) -> io::Result<u64> {
        self.append(Event::Eviction(super::Decision { source, result }))
    }
    pub fn target(&self) -> Id {
        self.target
    }
    pub fn id(&self) -> Id {
        self.id
    }
    pub fn enroll(
        control: &Path,
        path: &Path,
        target: Id,
        id: Id,
        g: u64,
        head: Head,
    ) -> io::Result<Self> {
        let journal = Journal::open(path, target, id, head)?;
        if journal.generation() != g {
            return Err(invalid());
        }
        let mut pins = Pins::start(control, target, id, g, true)?;
        pins.push(0, head)?;
        Ok(Self {
            target,
            id,
            pins,
            journal,
            fault: false,
        })
    }
    pub fn open(control: &Path, path: &Path, target: Id, id: Id, g: u64) -> io::Result<Self> {
        Self::open_pinned(control, path, target, id, g, None)
    }
    pub(super) fn open_pinned(
        control: &Path,
        path: &Path,
        target: Id,
        id: Id,
        g: u64,
        anchor: Option<Head>,
    ) -> io::Result<Self> {
        let mut pins = Pins::start(control, target, id, g, false)?;
        let (current, intent) = pins.replay()?;
        let journal = Journal::load_pinned(path, target, id, current, anchor)?;
        if journal.generation() != g
            || (journal.head() != current && Some(journal.head()) != intent)
        {
            return Err(invalid());
        }
        if intent.is_some() {
            pins.push(2, journal.head())?
        }
        Ok(Self {
            target,
            id,
            pins,
            journal,
            fault: false,
        })
    }
    pub fn head(&self) -> Head {
        self.journal.head()
    }
    pub fn generation(&self) -> u64 {
        self.journal.generation()
    }
    pub fn append(&mut self, event: Event) -> io::Result<u64> {
        // Ordinary receivers have no authority to advance a generation.
        if self.fault || matches!(event, Event::Restore { .. }) {
            return Err(invalid());
        }
        let p = event.encode();
        let (_, prior) = self.journal.index.check(event, hash([0; 32], &p))?;
        if prior.is_some() {
            return self.journal.append(event);
        }
        self.fault = true;
        self.pins.push(1, hash(self.head(), &p))?;
        let n = self.journal.append(event)?;
        self.pins.push(2, self.head())?;
        self.fault = false;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_the_intended_successor_can_be_settled() {
        let root = std::env::var_os("AF_WITNESS_TEST_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        for stage in 0..=2 {
            let path = root.join(format!(
                "pin-{}-{}-{stage}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let ctrl = path.with_extension("ctrl");
            let head = Journal::create(&path, [1; 24], [2; 24], 5).unwrap().head();
            let mut c = Controlled::enroll(&ctrl, &path, [1; 24], [2; 24], 5, head).unwrap();
            let event = Event::Register {
                generation: 5,
                instance: [3; 24],
            };
            c.pins.push(1, hash(head, &event.encode())).unwrap();
            if stage == 1 {
                c.journal.append(event).unwrap();
            }
            if stage == 2 {
                c.journal
                    .append(Event::Register {
                        generation: 5,
                        instance: [4; 24],
                    })
                    .unwrap();
            }
            drop(c);
            let opened = Controlled::open(&ctrl, &path, [1; 24], [2; 24], 5);
            if stage == 2 {
                assert!(opened.is_err());
                continue;
            }
            let mut c = opened.unwrap();
            assert_eq!(c.append(event).unwrap(), 1);
            assert_eq!(c.head(), hash(head, &event.encode()));
        }
    }

    #[test]
    fn eviction_decisions_survive_reopen_without_recounting() {
        use super::super::{Eviction, Review};
        use atomfast_core::loss::{Interval, Role, RESTORE_UNCERTAIN};
        let root = std::env::var_os("AF_WITNESS_TEST_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let path = root.join(format!(
            "review-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let pins = path.with_extension("pins");
        let head = Journal::create(&path, [1; 24], [2; 24], 5).unwrap().head();
        let mut c = Controlled::enroll(&pins, &path, [1; 24], [2; 24], 5, head).unwrap();
        let instance = [9; 24];
        c.append(Event::Register {
            generation: 5,
            instance,
        })
        .unwrap();
        let mut context = [0; 72];
        context[..24].fill(1);
        context[24] = 6;
        context[56] = 6;
        context[48] = 5;
        let v = Interval {
            stream: 1,
            boot: 0,
            start_us: 0,
            end_us: 0,
            first: 41,
            version: 1,
            basis: 3,
            attempt: 0,
            flags: RESTORE_UNCERTAIN,
            role: Role::Independent,
            additional: 0,
        };
        let e = Eviction {
            instance,
            snapshot: 7,
            context,
            encoded: v.encode().unwrap(),
        };
        assert_eq!(c.record_review(e, Review::Unproven).unwrap(), 2);
        let first = c.head();
        drop(c);
        let mut c = Controlled::open(&pins, &path, [1; 24], [2; 24], 5).unwrap();
        assert_eq!(c.saved_review(&e).unwrap(), Some(Review::Unproven));
        assert_eq!(c.record_review(e, Review::Unproven).unwrap(), 2);
        assert_eq!(first, c.head());
        assert!(c.record_review(e, Review::Confirmed).is_err());
        let mut other = e;
        other.context[32] = 1;
        assert!(c.record_review(other, Review::Unproven).is_err());
        other.encoded = Interval {
            basis: 4,
            first: 42,
            ..v
        }
        .encode()
        .unwrap();
        assert!(c.record_review(other, Review::Unproven).is_err());
        other.snapshot = 8;
        assert_eq!(c.record_review(other, Review::Unproven).unwrap(), 3);
        for changed in [
            Interval { attempt: 5, ..v },
            Interval { first: 42, ..v },
            Interval { basis: 5, ..v },
        ] {
            assert!(c
                .record_review(
                    Eviction {
                        encoded: changed.encode().unwrap(),
                        ..e
                    },
                    Review::Unproven
                )
                .is_err());
        }
        // Failure after intent alone leaves the old observation in force.
        let event = Event::Eviction(super::super::Decision {
            source: e,
            result: Review::CatalogOnly,
        });
        c.pins.push(1, hash(c.head(), &event.encode())).unwrap();
        drop(c);
        let mut c = Controlled::open(&pins, &path, [1; 24], [2; 24], 5).unwrap();
        assert_eq!(c.saved_review(&e).unwrap(), Some(Review::Unproven));
        // Failure after syncing the intended record is settled on reopen.
        c.pins.push(1, hash(c.head(), &event.encode())).unwrap();
        c.journal.append(event).unwrap();
        drop(c);
        let mut c = Controlled::open(&pins, &path, [1; 24], [2; 24], 5).unwrap();
        assert_eq!(c.saved_review(&e).unwrap(), Some(Review::CatalogOnly));
        assert_eq!(c.record_review(e, Review::CatalogOnly).unwrap(), 4);
        assert_eq!(c.record_review(e, Review::Unproven).unwrap(), 5);
        drop(c);
        let c = Controlled::open(&pins, &path, [1; 24], [2; 24], 5).unwrap();
        assert_eq!(c.saved_review(&e).unwrap(), Some(Review::Unproven));
        assert_eq!(c.saved_review(&other).unwrap(), Some(Review::Unproven));
        assert!(c.saved_review(&Eviction { snapshot: 0, ..e }).is_err());
    }
}

#[path = "accounting.rs"]
mod accounting;
pub use accounting::Accounting;
