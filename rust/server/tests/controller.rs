use atomfast_server::witness::{Controlled, Event, Journal};
use std::time::{SystemTime, UNIX_EPOCH};
use std::{env, fs, io, path::PathBuf, process};

const TARGET: [u8; 24] = [1; 24];
const ID: [u8; 24] = [2; 24];

fn setup(tag: &str) -> io::Result<(PathBuf, PathBuf, [u8; 32])> {
    let root = env::var_os("AF_WITNESS_TEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(env::temp_dir);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let p = root.join(format!("controller-{tag}-{}-{stamp}", process::id()));
    let head = Journal::create(&p, TARGET, ID, 5)?.head();
    Ok((p.with_extension("control"), p, head))
}

fn register() -> Event {
    Event::Register {
        generation: 5,
        instance: [4; 24],
    }
}

#[test]
fn lock_generation_and_retry_after_restart() -> io::Result<()> {
    let (ctrl, journal, initial) = setup("restart")?;
    let mut c = Controlled::enroll(&ctrl, &journal, TARGET, ID, 5, initial)?;
    assert!(Controlled::open(&ctrl, &journal, TARGET, ID, 5).is_err());
    assert_eq!(c.append(register())?, 1);
    let head = c.head();
    assert_ne!(head, initial);
    drop(c);
    assert!(Controlled::open(&ctrl, &journal, TARGET, ID, 6).is_err());
    let mut c = Controlled::open(&ctrl, &journal, TARGET, ID, 5)?;
    assert_eq!(c.head(), head);
    assert_eq!(c.append(register())?, 1);
    assert_eq!(c.head(), head);
    Ok(())
}

#[test]
fn control_rejects_rolled_back_journal() -> io::Result<()> {
    let (ctrl, journal, initial) = setup("rollback")?;
    let old = journal.with_extension("old");
    fs::copy(&journal, &old)?;
    let mut c = Controlled::enroll(&ctrl, &journal, TARGET, ID, 5, initial)?;
    c.append(register())?;
    drop(c);
    fs::rename(&journal, journal.with_extension("current"))?;
    fs::rename(old, &journal)?;
    assert!(Controlled::open(&ctrl, &journal, TARGET, ID, 5).is_err());
    Ok(())
}

#[test]
fn missing_control_is_not_recreated() -> io::Result<()> {
    let (ctrl, journal, initial) = setup("missing")?;
    drop(Controlled::enroll(&ctrl, &journal, TARGET, ID, 5, initial)?);
    fs::rename(&ctrl, ctrl.with_extension("saved"))?;
    assert!(Controlled::open(&ctrl, &journal, TARGET, ID, 5).is_err());
    assert!(!ctrl.try_exists()?);
    Ok(())
}
