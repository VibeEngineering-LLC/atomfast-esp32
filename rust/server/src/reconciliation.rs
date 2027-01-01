//! Version-level comparison against the pinned append-only file, including
//! generations preceding a restore. Never infer coverage from the largest key.
use super::{get, invalid, Event, Id, Journal, BLOCK};
use atomfast_core::loss::{Interval, Role, TIMED};
use std::{
    collections::BTreeMap,
    io::{self, Seek, SeekFrom},
};
pub type VersionKey = [u8; 40];
#[derive(Debug, PartialEq, Eq)]
pub enum Difference {
    Missing(VersionKey),
    Changed(VersionKey),
    Extra(VersionKey),
}
type Body = ([u8; 176], [u8; 16]);
fn key(r: &[u8; 176]) -> VersionKey {
    let mut k = [0; 40];
    k[..24].copy_from_slice(&r[..24]);
    k[24..28].copy_from_slice(&r[48..52]);
    k[28..36].copy_from_slice(&r[56..64]);
    k[36..].copy_from_slice(&r[52..56]);
    k
}
impl Journal {
    pub fn reconcile(
        &self,
        generation: u64,
        rows: impl IntoIterator<Item = Body>,
    ) -> io::Result<Vec<Difference>> {
        let mut actual = BTreeMap::new();
        for row in rows {
            if actual.insert(key(&row.0), row).is_some() {
                return Err(invalid());
            }
        }
        let mut diff = Vec::new();
        self.scan_raw(generation, |record, clock| {
            let k = key(&record);
            match actual.remove(&k) {
                None => diff.push(Difference::Missing(k)),
                Some(v) if v != (record, clock) => diff.push(Difference::Changed(k)),
                _ => (),
            }
        })?;
        diff.extend(actual.into_keys().map(Difference::Extra));
        Ok(diff)
    }

    fn scan_raw(
        &self,
        generation: u64,
        mut visit: impl FnMut([u8; 176], [u8; 16]),
    ) -> io::Result<Id> {
        if self.fault || self.file.metadata()?.len() != BLOCK * (self.count + 1) {
            return Err(invalid());
        }
        let mut f = &self.file;
        f.seek(SeekFrom::Start(0))?;
        let (header, mut head) = get(&mut f, [0; 32])?;
        let first = u64::from_le_bytes(header[8..16].try_into().unwrap());
        if !(first..=self.generation()).contains(&generation) {
            return Err(invalid());
        }
        for _ in 0..self.count {
            let (p, next) = get(&mut f, head)?;
            head = next;
            if let Event::RawVersion {
                generation: g,
                record,
                clock,
            } = Event::decode(&p)?
            {
                if g != generation {
                    continue;
                }
                visit(record, clock);
            }
        }
        if self.head() != head {
            return Err(invalid());
        }
        Ok(header[16..40].try_into().unwrap())
    }

    /// AFQ1 §150, §172. For a single S1 raw eviction the caller resolves
    /// the protected context and supplies evidence scoped to that same
    /// target and generation. This read-only comparison cannot prove loss.
    pub fn review_eviction(
        &self,
        target: Id,
        generation: u64,
        instance: Id,
        encoded: &[u8; 64],
        rows: impl IntoIterator<Item = Body>,
    ) -> io::Result<Review> {
        let v = Interval::decode(encoded).ok_or_else(invalid)?;
        if instance == [0; 24]
            || v.stream != 1
            || v.event()
            || v.role != Role::Independent
            || v.additional != 0
        {
            return Err(invalid());
        }
        let mut wanted = [0; 40];
        wanted[..24].copy_from_slice(&instance);
        wanted[24..28].copy_from_slice(&v.stream.to_le_bytes());
        wanted[28..36].copy_from_slice(&v.first.to_le_bytes());
        wanted[36..].copy_from_slice(&v.version.to_le_bytes());
        let mut catalog = None;
        for row in rows {
            if key(&row.0) == wanted && catalog.replace(row).is_some() {
                return Err(invalid());
            }
        }
        let mut saved = None;
        let found = self.scan_raw(generation, |r, c| {
            if key(&r) == wanted {
                saved = Some((r, c));
            }
        })?;
        if found != target {
            return Err(invalid());
        }
        if v.flags & TIMED != 0
            && saved.iter().chain(catalog.iter()).any(|(r, _)| {
                r[72..80] != v.boot.to_le_bytes()
                    || r[80..88] != v.start_us.to_le_bytes()
                    || v.start_us != v.end_us
            })
        {
            return Ok(Review::Conflict);
        }
        Ok(match (saved, catalog) {
            (Some(a), Some(b)) if a == b => Review::Confirmed,
            (Some(_), Some(_)) => Review::Conflict,
            (Some(_), None) => Review::JournalOnly,
            (None, Some(_)) => Review::CatalogOnly,
            (None, None) => Review::Unproven,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Review {
    Confirmed,
    Conflict,
    JournalOnly,
    CatalogOnly,
    Unproven,
}
