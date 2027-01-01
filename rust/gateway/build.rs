use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-env-changed=AF_F1_PEER_FILE");
    let peer = PathBuf::from(env::var_os("AF_F1_PEER_FILE")
        .expect("AF_F1_PEER_FILE must point to an external six-byte file"));
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().canonicalize().unwrap();
    assert!(peer.is_absolute() && peer.is_file() && !peer.canonicalize().unwrap().starts_with(&root)
            && peer.metadata().unwrap().len() == 6, "expected an external six-byte peer file");
    println!("cargo:rerun-if-changed={}", peer.display());
    if env::var_os("CARGO_FEATURE_F1_LOCAL").is_none() { return; }
    for path in ["../web", "../version.py", "../packed.py", "src/sta_versions.rs", "src/measure_form.js"] {
        println!("cargo:rerun-if-changed={path}");
    }
    println!("cargo:rerun-if-env-changed=PYTHON");
    let python = env::var_os("PYTHON").unwrap_or_else(|| "python".into());
    let out = env::var_os("OUT_DIR").unwrap();
    for script in ["version.py", "packed.py"] {
        let mut cmd = Command::new(&python);
        cmd.current_dir(&root).args(["-I", "-B", script]);
        if script == "packed.py" { cmd.arg(&out); }
        assert!(cmd.status().expect("Python 3 required").success(), "asset preparation failed");
    }
}
