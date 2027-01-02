use std::{env, path::PathBuf, process::Command};

fn main() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().canonicalize().unwrap();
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
