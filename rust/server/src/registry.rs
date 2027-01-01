//! External registry. Store outside both DB and journal rollback domains.
//! The caller is a trusted storage supervisor, never a gateway or SQL client.
use super::{
    get, hash, invalid, store, Controlled, Difference, Event, Head, Id, Journal, Payload, BLOCK,
};
use std::{
    collections::HashSet,
    fs::{File, OpenOptions},
    io,
    path::Path,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mount {
    pub target: Id,
    pub volume: Id,
    pub attachment: u64,
    pub process: Id,
}
/// Independent infrastructure observations bound to the exact old mount.
pub struct Fence {
    pub old: Mount,
    pub operation: Id,
    pub receipt: Id,
    pub sessions_closed: bool,
    pub transactions_drained: bool,
    pub detached: bool,
    pub delayed_write_rejected: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Phase {
    Active = 1,
    Closing = 2,
    Fenced = 3,
    Review = 4,
}
#[derive(Clone, Copy)]
struct State {
    phase: Phase,
    mount: Mount,
    book: Id,
    g: u64,
    op: Id,
    proof: Id,
    pin: Head,
    decision: [u8; 16],
}
impl State {
    fn encode(self) -> Payload {
        let mut b = [0; 224];
        b[..8].copy_from_slice(b"AFREG001");
        b[8] = self.phase as u8;
        b[16..24].copy_from_slice(&self.g.to_le_bytes());
        b[24..32].copy_from_slice(&self.mount.attachment.to_le_bytes());
        b[32..56].copy_from_slice(&self.mount.target);
        b[56..80].copy_from_slice(&self.mount.volume);
        b[80..104].copy_from_slice(&self.mount.process);
        b[104..128].copy_from_slice(&self.book);
        b[128..152].copy_from_slice(&self.op);
        b[152..176].copy_from_slice(&self.proof);
        b[176..208].copy_from_slice(&self.pin);
        // Reference to the administrator's independent reconciliation report.
        b[208..224].copy_from_slice(&self.decision);
        b
    }
    fn decode(b: Payload) -> io::Result<Self> {
        let phase = match b[8] {
            1 => Phase::Active,
            2 => Phase::Closing,
            3 => Phase::Fenced,
            4 => Phase::Review,
            _ => return Err(invalid()),
        };
        let id = |i: usize| b[i..i + 24].try_into().unwrap();
        let decision = b[208..].try_into().unwrap();
        let s = Self {
            phase,
            g: u64::from_le_bytes(b[16..24].try_into().unwrap()),
            mount: Mount {
                attachment: u64::from_le_bytes(b[24..32].try_into().unwrap()),
                target: id(32),
                volume: id(56),
                process: id(80),
            },
            book: id(104),
            op: id(128),
            proof: id(152),
            pin: b[176..208].try_into().unwrap(),
            decision,
        };
        if s.encode() != b {
            return Err(invalid());
        }
        Ok(s)
    }
}
pub struct Registry {
    file: File,
    state: State,
    head: Head,
    len: u64,
    fault: bool,
    used: HashSet<Id>,
}
/// Keeps the registry exclusively borrowed until the journal is released.
/// The infrastructure supervisor must independently hold the storage lease.
pub struct Cycle<'a> {
    _registry: &'a mut Registry,
    journal: Controlled,
}
impl Cycle<'_> {
    pub fn journal(&mut self) -> &mut Controlled {
        &mut self.journal
    }
}
impl Registry {
    pub fn create(path: &Path, mount: Mount, ctrl: &Controlled) -> io::Result<Self> {
        if ctrl.target() != mount.target
            || mount.attachment == 0
            || mount.volume == [0; 24]
            || mount.process == [0; 24]
        {
            return Err(invalid());
        }
        let mut file = OpenOptions::new()
            .read(true)
            .append(true)
            .create_new(true)
            .open(path)?;
        file.try_lock()?;
        let state = State {
            phase: Phase::Active,
            mount,
            book: ctrl.id(),
            g: ctrl.generation(),
            op: [0; 24],
            proof: [0; 24],
            pin: ctrl.head(),
            decision: [0; 16],
        };
        let p = state.encode();
        let head = hash([0; 32], &p);
        store(&mut file, &p, head)?;
        Ok(Self {
            file,
            state,
            head,
            len: BLOCK,
            fault: false,
            used: HashSet::new(),
        })
    }
    /// The trusted registry head must come from the supervisor, not the DB.
    pub fn open(path: &Path, expected: Head) -> io::Result<Self> {
        let mut file = OpenOptions::new().read(true).append(true).open(path)?;
        file.try_lock()?;
        let len = file.metadata()?.len();
        if len == 0 || len % BLOCK != 0 {
            return Err(invalid());
        }
        let mut head = [0; 32];
        let mut last = None;
        let mut used = HashSet::new();
        for _ in 0..len / BLOCK {
            let (p, next) = get(&mut file, head)?;
            head = next;
            let state = State::decode(p)?;
            if state.phase == Phase::Closing && !used.insert(state.op) {
                return Err(invalid());
            }
            last = Some(state);
        }
        if expected != head {
            return Err(invalid());
        }
        file.sync_all()?;
        Ok(Self {
            file,
            state: last.ok_or_else(invalid)?,
            head,
            len,
            fault: false,
            used,
        })
    }
    fn record(&mut self, next: State) -> io::Result<()> {
        if self.fault || self.file.metadata()?.len() != self.len {
            return Err(invalid());
        }
        self.fault = true;
        let p = next.encode();
        let head = hash(self.head, &p);
        store(&mut self.file, &p, head)?;
        self.head = head;
        self.len += BLOCK;
        self.state = next;
        self.fault = false;
        Ok(())
    }
    pub fn head(&self) -> Head {
        self.head
    }
    pub fn generation(&self) -> u64 {
        self.state.g
    }
    pub fn phase(&self) -> Phase {
        self.state.phase
    }
    /// Online check only. The supervisor must hold the storage lease through
    /// commit, and drain earlier holders during Closing.
    pub fn permits(&self, observed: Mount, g: u64) -> bool {
        !self.fault
            && self.state.phase == Phase::Active
            && self.state.mount == observed
            && self.state.g == g
            && self.file.metadata().is_ok_and(|v| v.len() == self.len)
    }
    pub fn open_cycle(
        &mut self,
        observed: Mount,
        book: Id,
        g: u64,
        control: &Path,
        path: &Path,
    ) -> io::Result<Cycle<'_>> {
        if !self.permits(observed, g) || book != self.state.book {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "inactive witness mount",
            ));
        }
        let journal = Controlled::open_pinned(
            control,
            path,
            observed.target,
            book,
            g,
            Some(self.state.pin),
        )?;
        Ok(Cycle {
            _registry: self,
            journal,
        })
    }
    pub fn begin(&mut self, old: Mount, g: u64, op: Id) -> io::Result<()> {
        if op == [0; 24] || g == u64::MAX || !self.permits(old, g) || self.used.contains(&op) {
            return Err(invalid());
        }
        self.record(State {
            phase: Phase::Closing,
            op,
            proof: [0; 24],
            decision: [0; 16],
            ..self.state
        })?;
        self.used.insert(op);
        Ok(())
    }
    pub fn fenced(&mut self, f: Fence, ctrl: &Controlled) -> io::Result<()> {
        let s = self.state;
        if s.phase != Phase::Closing
            || s.mount != f.old
            || s.op != f.operation
            || f.receipt == [0; 24]
            || !(f.sessions_closed
                && f.transactions_drained
                && f.detached
                && f.delayed_write_rejected)
            || ctrl.target() != s.mount.target
            || ctrl.id() != s.book
            || ctrl.generation() != s.g
        {
            return Err(invalid());
        }
        self.record(State {
            phase: Phase::Fenced,
            proof: f.receipt,
            pin: ctrl.head(),
            ..s
        })
    }
    /// Replay accepts only the one exact successor named by this intent.
    pub fn assign(&mut self, path: &Path, op: Id) -> io::Result<Head> {
        let s = self.state;
        if self.fault || s.op != op || !matches!(s.phase, Phase::Fenced | Phase::Review) {
            return Err(invalid());
        }
        if s.phase == Phase::Review {
            let j = Journal::open(path, s.mount.target, s.book, s.pin)?;
            if j.generation() != s.g {
                return Err(invalid());
            }
            return Ok(s.pin);
        }
        let mut j = Journal::load(path, s.mount.target, s.book, s.pin)?;
        let event = Event::Restore {
            expected: s.g,
            operation: op,
        };
        let successor = hash(s.pin, &event.encode());
        if j.head() == s.pin && j.generation() == s.g {
            j.append(event)?;
        }
        if j.head() != successor || s.g.checked_add(1) != Some(j.generation()) {
            return Err(invalid());
        }
        self.record(State {
            phase: Phase::Review,
            pin: j.head(),
            g: j.generation(),
            ..s
        })?;
        Ok(j.head())
    }
    pub fn compare(
        &self,
        j: &Controlled,
        rows: impl IntoIterator<Item = ([u8; 176], [u8; 16])>,
    ) -> io::Result<Vec<Difference>> {
        let s = self.state;
        if self.fault
            || s.phase != Phase::Review
            || j.target() != s.mount.target
            || j.id() != s.book
            || j.generation() != s.g
            || j.head() != s.pin
        {
            return Err(invalid());
        }
        j.compare_previous(rows)
    }
    /// Admin-only clean recovery. A disputed restore stays closed for review.
    pub fn approve(
        &mut self,
        op: Id,
        new: Mount,
        report: [u8; 16],
        j: &Controlled,
        rows: impl IntoIterator<Item = ([u8; 176], [u8; 16])>,
    ) -> io::Result<()> {
        let s = self.state;
        if op != s.op
            || report == [0; 16]
            || new.target != s.mount.target
            || new.volume != s.mount.volume
            || new.attachment <= s.mount.attachment
            || new.process == s.mount.process
            || new.process == [0; 24]
            || !self.compare(j, rows)?.is_empty()
        {
            return Err(invalid());
        }
        self.record(State {
            phase: Phase::Active,
            mount: new,
            decision: report,
            ..s
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cycle_requires_registered_mount_and_journal_ancestry() {
        let root = std::path::PathBuf::from(
            std::env::var_os("AF_WITNESS_TEST_DIR").unwrap_or_else(|| std::env::temp_dir().into()),
        );
        let base = root.join(format!(
            "cycle-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mount = Mount {
            target: [1; 24],
            volume: [2; 24],
            attachment: 7,
            process: [3; 24],
        };
        let book = [4; 24];
        let make = |ext: &str, instance: u8| {
            let log = base.with_extension(ext);
            let pin = base.with_extension(format!("{ext}.ctrl"));
            let head = Journal::create(&log, mount.target, book, 5).unwrap().head();
            let mut c = Controlled::enroll(&pin, &log, mount.target, book, 5, head).unwrap();
            c.append(Event::Register {
                generation: 5,
                instance: [instance; 24],
            })
            .unwrap();
            (log, pin, c)
        };
        let (log, pin, mut c) = make("one", 6);
        let (other, other_pin, foreign) = make("other", 7);
        drop(foreign);
        let mut reg = Registry::create(&base, mount, &c).unwrap();
        c.append(Event::Register {
            generation: 5,
            instance: [8; 24],
        })
        .unwrap();
        let head = c.head();
        drop(c);
        assert_eq!(
            reg.open_cycle(mount, book, 5, &pin, &log)
                .unwrap()
                .journal()
                .head(),
            head
        );
        assert!(reg.open_cycle(mount, book, 5, &other_pin, &other).is_err());
        for m in [
            Mount {
                volume: [9; 24],
                ..mount
            },
            Mount {
                process: [9; 24],
                ..mount
            },
            Mount {
                attachment: 8,
                ..mount
            },
        ] {
            assert!(reg.open_cycle(m, book, 5, &pin, &log).is_err());
        }
        assert!(reg.open_cycle(mount, [9; 24], 5, &pin, &log).is_err());
        assert!(reg.open_cycle(mount, book, 6, &pin, &log).is_err());
        reg.begin(mount, 5, [11; 24]).unwrap();
        assert!(reg.open_cycle(mount, book, 5, &pin, &log).is_err());
    }
}
