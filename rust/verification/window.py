"""Snapshot the module and append the private-state Kani harness."""
from pathlib import Path
from hashlib import sha256
import argparse
HERE = Path(__file__).resolve().parent


def once(text, old, new):
    if text.count(old) != 1:
        raise ValueError(old)
    return text.replace(old, new)

source = HERE.parent / "gateway/src/f1_window.rs"
original = source.read_bytes()
prefix, rest = original.split(b"impl Window {", 1)
original = prefix + b"impl Window {" + rest.split(b"\n}", 1)[0] + b"\n}"
original += b"\r\n" if b"\r\n" in prefix else b"\n"
src = original.decode().replace("\r\n", "\n")
if sha256(src.encode()).hexdigest() != "66077e194bb38d15f627ef1b0d1005f06872c2e03bb20c359e7fce3c742f0b29":
    raise ValueError("review window changes before updating PIN")
args = argparse.ArgumentParser()
args.add_argument("output", type=Path)
args.add_argument("--fault", action="store_true")
options = args.parse_args()
out = options.output
if options.fault:
    src = once(src, "elapsed_us >= CLOSE_US", "elapsed_us > CLOSE_US")
out.mkdir(parents=True)
(out / "window.rs").write_bytes((src.encode() if options.fault else original) +
                               (HERE / "window_kani.rs").read_bytes())
(out / "Cargo.toml").write_bytes(b"""[workspace]
[package]
name = "window-check"
version = "0.1.0"
edition = "2021"
publish = false
[lib]
path = "window.rs"
""")
def projection(src):
    edits = []

    def change(old, new):
        nonlocal src
        src = once(src, old, new)
        edits.append((new, old))

    change("//! F1", "// F1")
    change("//! The", "// The")
    start = src.index("    pub const fn request")
    stop = src.index("    const fn expected")
    change(src[start:stop] + "    const fn expected(self) -> usize {",
           "    fn expected(self) -> (n: usize) ensures n == limit(self) {")
    change("pub const fn new(mode: Mode) -> Self {",
           "fn new(mode: Mode) -> (w: Self) ensures w.mode == mode, w.len == 0, "
           "!w.closed, w.last_us == 0, w.len <= limit(mode) {")
    change("pub fn byte(&mut self, elapsed_us: u64, value: u8) {",
           """fn byte(&mut self, elapsed_us: u64, value: u8)
        requires old(self).len <= limit(old(self).mode)
        ensures step(old(self), final(self), elapsed_us, value)
    {""")
    change("pub fn fault(&mut self) {", """fn fault(&mut self)
        ensures final(self).closed, final(self).buf == old(self).buf,
                final(self).len == old(self).len, final(self).last_us == old(self).last_us,
                final(self).mode == old(self).mode
    {""")
    change("pub fn finish(&mut self, elapsed_us: u64) -> Decision<'_> {",
           """fn finish(&mut self, elapsed_us: u64) -> (r: Decision<'_>)
        requires old(self).len <= limit(old(self).mode)
        ensures finish_step(old(self), final(self), elapsed_us, r)
    {""")
    change("core::mem::replace(&mut self.closed, true)", "self.closed; self.closed = true")
    change("self.mode == Mode::Inspect", "matches!(self.mode, Mode::Inspect)")
    change("&self.buf[..self.len]", "vstd::slice::slice_subrange(self.buf.as_slice(), 0, self.len)")
    check = src
    for new, old in reversed(edits):
        check = once(check, new, old)
    return src, check


projected, check = projection(src)
if check != src:
    raise ValueError("projection does not round-trip")
template = (HERE / "window.rs.in").read_text(encoding="utf-8")
(out / "check.rs").write_bytes(once(template, "// WINDOW", projected).encode())

for f in [source, *sorted(HERE.glob("*.*")), *sorted(out.glob("*.*"))]:
    print(sha256(f.read_bytes()).hexdigest(), f)
