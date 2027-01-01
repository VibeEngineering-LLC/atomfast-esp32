//! Bounded receiver queue on a dedicated, authenticated psql session.
//! The supervisor supplies endpoint and identity independently of the database.
use crate::witness::{Controlled, Event, Id};
use std::{
    fmt::Write as _,
    io::{self, BufRead, BufReader, Read, Write},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};

#[path = "supervisor.rs"]
mod supervisor;

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid witness queue response")
}
fn hex(s: &[u8]) -> String {
    s.iter().map(|b| format!("{b:02x}")).collect()
}
fn bytea(s: &[u8]) -> String {
    format!("decode('{}','hex')", hex(s))
}
fn decode(row: &str) -> io::Result<[u8; 192]> {
    if row.len() != 384 || !row.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid());
    }
    let mut raw = [0; 192];
    for (i, b) in raw.iter_mut().enumerate() {
        *b = u8::from_str_radix(&row[i * 2..i * 2 + 2], 16).map_err(|_| invalid())?;
    }
    Ok(raw)
}

pub struct LossRequest {
    pub permit: Id,
    pub worker: u8,
    pub binding: u64,
    pub area: Id,
    pub revision: u64,
}

pub struct Queue {
    child: Child,
    writer: Option<ChildStdin>,
    reader: BufReader<ChildStdout>,
    fault: bool,
}
impl Drop for Queue {
    fn drop(&mut self) {
        drop(self.writer.take());
        let _ = self.child.wait();
    }
}
impl Queue {
    /// Supply a trusted psql executable with service configuration outside the
    /// command line. Its account must only have the attester operations.
    pub fn start(command: &mut Command) -> io::Result<Self> {
        let mut child = command
            .args(["-X", "-w", "-qAt", "-v", "ON_ERROR_STOP=1", "-f", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let writer = child.stdin.take();
        let reader = BufReader::new(child.stdout.take().unwrap());
        Ok(Self {
            child,
            writer,
            reader,
            fault: false,
        })
    }
    fn exchange(&mut self, sql: &str) -> io::Result<Vec<String>> {
        if self.fault {
            return Err(invalid());
        }
        self.fault = true;
        let w = self.writer.as_mut().ok_or_else(invalid)?;
        writeln!(w, "{sql}\n\\echo AFW_END")?;
        w.flush()?;
        let mut rows = Vec::new();
        loop {
            let mut line = String::new();
            self.reader.by_ref().take(400).read_line(&mut line)?;
            if !line.ends_with('\n') {
                return Err(invalid());
            }
            let row = line.trim_end_matches(['\n', '\r']);
            if row == "AFW_END" {
                break;
            }
            if rows.len() >= 65 {
                return Err(invalid());
            }
            rows.push(row.to_owned());
        }
        self.fault = false;
        Ok(rows)
    }

    /// Read untrusted staged bytes in bounded pages. The supervisor supplies the
    /// authorized catalogue and must check historical identities before sealing.
    pub fn read_loss(
        &mut self,
        ctrl: &Controlled,
        r: &LossRequest,
        sources: &[crate::afq::Source],
    ) -> io::Result<crate::afq::Snapshot> {
        self.loss_bundle(ctrl, r, sources).map(|pair| pair.0)
    }

    /// The controller supplies trusted historical contexts in slot order and
    /// independently resolved catalogue entries, never copies of staged data.
    pub fn attest_loss(
        &mut self,
        ctrl: &mut Controlled,
        r: &LossRequest,
        sources: &[crate::afq::Source],
        history: &[[u8; 72]],
    ) -> io::Result<u64> {
        self.attest_history(
            ctrl,
            r,
            sources,
            history,
            &std::collections::BTreeMap::new(),
        )
    }

    fn attest_history(
        &mut self,
        ctrl: &mut Controlled,
        r: &LossRequest,
        sources: &[crate::afq::Source],
        history: &[[u8; 72]],
        attempts: &std::collections::BTreeMap<u64, Id>,
    ) -> io::Result<u64> {
        let (snapshot, digest) = self.loss_bundle(ctrl, r, sources)?;
        supervisor::verify_attempts(r.area, snapshot.intervals(), attempts)?;
        if snapshot.contexts() != Some(history) {
            return Err(invalid());
        }
        let mut catalogue = Vec::new();
        for s in sources {
            catalogue.extend(u64::from(s.index).to_le_bytes());
            catalogue.extend(s.instance);
            catalogue.extend(s.stream.to_le_bytes());
        }
        let args = format!(
            "{},{},{},{},{},{},{},{},{},{}",
            bytea(&r.permit),
            r.worker,
            bytea(&ctrl.id()),
            bytea(&ctrl.target()),
            ctrl.generation(),
            r.binding,
            bytea(&r.area),
            r.revision,
            bytea(&digest),
            bytea(&catalogue)
        );
        let prepare = format!("SELECT atomfast.attest_loss({args},0,''::bytea);");
        if self.exchange(&prepare)? != ["t"] {
            return Err(invalid());
        }
        let number = ctrl.record_snapshot(&snapshot)?;
        let finish = format!(
            "SELECT atomfast.attest_loss({args},{number},{});",
            bytea(&ctrl.head())
        );
        if self.exchange(&finish)? != ["t"] {
            return Err(invalid());
        }
        Ok(number)
    }

    fn loss_bundle(
        &mut self,
        ctrl: &Controlled,
        r: &LossRequest,
        sources: &[crate::afq::Source],
    ) -> io::Result<(crate::afq::Snapshot, [u8; 32])> {
        use sha2::{Digest, Sha256};
        let mut digest = Sha256::new();
        use atomfast_core::{
            fragment::{Fragment, WIDTH},
            loss::CAPACITY,
        };
        if r.worker > 1 || r.binding == 0 || r.revision == 0 || r.area == [0; 24] {
            return Err(invalid());
        }
        let mut summary = Vec::new();
        let mut details = Vec::new();
        let mut contexts = Vec::new();
        let mut cursor = (0u8, 0u64, 0usize);
        loop {
            let sql=format!("SELECT wire_hex FROM atomfast.loss_page({},{},{},{},{},{},{},{},{},{},{}) ORDER BY ord;",
             bytea(&r.permit),r.worker,bytea(&ctrl.id()),bytea(&ctrl.target()),ctrl.generation(),r.binding,bytea(&r.area),r.revision,cursor.0,cursor.1,cursor.2);
            let mut rows = self.exchange(&sql)?;
            if rows.pop().as_deref() != Some("done") || rows.len() > 32 || rows.len() % 2 != 0 {
                return Err(invalid());
            }
            for pair in rows.chunks_exact(2) {
                let mut wire = [0u8; WIDTH];
                for (half, row) in wire.chunks_exact_mut(WIDTH / 2).zip(pair) {
                    if row.len() != WIDTH || !row.bytes().all(|b| b.is_ascii_hexdigit()) {
                        return Err(invalid());
                    }
                    for (i, v) in half.iter_mut().enumerate() {
                        *v = u8::from_str_radix(&row[2 * i..2 * i + 2], 16)
                            .map_err(|_| invalid())?;
                    }
                }
                let part = Fragment::decode(&wire).ok_or_else(invalid)?;
                let k = part.key();
                let next = (k.kind, k.id, part.index());
                if next <= cursor
                    || k.instance != r.area
                    || k.revision != r.revision
                    || k.source != 1
                    || k.dictionary == 0
                {
                    return Err(invalid());
                }
                digest.update(wire);
                cursor = next;
                match k.kind {
                    15 if summary.len() < 15 => summary.push(part),
                    16 if details.len() < CAPACITY => details.push(part),
                    17 if contexts.len() < 16 => contexts.push(part),
                    _ => return Err(invalid()),
                }
            }
            if rows.len() < 32 {
                break;
            }
        }
        let snapshot =
            crate::afq::Snapshot::verify_with_contexts(&summary, &details, &contexts, sources)
                .ok_or_else(invalid)?;
        Ok((snapshot, digest.finalize().into()))
    }

    /// Rebuild a projection from the independent pin, never from the
    /// database's own counters. This produces no device receipt.
    pub fn restore_accounting(
        &mut self,
        ctrl: &Controlled,
        permit: Id,
        worker: u8,
        binding: u64,
        area: Id,
        allowed: u64,
    ) -> io::Result<usize> {
        if worker > 1 || binding == 0 || allowed == 0 {
            return Err(invalid());
        }
        let history = ctrl.snapshots(area)?;
        let projection = crate::afq::Replay::restore(area, &history).ok_or_else(invalid)?;
        let view = projection.visible(allowed);
        if view.rows.is_empty() {
            return Ok(0);
        }
        let mut sql = format!(
            "SELECT atomfast.restore_accounting({},{worker},{},{},{},{binding},{},ARRAY[",
            bytea(&permit),
            bytea(&ctrl.id()),
            bytea(&ctrl.target()),
            ctrl.generation(),
            bytea(&area)
        );
        for (j, r) in view.rows.iter().enumerate() {
            let s = r.source;
            let i = usize::from(s.index - 1);
            let pos = history
                .binary_search_by_key(&r.revision, crate::afq::Snapshot::revision)
                .map_err(|_| invalid())?;
            let b = history[pos].bytes();
            let mut row = vec![s.index];
            row.extend(s.instance);
            row.extend(s.stream.to_le_bytes());
            row.extend(r.revision.to_le_bytes());
            row.push(u8::from(s.event));
            for n in [r.total, r.unconfirmed, r.without_detail, s.dependencies] {
                row.extend(n.to_le_bytes());
            }
            row.extend(&b[256 + 2 * i..258 + 2 * i]);
            row.extend(&b[392 + 24 * i..408 + 24 * i]);
            for v in &r.intervals {
                row.extend(v.encode().ok_or_else(invalid)?);
            }
            if j != 0 {
                sql.push(',');
            }
            sql.push_str(&bytea(&row));
        }
        sql.push_str("]);");
        match self.exchange(&sql)?.as_slice() {
            [value] if value == &view.rows.len().to_string() => Ok(view.rows.len()),
            _ => Err(invalid()),
        }
    }

    /// Use the grant resolved from the protected S1 context, never an
    /// arbitrary sender connection. No row is distinct from an empty lookup.
    pub fn review_eviction(
        &mut self,
        ctrl: &Controlled,
        permit: Id,
        worker: u8,
        instance: Id,
        context: &[u8; 72],
        encoded: &[u8; 64],
    ) -> io::Result<crate::witness::Review> {
        let v = atomfast_core::loss::Interval::decode(encoded).ok_or_else(invalid)?;
        let binding = u64::from_le_bytes(context[56..64].try_into().unwrap());
        if context[..24] != ctrl.target()
            || context[48..56] != ctrl.generation().to_le_bytes()
            || binding == 0
            || context[24..32] != binding.to_le_bytes()
            || context[64..] != u64::from(v.context()).to_le_bytes()
            || worker > 1
            || v.stream != 1
            || v.event()
            || v.additional != 0
            || v.role != atomfast_core::loss::Role::Independent
        {
            return Err(invalid());
        }
        let query=format!("SELECT coalesce(encode(body,'hex'),'-') FROM atomfast.eviction_evidence({},{worker},{},{},{},{binding},{},{},{});",
            bytea(&permit),bytea(&ctrl.id()),bytea(&ctrl.target()),ctrl.generation(),bytea(&instance),v.first,v.version);
        let result = self.exchange(&query)?;
        let row = match result.as_slice() {
            [] => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "inactive or unrelated grant",
                ))
            }
            [s] if s == "-" => None,
            [s] => {
                let b = decode(s)?;
                let raw = atomfast_core::batch::Raw::decode(&b[..176]).ok_or_else(invalid)?;
                if raw.position.instance != instance
                    || raw.position.stream != v.stream
                    || raw.position.seq != v.first
                    || raw.position.version != v.version
                {
                    return Err(invalid());
                }
                Some((b[..176].try_into().unwrap(), b[176..].try_into().unwrap()))
            }
            _ => return Err(invalid()),
        };
        ctrl.review_eviction(instance, encoded, row)
    }

    /// Acknowledge only after settlement of the independent journal pin.
    pub fn settle_eviction(
        &mut self,
        ctrl: &mut Controlled,
        permit: Id,
        worker: u8,
        source: crate::witness::Eviction,
    ) -> io::Result<(crate::witness::Review, u64)> {
        ctrl.saved_review(&source)?;
        let result = self.review_eviction(
            ctrl,
            permit,
            worker,
            source.instance,
            &source.context,
            &source.encoded,
        )?;
        let ordinal = ctrl.record_review(source, result)?;
        Ok((result, ordinal))
    }

    /// Fetch up to 64 pending versions, append and settle each local intent,
    /// then confirm with one SQL transaction. Any indeterminate result is
    /// reconciled by reading pending again on a fresh connection.
    pub fn turn(&mut self, ctrl: &mut Controlled, permit: Id, worker: u8) -> io::Result<usize> {
        if worker > 1 {
            return Err(invalid());
        }
        let args = format!("{},{},{}", bytea(&permit), worker, bytea(&ctrl.id()));
        let grant = format!("{args},{},{}", bytea(&ctrl.target()), ctrl.generation());
        let query=format!("SELECT atomfast.can_attest({grant});\nSELECT encode(body,'hex') FROM atomfast.pending({args}) WHERE target={} AND generation={};",bytea(&ctrl.target()),ctrl.generation());
        let result = self.exchange(&query)?;
        match result.first().map(String::as_str) {
            Some("t") => (),
            Some("f") if result.len() == 1 => return Err(inactive_grant()),
            _ => return Err(invalid()),
        }
        let mut jobs = result[1..]
            .iter()
            .map(|s| decode(s))
            .collect::<io::Result<Vec<_>>>()?;
        if jobs.is_empty() {
            return Ok(0);
        }
        jobs.sort_by_key(order);
        let mut sql = String::from("BEGIN;\n");
        let generation = ctrl.generation();
        for job in &jobs {
            let instance = job[..24].try_into().unwrap();
            ctrl.append(Event::Register {
                generation,
                instance,
            })?;
            let event = event_for(job, generation);
            let ordinal = ctrl.append(event)?;
            writeln!(
                sql,
                "SELECT atomfast.attest({grant},{},{ordinal},{});",
                bytea(job),
                bytea(&ctrl.head())
            )
            .unwrap();
        }
        // Read authority again after the commit. A negative attestation alone
        // could also mean a dependency or evidence mismatch. Never resend here.
        write!(sql, "COMMIT;\nSELECT atomfast.can_attest({grant});").unwrap();
        let ack = self.exchange(&sql)?;
        confirm(&ack, jobs.len())
    }

    /// Bound work per grant, even when the first lane is backlogged.
    pub fn round(&mut self, c: &mut Controlled, grants: [Option<Id>; 2]) -> io::Result<[usize; 2]> {
        let mut done = [0; 2];
        let mut denied = None;
        for (lane, grant) in grants.into_iter().enumerate() {
            if let Some(token) = grant {
                match self.turn(c, token, lane as u8) {
                    Ok(n) => done[lane] = n,
                    Err(e) if e.kind() == io::ErrorKind::PermissionDenied => denied = Some(e),
                    Err(e) => return Err(e),
                }
            }
        }
        if let Some(e) = denied {
            return Err(e);
        }
        Ok(done)
    }
}

fn inactive_grant() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "inactive witness grant")
}

fn confirm(ack: &[String], expected: usize) -> io::Result<usize> {
    let Some((grant, results)) = ack.split_last() else {
        return Err(invalid());
    };
    if results.len() != expected || ack.iter().any(|v| !matches!(v.as_str(), "t" | "f")) {
        return Err(invalid());
    }
    if grant == "f" {
        return Err(inactive_grant());
    }
    if results.iter().any(|v| v == "f") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "witness attestation rejected",
        ));
    }
    Ok(results.len())
}

fn is_manifest(j: &[u8; 192]) -> bool {
    matches!(j[44], 7 | 8 | 10)
}
fn order(j: &[u8; 192]) -> (Id, u8, u64, u64, u32) {
    (
        <[u8; 24]>::try_from(&j[..24]).unwrap(),
        match j[44] {
            7 => 0,
            8 => 1,
            10 => 2,
            _ => 3,
        },
        if is_manifest(j) {
            u64::from_le_bytes(j[48..56].try_into().unwrap())
        } else {
            u64::from(u32::from_le_bytes(j[48..52].try_into().unwrap()))
        },
        u64::from_le_bytes(j[56..64].try_into().unwrap()),
        if is_manifest(j) {
            0
        } else {
            u32::from_le_bytes(j[52..56].try_into().unwrap())
        },
    )
}

fn event_for(job: &[u8; 192], generation: u64) -> Event {
    if is_manifest(job) {
        Event::Manifest {
            generation,
            evidence: *job,
        }
    } else {
        Event::RawVersion {
            generation,
            record: job[..176].try_into().unwrap(),
            clock: job[176..].try_into().unwrap(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn confirmation_requires_complete_rows_and_final_grant() {
        let check =
            |rows: &[&str]| confirm(&rows.iter().map(|r| r.to_string()).collect::<Vec<_>>(), 2);
        assert_eq!(
            check(&["t", "f", "f"]).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            check(&["t", "t", "f"]).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(check(&["t", "t", "t"]).unwrap(), 2);
        assert_eq!(
            check(&["t", "f", "t"]).unwrap_err().to_string(),
            "witness attestation rejected"
        );
        for rows in [
            &["t", "t"][..],
            &["t", "?", "f"],
            &["t", "t", ""],
            &["f"],
            &["t", "t", "t", "f"],
        ] {
            assert_eq!(check(rows).unwrap_err().kind(), io::ErrorKind::InvalidData);
        }
        assert_eq!(confirm(&vec!["t".into(); 65], 64).unwrap(), 64);
    }

    #[test]
    fn clock_before_rows_keeps_high_id_bits() {
        let job = |kind: u8, id: u64| {
            let mut j = [0; 192];
            j[44] = kind;
            j[48..56].copy_from_slice(&id.to_le_bytes());
            j
        };
        let mut jobs = [
            job(1, 1),
            job(10, 1 << 32),
            job(8, 1),
            job(7, 1),
            job(10, 2),
        ];
        jobs.sort_by_key(order);
        assert_eq!(
            jobs,
            [
                job(7, 1),
                job(8, 1),
                job(10, 2),
                job(10, 1 << 32),
                job(1, 1)
            ]
        );
        assert!(
            matches!(event_for(&jobs[3],5),Event::Manifest{generation:5,evidence} if evidence==jobs[3])
        );
        assert!(matches!(event_for(&jobs[4], 5), Event::RawVersion { .. }));
    }
}
