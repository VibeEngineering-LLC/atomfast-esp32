//! First locally installed raw stream. Board identity must come from
//! the installation record. Never substitute the current network interface.
use crate::{afm_store::status::Binding, catalog::Source, http::Writer};
use atomfast_core::{
    batch,
    exchange::{Attempt, Operation, HEADER, MAX_ROWS, ROW},
    fragment::{Key, Object, PARTS, WIDTH},
};
use core::fmt::Write;

pub const EVENT_DICTIONARY: u64 = 2;

#[derive(Clone, Copy)]
pub struct Profile {
    pub accounting_area: Option<[u8; 24]>,
    pub instance: [u8; 24],
    pub board: [u8; 6],
    pub first: Source,
}
impl Profile {
    fn accepts(&self, source: Source) -> bool {
        !(self.board == [0; 6]
            || self.board == [255; 6]
            || self.instance == [0; 24]
            || self.instance == [255; 24]
            || source.source_id == 0
            || source.device > 0xffff_ffff_ffff
            || source.device == 0
            || source.device == 0xffff_ffff_ffff
            || source.source_revision != 1
            || self.first.device != source.device
            || self.first.source_id != source.source_id
            || self.first.source_revision != source.source_revision
            || self.first.config_revision == 0
            || self.first.dictionary_revision == 0
            || source.config_revision < self.first.config_revision
            || source.dictionary_revision == 0)
    }
    /// Recreate the immutable anchor, including the proven segment, without consulting wall time.
    pub fn clock_object<'a>(
        &self,
        source: Source,
        e: crate::afm_store::clock_store::Evidence,
        out: &'a mut [u8],
    ) -> Option<Object<'a>> {
        use crate::clock::{Origin, Reason};
        let b = e.binding;
        let a = b.anchor;
        if !self.accepts(source) || a.at.instance != self.instance || !e.valid(a.at.boot) {
            return None;
        }
        let seg = a.segment?;
        let origin = match b.origin {
            Origin::Rtc => "rtc",
            Origin::Browser => "browser",
            Origin::Ntp => "ntp",
            #[cfg(test)]
            Origin::Synthetic => return None,
        };
        let reason = match b.boundary.reason {
            Reason::Boot => "boot",
            Reason::Step => "step",
            Reason::Discontinuity => "discontinuity",
        };
        let mut w = Writer { dst: out, used: 0 };
        write!(w,r#"{{"anchor_error_us":"{}","boot":"{}","boundary_reason":"{}","drift_ppm":"{}","id":"{}","instance":""#,a.anchor_error_us?,a.at.boot,reason,a.drift_ppm?,a.id).ok()?;
        for byte in self.instance {
            write!(w, "{byte:02x}").ok()?;
        }
        write!(w,r#"","jump_epoch":"{}","model":"offset_us_v1","mono_us":"{}","origin":"{}","previous_epoch":"#,a.at.jump_epoch,a.at.mono_us,origin).ok()?;
        match b.boundary.previous_epoch {
            None => w.write_str("null"),
            Some(prev) => write!(w, r#""{prev}""#),
        }
        .ok()?;
        write!(w,r#","quality":"{}","revision":"{}","segment_end_us":"{}","segment_start_us":"{}","type":"clock","utc_us":"{}","valid_from_us":"{}","valid_to_us":"{}"}}"#,origin,a.revision,seg.end_us,seg.start_us,a.utc_us,a.valid_from_us,a.valid_to_us).ok()?;
        let n = w.used;
        Object::new(
            Key {
                instance: self.instance,
                kind: 10,
                id: a.id,
                revision: a.revision,
                dictionary: b.dictionary_revision,
                source: source.source_revision,
            },
            &out[..n],
        )
    }
    /// Emit exactly one canonical element, without credentials or a newline.
    /// M1 event stream 8. The detector identity belongs to the referenced measurement.
    pub fn event_source<'a>(&self, out: &'a mut [u8]) -> Option<Object<'a>> {
        let area = self.accounting_area?;
        if area == self.instance
            || area == [0; 24]
            || area == [255; 24]
            || !self.accepts(self.first)
        {
            return None;
        }
        let mut w = Writer { dst: out, used: 0 };
        w.write_str(r#"{"accounting_area":""#).ok()?;
        for byte in area {
            write!(w, "{byte:02x}").ok()?;
        }
        w.write_str(r#"","accounting_index":"2","channels":["code","reason","repeats","begin_us","end_us"],"config_revision":"1","detector":null,"input_stream":null,"instance":""#).ok()?;
        for byte in self.instance {
            write!(w, "{byte:02x}").ok()?;
        }
        w.write_str(r#"","kind":"event","lineage":{"known":true,"predecessor":null,"rank":"1"},"location":null,"model":"M1","origin_board":{"id":""#).ok()?;
        for byte in self.board {
            write!(w, "{byte:02x}").ok()?;
        }
        w.write_str(
            r#"","kind":"factory"},"source":"8","stream":"8","units":["1","1","1","us","us"]}"#,
        )
        .ok()?;
        let n = w.used;
        Object::new(
            Key {
                instance: self.instance,
                kind: 7,
                id: 8,
                revision: 1,
                dictionary: EVENT_DICTIONARY,
                source: 1,
            },
            &out[..n],
        )
    }
    pub fn object<'a>(&self, source: Source, kind: u8, out: &'a mut [u8]) -> Option<Object<'a>> {
        if !self.accepts(source) || !matches!(kind, 7 | 8) {
            return None;
        }
        let s = if kind == 7 { self.first } else { source };
        let mut w = Writer { dst: out, used: 0 };
        if kind == 7 {
            w.write_str("{").ok()?;
            if let Some(area) = self.accounting_area {
                if area == self.instance || area == [0; 24] || area == [255; 24] {
                    return None;
                }
                w.write_str(r#""accounting_area":""#).ok()?;
                for byte in area {
                    write!(w, "{byte:02x}").ok()?;
                }
                w.write_str(r#"","accounting_index":"1","#).ok()?;
            }
            write!(w,r#""channels":["flags","dose_msv","rate_usvh","pulses_2s","cps","battery_pct","temp_c"],"config_revision":"{}","detector":{{"id":"{:012x}","kind":"ble_mac"}},"input_stream":null,"instance":""#,s.config_revision,s.device).ok()?;
        } else {
            w.write_str(r#"{"enabled":true,"id":"1","instance":""#)
                .ok()?;
        }
        for b in self.instance {
            write!(w, "{b:02x}").ok()?;
        }
        if kind == 7 {
            w.write_str(r#"","kind":"raw","lineage":{"known":true,"predecessor":null,"rank":"1"},"location":null,"model":"AtomFast Plus2","origin_board":{"id":""#).ok()?;
            for b in self.board {
                write!(w, "{b:02x}").ok()?;
            }
            write!(w,r#"","kind":"factory"}},"source":"{}","stream":"1","units":["1","mSv","uSv/h","count","count/s","%","degC"]}}"#,s.source_id).ok()?;
        } else {
            write!(w,r#"","modes":["raw"],"period_ms":"2000","revision":"{}","source_revision":"1","stream":"1","type":"config","unit_profile":"metric"}}"#,s.config_revision).ok()?;
        }
        let n = w.used;
        Object::new(
            Key {
                instance: self.instance,
                kind,
                id: 1,
                revision: if kind == 7 { 1 } else { s.config_revision },
                dictionary: s.dictionary_revision,
                source: s.source_revision,
            },
            &out[..n],
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    Verify,
    Send,
    Waiting,
    Stored,
    Witnessed,
    Conflict,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    Check,
    Missing,
    Present,
    Stored,
    Witnessed,
}
/// Transient view of one immutable object. On reboot rebuild from its
/// original and start with verification of every part.
#[derive(Clone)]
pub struct Transfer<'a> {
    binding: Binding,
    object: Object<'a>,
    progress: Progress,
}

/// Keep acknowledgements independent of the reusable serialization buffers.
/// A different key or different canonical bytes may never inherit them.
#[derive(Clone)]
pub(crate) struct Progress {
    #[cfg(not(feature = "f1-local"))]
    key: Key,
    #[cfg(not(feature = "f1-local"))]
    digest: [u8; 32],
    count: usize,
    parts: [Part; PARTS],
    conflict: bool,
    pending: Option<(Attempt, u8)>,
    generation: u64,
}
impl Progress {
    pub(crate) fn new(object: Object<'_>) -> Self {
        Self {
            #[cfg(not(feature = "f1-local"))]
            key: object.key(),
            #[cfg(not(feature = "f1-local"))]
            digest: object.digest(),
            count: object.count(),
            parts: [Part::Check; PARTS],
            conflict: false,
            pending: None,
            generation: 0,
        }
    }
    #[cfg(not(feature = "f1-local"))]
    pub(crate) fn restart(&mut self) {
        self.parts.fill(Part::Check);
        self.conflict = false;
        self.pending = None;
        self.generation = 0;
    }
    #[cfg(not(feature = "f1-local"))]
    pub(crate) fn resume<'a>(&self, binding: Binding, object: Object<'a>) -> Option<Transfer<'a>> {
        if self.key != object.key()
            || self.digest != object.digest()
            || self.count != object.count()
        {
            return None;
        }
        Some(Transfer {
            binding,
            object,
            progress: self.clone(),
        })
    }
    pub fn status(&self) -> Status {
        let parts = &self.parts[..self.count];
        if self.conflict {
            Status::Conflict
        } else if parts.contains(&Part::Check) {
            Status::Verify
        } else if parts.contains(&Part::Missing) {
            Status::Send
        } else if parts.contains(&Part::Present) {
            Status::Waiting
        } else if parts.contains(&Part::Stored) {
            Status::Stored
        } else {
            Status::Witnessed
        }
    }
}

impl<'a> Transfer<'a> {
    pub fn new(binding: Binding, object: Object<'a>) -> Self {
        Self {
            binding,
            object,
            progress: Progress::new(object),
        }
    }
    #[cfg(not(feature = "f1-local"))]
    pub(crate) fn progress(self) -> Progress {
        self.progress
    }
    #[cfg(not(feature = "f1-local"))]
    pub(crate) fn key(&self) -> atomfast_core::fragment::Key {
        self.object.key()
    }
    #[cfg(not(feature = "f1-local"))]
    pub(crate) fn bound(&self, b: Binding) -> bool {
        self.binding == b
    }
    pub fn status(&self) -> Status {
        self.progress.status()
    }
    pub fn allows(&self, binding: Binding, object: Object<'_>) -> bool {
        self.binding == binding
            && self.object.key() == object.key()
            && self.object.digest() == object.digest()
            && matches!(self.status(), Status::Stored | Status::Witnessed)
    }
    /// Discard an interrupted attempt. Even if a complete answer was lost,
    /// no insert may be repeated until the server reports the part absent.
    pub fn lost(&mut self, sent: &Attempt) -> bool {
        if self.progress.pending.as_ref().map(|p| &p.0) != Some(sent) {
            return false;
        }
        self.progress.pending = None;
        for p in &mut self.progress.parts[..self.object.count()] {
            if *p == Part::Missing {
                *p = Part::Check
            }
        }
        true
    }
    pub fn recheck(&mut self) {
        if self.progress.pending.is_some() {
            return;
        }
        for p in &mut self.progress.parts[..self.object.count()] {
            if matches!(p, Part::Stored | Part::Present) {
                *p = Part::Check
            }
        }
    }
    /// The owner must durably reserve this exact request before network I/O.
    pub fn plan(&mut self, a: &Attempt, out: &mut [u8]) -> Option<usize> {
        if self.progress.pending.is_some()
            || a.batch_generation <= self.progress.generation
            || a.session == [0; 24]
            || a.grant == [0; 24]
            || a.attempt == [0; 24]
            || !self.binding.accepts(a)
            || a.database_generation == 0
            || a.target == [0; 24]
        {
            return None;
        }
        let (pick, op) = match self.status() {
            Status::Verify => (Part::Check, Operation::Verify),
            Status::Send => (Part::Missing, Operation::Insert),
            _ => return None,
        };
        let limit = MAX_ROWS.min(out.len().checked_sub(HEADER)? / WIDTH);
        if limit == 0 {
            return None;
        }
        let mut n = 0;
        for (i, p) in self.progress.parts[..self.object.count()]
            .iter()
            .enumerate()
        {
            if *p != pick {
                continue;
            }
            let k = HEADER + n * WIDTH;
            out.get_mut(k..k + WIDTH)?
                .copy_from_slice(&self.object.part(i as u32, op)?.encode());
            n += 1;
            if n == limit {
                break;
            }
        }
        let size = HEADER + n * WIDTH;
        out[..HEADER].copy_from_slice(&batch::request_header(a, n, size)?);
        self.progress.pending = Some((*a, n as u8));
        self.progress.generation = a.batch_generation;
        Some(size)
    }
    /// A bad envelope, duplicate index or stale grant changes no part.
    pub fn accept(
        &mut self,
        active: Option<&Attempt>,
        sent: &Attempt,
        request: &[u8],
        reply: &[u8],
    ) -> Option<Status> {
        if self.progress.pending.as_ref().map(|p| &p.0) != Some(sent)
            || active != Some(sent)
            || !self.binding.accepts(sent)
            || sent.database_generation == 0
            || self.progress.conflict
        {
            return None;
        }
        let body = atomfast_core::fragment::request(sent, request)?;
        let count = body.len() / WIDTH;
        if count != usize::from(self.progress.pending?.1)
            || reply.len() != HEADER + ROW * count
            || reply[..HEADER] != sent.response_header(count)?
        {
            return None;
        }
        let (pick, op) = match self.status() {
            Status::Verify => (Part::Check, Operation::Verify),
            Status::Send => (Part::Missing, Operation::Insert),
            _ => return None,
        };
        let mut indices = [0usize; MAX_ROWS];
        let mut n = 0;
        for (i, part) in self.progress.parts[..self.object.count()]
            .iter()
            .enumerate()
        {
            if *part != pick {
                continue;
            }
            if self.object.part(i as u32, op)?.encode() != body[n * WIDTH..(n + 1) * WIDTH] {
                return None;
            }
            indices[n] = i;
            n += 1;
            if n == count {
                break;
            }
        }
        if n != count {
            return None;
        }
        let mut next = self.progress.parts;
        let mut seen = 0u64;
        let mut conflict = false;
        for r in reply[HEADER..].chunks_exact(ROW) {
            let i = u32::from_le_bytes(r[60..64].try_into().ok()?) as usize;
            if i >= count || seen & (1 << i) != 0 {
                return None;
            }
            seen |= 1 << i;
            let j = indices[i];
            if self.object.part(j as u32, op)?.identity() != r[..58] {
                return None;
            }
            next[j] = match (r[58], r[59]) {
                (1, 0) => Part::Stored,
                (2, 0) => Part::Witnessed,
                (3, 3) => Part::Present,
                (4, 4) | (7, 7) => {
                    conflict = true;
                    Part::Check
                }
                (5, 5) => Part::Check,
                (8, 8) if op == Operation::Verify => Part::Missing,
                _ => return None,
            };
        }
        self.progress.pending = None;
        self.progress.parts = next;
        self.progress.conflict = conflict;
        Some(self.status())
    }
}
