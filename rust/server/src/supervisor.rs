//! Private local control pipe. One complete request before any journal operation.
use super::{invalid, Controlled, Id, LossRequest, Queue};
use crate::afq::Source;
use atomfast_core::loss::{attempt_number, Interval, CAPACITY};
use std::{
    collections::BTreeMap,
    io::{self, BufRead, Read, Write},
};

fn line(input: &mut impl BufRead) -> io::Result<Option<String>> {
    let mut row = String::new();
    if input.take(256).read_line(&mut row)? == 0 {
        return Ok(None);
    }
    if !row.ends_with('\n') || !row.is_ascii() {
        return Err(invalid());
    }
    Ok(Some(row))
}
fn num<T: std::str::FromStr>(s: &str) -> io::Result<T> {
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid());
    }
    s.parse().map_err(|_| invalid())
}
fn bytes<const N: usize>(s: &str) -> io::Result<[u8; N]> {
    if s.len() != N * 2 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid());
    }
    let mut out = [0; N];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).map_err(|_| invalid())?;
    }
    Ok(out)
}

pub(super) fn verify_attempts(
    area: Id,
    rows: &[Interval],
    attempts: &BTreeMap<u64, Id>,
) -> io::Result<()> {
    let mut seen = BTreeMap::new();
    for row in rows.iter().filter(|v| v.attempt != 0) {
        let id = *attempts.get(&row.basis).ok_or_else(invalid)?;
        if attempt_number(area, id) != Some(row.attempt) || seen.insert(row.basis, id).is_some() {
            return Err(invalid());
        }
    }
    if seen.len() != attempts.len() {
        return Err(invalid());
    }
    Ok(())
}

struct Job {
    poll: bool,
    req: LossRequest,
    sources: Vec<Source>,
    history: Vec<[u8; 72]>,
    attempts: BTreeMap<u64, Id>,
}
/// A single independently provisioned S1 binding. Never derive identities,
/// dependency bits or attempts from the remote candidate.
fn policy(
    header: &str,
    grants: [Option<Id>; 2],
    input: &mut impl BufRead,
    target: Id,
    generation: u64,
) -> io::Result<Job> {
    let fields: Vec<_> = header.split_ascii_whitespace().collect();
    let ["s1", lane, binding, area, floor, na] = fields.as_slice() else {
        return parse(header, grants, input);
    };
    let site = line(input)?.ok_or_else(invalid)?;
    let values: Vec<_> = site.split_ascii_whitespace().collect();
    let ["site", dest, g, instance, medium, slot, deps] = values.as_slice() else {
        return Err(invalid());
    };
    let slot: u64 = num(slot)?;
    let revision: u64 = num(binding)?;
    let zone: Id = bytes(area)?;
    let instance: Id = bytes(instance)?;
    let medium: [u8; 16] = bytes(medium)?;
    let deps: u64 = num(deps)?;
    if bytes::<24>(dest)? != target
        || num::<u64>(g)? != generation
        || target == [0; 24]
        || generation == 0
        || slot >= 16
        || deps > 1
        || instance == [0; 24]
        || zone == target
        || zone == instance
    {
        return Err(invalid());
    }
    let mut context = [0; 72];
    context[..24].copy_from_slice(&target);
    context[24..32].copy_from_slice(&revision.to_le_bytes());
    context[32..48].copy_from_slice(&medium);
    context[48..56].copy_from_slice(&generation.to_le_bytes());
    context[56..64].copy_from_slice(&revision.to_le_bytes());
    context[64..].copy_from_slice(&slot.to_le_bytes());
    // Keep framing, limits and duplicate checks identical to the full policy.
    let instance = super::hex(&instance);
    let body = format!(
        "source 1 {instance} 1 0\nsource 2 {instance} 8 {deps}\ncontext {}\n",
        super::hex(&context)
    );
    let job = parse(
        &format!("poll {lane} {revision} {area} {floor} 2 1 {na}"),
        grants,
        &mut body.as_bytes().chain(input),
    )?;
    for (&basis, &id) in &job.attempts {
        if basis >> 56 != slot || basis & ((1 << 56) - 1) == 0 || attempt_number(zone, id).is_none()
        {
            return Err(invalid());
        }
    }
    Ok(job)
}

fn parse(header: &str, grants: [Option<Id>; 2], input: &mut impl BufRead) -> io::Result<Job> {
    let parts: Vec<_> = header.split_ascii_whitespace().collect();
    let [mode @ ("loss" | "poll"), lane, binding, area, revision, ns, nc, na] = parts.as_slice()
    else {
        return Err(invalid());
    };
    let worker: u8 = num(lane)?;
    let permit = grants
        .get(usize::from(worker))
        .copied()
        .flatten()
        .ok_or_else(invalid)?;
    let req = LossRequest {
        permit,
        worker,
        binding: num(binding)?,
        area: bytes(area)?,
        revision: num(revision)?,
    };
    let (ns, nc, na): (usize, usize, usize) = (num(ns)?, num(nc)?, num(na)?);
    if !(1..=64).contains(&ns)
        || nc > 16
        || na > CAPACITY
        || req.binding == 0
        || req.revision == 0
        || req.area == [0; 24]
    {
        return Err(invalid());
    }
    let mut sources = Vec::new();
    let mut history = Vec::new();
    let mut attempts = BTreeMap::new();
    for i in 0..ns + nc + na {
        let row = line(input)?.ok_or_else(invalid)?;
        let fields: Vec<_> = row.split_ascii_whitespace().collect();
        match fields.as_slice() {
            ["source", index, instance, stream, deps] if i < ns => {
                let stream = num(stream)?;
                if !matches!(stream, 1 | 8) {
                    return Err(invalid());
                }
                sources.push(Source {
                    index: num(index)?,
                    instance: bytes(instance)?,
                    stream,
                    event: stream == 8,
                    dependencies: num(deps)?,
                });
            }
            ["context", ctx] if i >= ns && i < ns + nc => history.push(bytes(ctx)?),
            ["attempt", basis, id] if i >= ns + nc => {
                if attempts.insert(num(basis)?, bytes(id)?).is_some() {
                    return Err(invalid());
                }
            }
            _ => return Err(invalid()),
        }
    }
    Ok(Job {
        poll: *mode == "poll",
        req,
        sources,
        history,
        attempts,
    })
}
impl Queue {
    fn process_loss(&mut self, c: &mut Controlled, job: &Job) -> io::Result<Option<(u64, u64)>> {
        use super::bytea;
        let r = &job.req;
        let revision = if job.poll {
            let sql = format!(
                "SELECT atomfast.poll_loss({},{},{},{},{},{},{},{});",
                bytea(&r.permit),
                r.worker,
                bytea(&c.id()),
                bytea(&c.target()),
                c.generation(),
                r.binding,
                bytea(&r.area),
                r.revision
            );
            let rows = self.exchange(&sql)?;
            let [value] = rows.as_slice() else {
                return Err(invalid());
            };
            let candidate: u64 = num(value)?;
            if candidate == 0 {
                return Ok(None);
            }
            if candidate < r.revision {
                return Err(invalid());
            }
            candidate
        } else {
            r.revision
        };
        let request = LossRequest { revision, ..*r };
        let ordinal =
            self.attest_history(c, &request, &job.sources, &job.history, &job.attempts)?;
        Ok(Some((revision, ordinal)))
    }

    /// One independent policy per process. Read to EOF before any journal
    /// operation. A change of authority requires a new trusted input.
    pub fn monitor(
        &mut self,
        c: &mut Controlled,
        grants: [Option<Id>; 2],
        mut input: impl BufRead,
        mut output: impl Write,
        mut running: impl FnMut() -> bool,
    ) -> io::Result<()> {
        let header = line(&mut input)?.ok_or_else(invalid)?;
        let job = policy(&header, grants, &mut input, c.target(), c.generation())?;
        if !job.poll || line(&mut input)?.is_some() {
            return Err(invalid());
        }
        while running() {
            let done = self.round(c, grants)?;
            if let Some((rev, n)) = self.process_loss(c, &job)? {
                writeln!(output, "loss {} {rev} {n}", job.req.worker)?;
                output.flush()?;
            } else if done == [0, 0] {
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
        }
        Ok(())
    }

    /// Only for a trusted, private supervisor pipe. Fail closed on lost framing.
    pub fn supervise(
        &mut self,
        c: &mut Controlled,
        grants: [Option<Id>; 2],
        mut input: impl BufRead,
        mut output: impl Write,
    ) -> io::Result<()> {
        while let Some(header) = line(&mut input)? {
            if header.trim_end() == "round" {
                let [a, b] = self.round(c, grants)?;
                writeln!(output, "round {a} {b}")?;
            } else {
                let job = policy(&header, grants, &mut input, c.target(), c.generation())?;
                match self.process_loss(c, &job)? {
                    Some((rev, n)) => writeln!(output, "loss {} {rev} {n}", job.req.worker)?,
                    None => writeln!(output, "idle")?,
                }
            }
            output.flush()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atomfast_core::loss::{attempt_id, Role, RESTORE_UNCERTAIN};

    #[test]
    fn bounded_control_pipe_rejects_partial_or_extra_fields() {
        let grants = [None, Some([3; 24])];
        let header = format!("loss 1 6 {} 3 1 1 0", "15".repeat(24));
        let body = format!(
            "source 1 {} 1 0\ncontext {}\n",
            "09".repeat(24),
            "00".repeat(72)
        );
        assert!(parse(&header, grants, &mut body.as_bytes()).is_ok());
        for n in 0..body.len() {
            assert!(parse(&header, grants, &mut &body.as_bytes()[..n]).is_err());
        }
        for h in [
            header.clone() + " x",
            header.replace(" 1 1 0", " 65 1 0"),
            header.replace(" 1 1 0", " 1 17 0"),
            header.replace(" 1 1 0", " 1 1 16318"),
            header.replace("loss 1", "loss 0"),
        ] {
            assert!(parse(&h, grants, &mut body.as_bytes()).is_err());
        }
        assert!(line(&mut ("a".repeat(256) + "\n").as_bytes()).is_err());
    }

    #[test]
    fn installed_s1_binds_both_streams_and_exact_slot() {
        let area = [21; 24];
        let id = attempt_id(area, 13).unwrap();
        let header = format!("s1 0 6 {} 4 1", super::super::hex(&area));
        let site = format!(
            "site {} 5 {} {} 15 1\nattempt {} {}\n",
            "01".repeat(24),
            "09".repeat(24),
            "03".repeat(16),
            (15u64 << 56) | 11,
            super::super::hex(&id)
        );
        let run =
            |h: &str, b: &str| policy(h, [Some([7; 24]), None], &mut b.as_bytes(), [1; 24], 5);
        let job = run(&header, &site).unwrap();
        assert!(job.poll);
        assert_eq!(
            (job.req.area, job.req.revision, job.req.binding),
            (area, 4, 6)
        );
        assert_eq!(
            job.sources
                .iter()
                .map(|s| (s.index, s.instance, s.stream, s.event, s.dependencies))
                .collect::<Vec<_>>(),
            [(1, [9; 24], 1, false, 0), (2, [9; 24], 8, true, 1)]
        );
        let mut expected = [0; 72];
        expected[..24].fill(1);
        expected[24] = 6;
        expected[32..48].fill(3);
        expected[48] = 5;
        expected[56] = 6;
        expected[64] = 15;
        assert_eq!(job.history, [expected]);
        assert_eq!(job.attempts[&((15u64 << 56) | 11)], id);
        for bad in [
            site.replace(" 5 ", " 8 "),
            site.replace(&"01".repeat(24), &"02".repeat(24)),
            site.replace(" 15 1", " 16 1"),
            site.replace(" 15 1", " 15 2"),
            site.replace(&"09".repeat(24), &"00".repeat(24)),
            site.replace("site ", "source "),
            site.replace(&super::super::hex(&id), &"00".repeat(24)),
            site.replace(&((15u64 << 56) | 11).to_string(), "11"),
            site.lines().next().unwrap().to_string() + "\n",
        ] {
            assert!(run(&header, &bad).is_err(), "{bad}");
        }
        assert!(run(&header.replace("s1 0", "s1 1"), &site).is_err());
        assert!(run(&header.replace(" 4 1", " 4 16318"), &site).is_err());
    }

    #[test]
    fn attempts_use_full_area_prefix_number_and_basis() {
        let area = [21; 24];
        let basis = (1 << 56) | 11;
        let row = Interval {
            stream: 1,
            boot: 0,
            start_us: 0,
            end_us: 0,
            first: 1,
            version: 1,
            basis,
            attempt: 13,
            flags: RESTORE_UNCERTAIN,
            role: Role::Independent,
            additional: 0,
        };
        let id = attempt_id(area, 13).unwrap();
        let checked = |m| verify_attempts(area, &[row], &m);
        assert!(checked(BTreeMap::from([(basis, id)])).is_ok());
        assert!(checked(BTreeMap::new()).is_err());
        for pair in [
            (11, id),
            (basis, attempt_id([22; 24], 13).unwrap()),
            (basis, attempt_id(area, 14).unwrap()),
        ] {
            assert!(checked(BTreeMap::from([pair])).is_err());
        }
        assert!(checked(BTreeMap::from([(basis, id), (12, id)])).is_err());
    }
}
