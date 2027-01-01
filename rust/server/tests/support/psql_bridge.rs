//! Compile only for a disposable networkless fixture. No runtime endpoint overrides.
use std::process::Command;

fn main() {
    let id = env!("AF_TEST_PG_CONTAINER");
    let db = env!("AF_TEST_PG_DATABASE");
    assert_eq!(id.len(), 64);
    assert!(id.bytes().all(|b| b.is_ascii_hexdigit()));
    assert!(db
        .strip_prefix("af_accept_09_flow_")
        .is_some_and(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit())));
    let args = ["-X", "-w", "-qAt", "-v", "ON_ERROR_STOP=1", "-f", "-"];
    assert!(std::env::args().skip(1).eq(args));
    let docker = || {
        let mut c = Command::new(env!("AF_TEST_DOCKER"));
        c.args(["--context", "desktop-linux"]);
        c
    };
    let mode = docker()
        .args(["inspect", id, "--format", "{{.HostConfig.NetworkMode}}"])
        .output()
        .unwrap();
    assert!(mode.status.success() && mode.stdout == b"none\n");
    let status = docker()
        .args([
            "exec",
            "-i",
            id,
            "psql",
            "-d",
            db,
            "-c",
            "SET SESSION AUTHORIZATION af_witness_probe",
        ])
        .args(args)
        .status()
        .unwrap();
    std::process::exit(status.code().unwrap_or(1));
}
