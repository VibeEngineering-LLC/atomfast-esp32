"""Prepare a fresh, isolated proof directory. Invoke with Python -I -B."""
from hashlib import sha256
from pathlib import Path


HERE = Path(__file__).resolve().parent
SOURCE = HERE.parent / "core/src/decoder.rs"
PIN = "4998c93740046a27b4e1779ac169465c368d8f7de907102be72f27890feb410f"


def once(text, old, new):
    if text.count(old) != 1:
        raise ValueError(old)
    return text.replace(old, new)


def project(src):
    """Every substitution is checked in both directions against the pinned module."""
    replacements = []
    def change(old, new):
        nonlocal src
        src = once(src, old, new)
        replacements.append((new, old))

    change("//! UUIDs", "// UUIDs")
    for name in ("rate_usvh", "dose_msv"):
        change(f"{name}: f32,", f"{name}: u32,")
        change(f"let {name} = f32::from_le_bytes", f"let {name} = bits")
        change(f"!{name}.is_finite() || {name} < 0.0",
               f"{name} >= 0x7f800000 && {name} != 0x80000000")
    change("rate_usvh > 1000.0", "rate_usvh > 0x447a0000 && rate_usvh != 0x80000000")
    change("u16::from_le_bytes", "count")
    change("cps: f32,", "cps: u32,")
    change("f32::from(pulses_2s) / 2.0", "pulses_2s as u32")
    change("(raw[11] <= 100).then_some(raw[11])", "if raw[11] <= 100 { Some(raw[11]) } else { None }")
    change("raw[12] as i8", "#[verifier::truncate] (raw[12] as i8)")
    change("    Ok(Sample {", """    let t = raw[12];
    assert((t as i8) as int == (if t < 128 { t as int } else { t as int - 256 })) by(bit_vector);
    Ok(Sample {""")
    change("active.ok_or(NoSession)?", "match active { Some(s) => s, None => return Err(NoSession) }")
    change("let raw: [u8; 13] = event.payload.try_into().map_err(|_| WrongLength)?;",
           "if event.payload.len() != 13 { return Err(WrongLength); }\n"
           "    let raw: [u8; 13] = [" + ", ".join(f"event.payload[{i}]" for i in range(13)) +
           "];\n    assert(raw@ =~= event.payload@);")
    for fn, spec in [("decode", "live(active, event, r)"), ("decode_body", "packet(raw@, r)")]:
        line = next(s for s in src.splitlines() if f"fn {fn}(" in s)
        change(line, line.split(" -> ")[0] + " -> (r: Result<Sample, DecodeError>)\n    ensures " + spec + "\n{")
    return src, replacements



def prepare(out, fault):
    original = SOURCE.read_bytes()
    src = original.decode().replace("\r\n", "\n")
    if sha256(src.encode()).hexdigest() != PIN:
        raise ValueError("review decoder changes before updating PIN")
    if fault:
        src = once(src, "flags: raw[0]", "flags: raw[11]")
    projected, inverse = project(src)
    check = projected
    for new, old in reversed(inverse):
        check = once(check, new, old)
    if check != src:
        raise ValueError("projection does not round-trip")
    template = (HERE / "contract.rs.in").read_text(encoding="utf-8")
    out.mkdir(parents=True)
    (out / "check.rs").write_bytes(once(template, "// DECODER", projected).encode())
    (out / "decoder.rs").write_bytes(src.encode() if fault else original)
    (out / "kani.rs").write_bytes((HERE / "kani.rs").read_bytes())
    (out / "Cargo.toml").write_bytes(b"""[workspace]
[package]
name = "decoder-check"
version = "0.1.0"
edition = "2021"
publish = false
[lib]
path = "kani.rs"
""")
    for f in [SOURCE, *sorted(HERE.glob("*.*")), *sorted(out.glob("*.*"))]:
        print(sha256(f.read_bytes()).hexdigest(), f)


if __name__ == "__main__":
    import argparse
    args = argparse.ArgumentParser()
    args.add_argument("output", type=Path)
    args.add_argument("--fault", action="store_true")
    options = args.parse_args()
    prepare(options.output, options.fault)
