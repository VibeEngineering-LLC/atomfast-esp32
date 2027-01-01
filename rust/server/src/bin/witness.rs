//! Receiver-side worker. Commands and the pinned head come from a trusted
//! local supervisor. Never accept these over a public socket.
use atomfast_server::witness::{Event, Journal};
use std::{
    env,
    io::{self, BufRead, Read, Write},
    path::Path,
};
fn bad() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "invalid witness request")
}
fn hex<const N: usize>(s: &str) -> io::Result<[u8; N]> {
    if s.len() != 2 * N || !s.is_ascii() {
        return Err(bad());
    }
    let mut out = [0; N];
    for (v, pair) in out.iter_mut().zip(s.as_bytes().chunks_exact(2)) {
        *v = u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).map_err(|_| bad())?
    }
    Ok(out)
}
fn text(h: [u8; 32]) -> String {
    h.iter().map(|v| format!("{v:02x}")).collect()
}
fn number(s: &str) -> io::Result<u64> {
    s.parse().map_err(|_| bad())
}
fn main() -> io::Result<()> {
    let args: Vec<_> = env::args().collect();
    if let [_, mode, ctrl, path, target, id, g, pin] = args.as_slice() {
        if mode != "enroll" {
            return Err(bad());
        }
        atomfast_server::witness::Controlled::enroll(
            Path::new(ctrl),
            Path::new(path),
            hex(target)?,
            hex(id)?,
            number(g)?,
            hex(pin)?,
        )?;
        return Ok(());
    }
    if let [_, mode, ctrl, path, target, id, g, permit, worker, site @ ..] = args.as_slice() {
        if !matches!(
            (mode.as_str(), site),
            ("work" | "drain" | "supervise" | "monitor", []) | ("cycle", [_, _, _, _, _])
        ) {
            return Err(bad());
        }
        let grants = match worker.as_str() {
            "0" => [Some(hex(permit)?), None],
            "1" => [None, Some(hex(permit)?)],
            "both" => {
                let (a, b) = permit.split_once(',').ok_or_else(bad)?;
                [Some(hex(a)?), Some(hex(b)?)]
            }
            _ => return Err(bad()),
        };
        if let [registry, anchor, volume, attachment, process] = site {
            use atomfast_server::witness::registry::{Mount, Registry};
            // Read the bounded private request before locking the registry.
            const LIMIT: usize = 256 * (1 + 64 + 16 + atomfast_core::loss::CAPACITY);
            let mut input = Vec::new();
            io::stdin()
                .lock()
                .take(LIMIT as u64 + 1)
                .read_to_end(&mut input)?;
            if input.len() > LIMIT || input.is_empty() {
                return Err(bad());
            }
            let observed = Mount {
                target: hex(target)?,
                volume: hex(volume)?,
                attachment: number(attachment)?,
                process: hex(process)?,
            };
            let mut output = Vec::new();
            {
                let mut reg = Registry::open(Path::new(registry), hex(anchor)?)?;
                let mut cycle = reg.open_cycle(
                    observed,
                    hex(id)?,
                    number(g)?,
                    Path::new(ctrl),
                    Path::new(path),
                )?;
                let mut queue =
                    atomfast_server::worker::Queue::start(&mut std::process::Command::new("psql"))?;
                let mut once = true;
                queue.monitor(
                    cycle.journal(),
                    grants,
                    input.as_slice(),
                    &mut output,
                    || std::mem::take(&mut once),
                )?;
            }
            if output.is_empty() {
                output.extend_from_slice(b"idle\n");
            }
            return io::stdout().lock().write_all(&output);
        }
        let mut c = atomfast_server::witness::Controlled::open(
            Path::new(ctrl),
            Path::new(path),
            hex(target)?,
            hex(id)?,
            number(g)?,
        )?;
        let mut queue =
            atomfast_server::worker::Queue::start(&mut std::process::Command::new("psql"))?;
        if mode == "monitor" {
            return queue.monitor(
                &mut c,
                grants,
                io::stdin().lock(),
                io::stdout().lock(),
                || true,
            );
        }
        if mode == "supervise" {
            return queue.supervise(&mut c, grants, io::stdin().lock(), io::stdout().lock());
        }
        loop {
            let n: usize = queue.round(&mut c, grants)?.into_iter().sum();
            if n == 0 {
                if mode == "drain" {
                    return Ok(());
                }
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
        }
    }
    let [_, mode, path, target, id, pin] = args.as_slice() else {
        return Err(bad());
    };
    let (path, target, id) = (Path::new(path), hex(target)?, hex(id)?);
    match mode.as_str() {
        "create" => {
            let j = Journal::create(path, target, id, number(pin)?)?;
            println!("{}", text(j.head()));
        }
        "inspect" => {
            let (head, n, g) = Journal::inspect(path, target, id, hex(pin)?)?;
            println!("{n} {g} {}", text(head));
        }
        "serve" => {
            let mut j = Journal::open(path, target, id, hex(pin)?)?;
            let mut input = io::stdin().lock();
            let mut out = io::stdout().lock();
            loop {
                let mut buf = Vec::new();
                if std::io::Read::take(&mut input, 512).read_until(b'\n', &mut buf)? == 0 {
                    break;
                }
                if buf.last() != Some(&b'\n') {
                    return Err(bad());
                }
                let line = std::str::from_utf8(&buf).map_err(|_| bad())?;
                let parts: Vec<_> = line.split_ascii_whitespace().collect();
                let event = match parts.as_slice() {
                    ["register", g, i] => Event::Register {
                        generation: number(g)?,
                        instance: hex(i)?,
                    },
                    ["restore", g, op] => Event::Restore {
                        expected: number(g)?,
                        operation: hex(op)?,
                    },
                    ["raw", g, row, clock] => Event::RawVersion {
                        generation: number(g)?,
                        record: hex(row)?,
                        clock: hex(clock)?,
                    },
                    _ => return Err(bad()),
                };
                let n = j.append(event)?;
                writeln!(out, "{n} {} {}", j.generation(), text(j.head()))?;
                out.flush()?;
            }
        }
        _ => return Err(bad()),
    }
    Ok(())
}
