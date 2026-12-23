//! Owner-to-runner boundary for the ZCode writer, on the built binaries. The owner starts the
//! Rust runner from a profile with no `ahap_script`, and the owner claims the writer generation
//! in the lease journal. The runner itself is the real `herder_zcode_ahap`.
use super::*;
use herder::{
    adapters::external_registry::Backend,
    application::adapter_lease::{Phase, Step, Store},
};
use serde_json::json;
use std::{
    io::{self, Read, Write},
    path::Path,
    process::Child,
    time::Duration,
};

const NODE: &str = "node";
const INSTANCE: &str = "zcode-official";
const READY: Step = Step::Checked {
    capabilities: true,
    exact_read: true,
    subscriptions: 1,
};

/// A scoped profile for a ZCode owner whose executable is the Rust runner itself.
/// The binary is copied into the fixture so that every ancestor is trusted by the profile check.
fn zcode_profile(f: &Fixture) {
    let runner = f.root.join("herder_zcode_ahap");
    fs::copy(env!("CARGO_BIN_EXE_herder_zcode_ahap"), &runner).unwrap();
    fs::set_permissions(&runner, fs::Permissions::from_mode(0o755)).unwrap();
    let json = json!({"database": f.db, "gate": f.gate, "generation": "generation", "owner": {
        "kind": "zcode",
        "principal": "owner",
        "node": NODE,
        "instance": INSTANCE,
        "executable": runner,
        "code_home": f.root,
        "cwd": f.root,
        "ahap_env": {"AHAP_ZCODE_TRANSPORT": "official-server", "AHAP_ZCODE_CWD": f.root},
    }});
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true).mode(0o600);
    write!(options.open(f.root.join("owner.json")).unwrap(), "{json}").unwrap();
}

fn lease_dir(f: &Fixture) -> PathBuf {
    f.root.join("adapter-lease")
}

fn owner(f: &Fixture) -> Child {
    Command::new(env!("CARGO_BIN_EXE_herder_native_stdio"))
        .arg("--trusted-owner-profile")
        .arg(f.root.join("owner.json"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

/// Closing stdin ends the owner; the stderr it printed during startup is returned.
fn finish(mut child: Child) -> String {
    drop(child.stdin.take());
    let out = child.wait_with_output().unwrap();
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// The runner exits on stdin EOF and then releases the writer lock. Waiting for that release
/// is waiting for the proof itself, not for a fixed delay.
fn wait_writer_released(dir: &Path) {
    let lock = Store::new(dir, NODE, INSTANCE)
        .unwrap()
        .writer_lock()
        .unwrap();
    for _ in 0..1000 {
        if lock.try_lock().is_ok() {
            lock.unlock().unwrap();
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("the writer lock is still held after the owner ended");
}

/// The journal opens the claimed generation for sends, and the same gate that a runner's send
/// passes through accepts a write under it.
fn assert_sends_open(dir: &Path, generation: u64) {
    let store = Store::new(dir, NODE, INSTANCE).unwrap();
    let journal = store.load().unwrap();
    assert_eq!(
        (journal.generation, journal.owner, journal.phase),
        (generation, Backend::Rust, Phase::Active)
    );
    let input = format!("probe-{generation}");
    store
        .send(&journal, "s1", &input, || Ok("receipt".into()))
        .expect("sends open for the claimed generation");
}

#[test]
fn owner_claims_the_writer_generation_and_a_restart_opens_the_next() {
    let f = Fixture::new();
    f.migrate_v4();
    zcode_profile(&f);
    let dir = lease_dir(&f);

    let first = finish(owner(&f));
    assert!(
        first.contains("owner writer lease claimed generation=1"),
        "{first}"
    );
    assert!(
        first.contains("owner writer lease ready generation=1"),
        "{first}"
    );
    assert_sends_open(&dir, 1);
    wait_writer_released(&dir);

    let second = finish(owner(&f));
    assert!(
        second.contains("owner writer lease ready generation=2"),
        "{second}"
    );
    assert_sends_open(&dir, 2);
}

#[test]
fn a_live_writer_lock_leaves_the_owner_read_only_with_the_reason() {
    let f = Fixture::new();
    f.migrate_v4();
    zcode_profile(&f);
    let dir = lease_dir(&f);
    fs::create_dir(&dir).unwrap();
    let live = Store::new(&dir, NODE, INSTANCE)
        .unwrap()
        .writer_lock()
        .unwrap();
    live.try_lock().unwrap();

    let stderr = finish(owner(&f));
    assert!(
        stderr.contains("owner writer lease unavailable") && stderr.contains("writer lock is held"),
        "{stderr}"
    );
    assert!(!stderr.contains("claimed generation="), "{stderr}");
    let journal = Store::new(&dir, NODE, INSTANCE).unwrap().load().unwrap();
    assert_eq!((journal.generation, journal.phase), (0, Phase::Draining));
}

#[test]
fn a_pending_send_keeps_its_generation_across_restart() {
    let f = Fixture::new();
    f.migrate_v4();
    zcode_profile(&f);
    let dir = lease_dir(&f);
    fs::create_dir(&dir).unwrap();
    let store = Store::new(&dir, NODE, INSTANCE).unwrap();
    let journal = store.load().unwrap();
    let journal = store.lifecycle(&journal, || Ok(Step::FreshReader)).unwrap();
    let journal = store.start(&journal, Backend::Rust, |_| Ok(())).unwrap();
    let journal = store.lifecycle(&journal, || Ok(READY)).unwrap();
    assert!(
        store
            .send(&journal, "s1", "i1", || Err(io::Error::other(
                "unknown outcome"
            )))
            .is_err()
    );
    drop(store);

    let stderr = finish(owner(&f));
    assert!(
        stderr.contains("owner writer lease claimed generation=1"),
        "{stderr}"
    );
    let journal = Store::new(&dir, NODE, INSTANCE).unwrap().load().unwrap();
    assert_eq!(journal.generation, 1);
    assert_eq!(journal.pending.as_deref(), Some("i1"));
}

/// Answered only once the owner has built its adapter and reached serving: the same
/// `server/discover` round trip the owner tests use. Reads exactly one reply line.
fn serving_owner(child: &mut Child) -> String {
    let meta = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {},
        "io.modelcontextprotocol/clientInfo": {"name": "lease-fixture", "version": "1"},
    });
    let request =
        json!({"jsonrpc": "2.0", "id": 1, "method": "server/discover", "params": {"_meta": meta}});
    writeln!(child.stdin.as_mut().unwrap(), "{request}").unwrap();
    let stdout = child.stdout.as_mut().unwrap();
    let mut line = Vec::new();
    let mut byte = [0u8];
    while stdout.read(&mut byte).unwrap() == 1 && byte[0] != b'\n' {
        line.push(byte[0]);
    }
    String::from_utf8(line).unwrap()
}

/// In steady state the owner has dropped its own descriptor, so a held lock can only be the
/// runner's inherited copy. Checked only after the owner serves, never during its startup.
#[test]
fn the_runner_keeps_the_writer_lock_while_the_owner_lives() {
    let f = Fixture::new();
    f.migrate_v4();
    zcode_profile(&f);
    let dir = lease_dir(&f);
    let mut child = owner(&f);
    let reply = serving_owner(&mut child);
    assert!(reply.contains("\"result\""), "{reply}");

    let lock = Store::new(&dir, NODE, INSTANCE)
        .unwrap()
        .writer_lock()
        .unwrap();
    assert!(
        matches!(lock.try_lock(), Err(std::fs::TryLockError::WouldBlock)),
        "the running owner must leave the writer lock to its runner"
    );
    let stderr = finish(child);
    assert!(
        stderr.contains("owner writer lease claimed generation=1"),
        "{stderr}"
    );
    wait_writer_released(&dir);
}

/// The protected profile cannot forge the lease: the lease variables are not profile keys.
#[test]
fn a_profile_cannot_set_the_lease_variables() {
    let f = Fixture::new();
    f.migrate_v4();
    zcode_profile(&f);
    let path = f.root.join("owner.json");
    let mut json: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    json["owner"]["ahap_env"]["AHAP_ZCODE_LEASE_GENERATION"] = json!("7");
    let mut options = OpenOptions::new();
    options.write(true).truncate(true).mode(0o600);
    write!(options.open(&path).unwrap(), "{json}").unwrap();

    let stderr = finish(owner(&f));
    assert!(
        stderr.contains("unsupported adapter environment key AHAP_ZCODE_LEASE_GENERATION"),
        "{stderr}"
    );
    let dir = lease_dir(&f);
    assert!(
        !dir.exists(),
        "no lease directory may be created for a forged profile"
    );
}
