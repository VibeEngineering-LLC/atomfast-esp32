"""Run the two pinned source checks with Verus on Windows and Kani in WSL."""
import argparse
from hashlib import sha256
import json
import os
from pathlib import Path
import re
import subprocess
import sys

HERE = Path(__file__).resolve().parent
RUST = HERE.parent


def snapshot(path, files):
    values = {str(f): sha256(f.read_bytes()).hexdigest() for f in files}
    path.write_text(json.dumps(values, indent=2) + "\n", encoding="utf-8")
    return values


def run(folder, name, cmd, env, code=0):
    print(folder.name, name, flush=True)
    with (folder / (name + ".log")).open("xb") as log, (folder / (name + ".err")).open("xb") as err:
        result = subprocess.run(cmd, cwd=folder, env=env, stdout=log, stderr=err)
    (folder / (name + ".exit")).write_text(str(result.returncode) + "\n", encoding="ascii")
    output = (folder / (name + ".log")).read_text(encoding="utf-8", errors="replace")
    output += "\n" + (folder / (name + ".err")).read_text(encoding="utf-8", errors="replace")
    if result.returncode != code:
        raise RuntimeError(f"{folder}/{name}.log exit {result.returncode}\n{output[-800:]}")
    return output


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("output", type=Path)
    parser.add_argument("--tools", type=Path, required=True)
    parser.add_argument("--kani-env", required=True, help="absolute WSL path to env.sh")
    parser.add_argument("--mutations", action="store_true")
    args = parser.parse_args()
    tools = args.tools.resolve()
    verus = tools / "verus-x86/verus-x86-win/verus.exe"
    env = dict(os.environ, RUSTUP_HOME=str(tools / "rustup"), CARGO_HOME=str(tools / "cargo"))
    env["PATH"] = str(tools / "cargo/bin") + os.pathsep + env["PATH"]
    out = args.output.resolve()
    out.mkdir(parents=True)
    inputs = [RUST / "core/src/decoder.rs", RUST / "gateway/src/f1_window.rs",
              *sorted(HERE.glob("*.*")), verus, verus.with_name("z3.exe"),
              verus.with_name("rust_verify.exe"), verus.with_name("vstd.vir")]
    before = snapshot(out / "before.json", inputs)
    cases = [
        ("ble", "prepare.py", ["fields", "header"], 19, "packet(raw@, r)", "flags byte"),
        ("window", "window.py", ["verification::step", "verification::close"], 14,
         "step(old(self)", "byte count"),
    ]
    try:
        run(out, "version", [verus, "--version"], env)
        for fault in ([False, True] if args.mutations else [False]):
            for label, script, names, count, post, message in cases:
                case = label + ("-fault" if fault else "")
                folder = out / case
                run(out, case, [sys.executable, "-I", "-B", HERE / script, folder] +
                    (["--fault"] if fault else []), env)
                generated = list(folder.glob("*.*"))
                first = snapshot(folder / "before.json", generated)
                try:
                    v = run(folder, "verus", [verus, "--crate-type", "lib", "check.rs"], env, int(fault))
                    required = f"verification results:: {count - int(fault)} verified, {int(fault)} errors"
                    if required not in v or (fault and ("postcondition not satisfied" not in v or post not in v)):
                        raise RuntimeError(f"{case}: unexpected Verus result")
                    k = run(folder, "kani", ["wsl.exe", "-d", "Ubuntu", "--cd", folder, "--exec",
                            "bash", "-ec", 'source "$1"; export CARGO_NET_OFFLINE=true; '
                            'exec cargo kani -Z concrete-playback --concrete-playback=print',
                            "verify", args.kani_env], env, int(fault))
                    found = re.findall(r"^Checking harness (.+)\.\.\.", k, re.M)
                    if sorted(found) != sorted(names) or "Kani Rust Verifier 0.69.0" not in k:
                        raise RuntimeError(f"{case}: missing harness or wrong Kani version")
                    if fault:
                        if f'Failed Checks: "{message}"' not in k or "1 failures, 2 total." not in k:
                            raise RuntimeError(f"{case}: missing mutation diagnostic")
                    elif "Complete - 2 successfully verified harnesses, 0 failures, 2 total." not in k:
                        raise RuntimeError(f"{case}: incomplete Kani run")
                finally:
                    if snapshot(folder / "after.json", generated) != first:
                        raise RuntimeError(f"{case}: generated input changed")
    finally:
        if snapshot(out / "after.json", inputs) != before:
            raise RuntimeError("inputs changed during verification")
    print("Verified BLE decoder and F1 window", flush=True)


if __name__ == "__main__":
    main()
