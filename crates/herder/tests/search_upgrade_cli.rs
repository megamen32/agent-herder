//! `herder_state_migrate upgrade-search` on a real v4 store whose profile names
//! it through a symlinked parent directory, as the production profiles do.
#![cfg(any(target_os = "linux", target_os = "macos"))]
use herder::{application::target_gate::acquire_pinned, store::Writer};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, symlink},
    path::Path,
    process::{Command, Output},
};

const GENERATION: &str = "upgrade-cli";

fn v4_store(directory: &Path) {
    fs::create_dir(directory).unwrap();
    fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).unwrap();
    let database = directory.join("state.db");
    drop(Writer::create_file(&database).unwrap());
    let connection = Connection::open(&database).unwrap();
    for script in [
        include_str!("../src/store/migration_v1_v2.sql"),
        include_str!("../src/store/migration_v2_v3.sql"),
    ] {
        connection.execute_batch(script).unwrap();
    }
    drop(connection);
    let gate_path = directory.join("gate");
    let gate_file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&gate_path)
        .unwrap();
    let meta = gate_file.metadata().unwrap();
    let gate = acquire_pinned(&gate_path, meta.dev(), meta.ino()).unwrap();
    let mut writer = Writer::open_file(&database).unwrap();
    assert!(
        writer
            .initialize_fresh_stop_authority(&gate, GENERATION, "now")
            .unwrap()
    );
    writer.migrate_search_v4(&gate).unwrap();
}

fn upgrade(root: &Path, authority: &Path, generation: &str) -> Output {
    let profile = root.join("profile.json");
    let body = json!({
        "database": authority.join("state.db"),
        "gate": authority.join("gate"),
        "generation": generation,
    });
    fs::write(&profile, body.to_string()).unwrap();
    Command::new(env!("CARGO_BIN_EXE_herder_state_migrate"))
        .args(["upgrade-search", "--trusted-owner-profile"])
        .arg(profile)
        .output()
        .unwrap()
}

#[test]
fn upgrade_works_through_a_symlinked_parent_and_a_refusal_names_its_cause() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    fs::create_dir(&home).unwrap();
    v4_store(&home.join("authority"));
    let link = root.path().join("link");
    symlink(&home, &link).unwrap();
    let authority = link.join("authority");

    let refused = upgrade(root.path(), &authority, "wrong-generation");
    assert!(!refused.status.success());
    let report: Value = serde_json::from_slice(&refused.stderr).unwrap();
    assert_eq!(report["error"], "authority_unavailable");
    assert!(!report["detail"].as_str().unwrap().is_empty(), "{report}");

    for (previous, changed) in [(4, true), (5, false)] {
        let done = upgrade(root.path(), &authority, GENERATION);
        assert!(
            done.status.success(),
            "{}",
            String::from_utf8_lossy(&done.stderr)
        );
        let report: Value = serde_json::from_slice(&done.stdout).unwrap();
        assert_eq!(
            report,
            json!({"schema_version": 5, "previous_version": previous, "changed": changed})
        );
    }
}
