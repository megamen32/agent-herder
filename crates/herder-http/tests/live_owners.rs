//! A running multi-owner process takes one more owner through `LiveOwners::add`,
//! without a restart: the readers see it, a duplicate is refused and changes nothing.
#![cfg(any(target_os = "linux", target_os = "macos"))]
use herder::{application::target_gate::acquire_pinned, store::Writer};
use rusqlite::{Connection, functions::FunctionFlags};
use serde_json::json;
use std::{
    fs::{self, OpenOptions},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

/// One AHAP owner profile of the shared authority, named by its instance.
fn owner_profile(root: &Path, db: &Path, gate: &Path, instance: &str) -> PathBuf {
    let profile = root.join(format!("{instance}.json"));
    let cfg = json!({
        "database": db, "gate": gate, "generation": "generation",
        "owner": {
            "kind": "chatgpt", "principal": "test-owner", "node": "http-node", "instance": instance,
            "code_home": root, "cwd": root,
            "executable": fs::canonicalize("/usr/bin/python3").unwrap(),
            "ahap_script": root.join("adapter.py"),
            "ahap_env": {"AHAP_BROWSER_PAGE_ID": instance}
        }
    });
    fs::write(&profile, cfg.to_string()).unwrap();
    fs::set_permissions(&profile, fs::Permissions::from_mode(0o600)).unwrap();
    profile
}

#[tokio::test]
async fn owner_added_to_a_running_process_is_read_without_restart() {
    let root = tempfile::Builder::new()
        .prefix("herder-live-owners-")
        .tempdir_in(std::env::var_os("HOME").unwrap())
        .unwrap();
    let db = root.path().join("state.db");
    drop(Writer::create_file(&db).unwrap());
    let conn = Connection::open(&db).unwrap();
    for (version, sql) in [
        (1, include_str!("../../herder/src/store/migration_v1_v2.sql")),
        (2, include_str!("../../herder/src/store/migration_v2_v3.sql")),
    ] {
        conn.create_scalar_function(
            "herder_writer_version",
            0,
            FunctionFlags::SQLITE_UTF8,
            move |_| Ok(version),
        )
        .unwrap();
        conn.execute_batch(sql).unwrap();
    }
    drop(conn);
    let gate = root.path().join("gate");
    let file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&gate)
        .unwrap();
    let meta = file.metadata().unwrap();
    let pin = acquire_pinned(&gate, meta.dev(), meta.ino()).unwrap();
    let mut writer = Writer::open_file(&db).unwrap();
    writer
        .initialize_fresh_stop_authority(&pin, "generation", "fixture")
        .unwrap();
    writer.migrate_search_v4(&pin).unwrap();
    drop(pin);
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/adapter.py"),
        root.path().join("adapter.py"),
    )
    .unwrap();
    let open = |instance: &str| {
        let profile = owner_profile(root.path(), &db, &gate, instance);
        herder::local_owner::scoped_profile::open_http_owner(&profile).unwrap()
    };

    let live = herder::local_owner::owner_multi::build_http(vec![open("first"), open("second")])
        .await
        .unwrap();
    let instances = |live: &herder::local_owner::owner_multi::LiveOwners| {
        live.readers().into_iter().map(|reader| reader.1).collect::<Vec<_>>()
    };
    assert_eq!(instances(&live), ["first", "second"]);

    live.add(open("third")).await.unwrap();
    assert_eq!(instances(&live), ["first", "second", "third"]);

    // A duplicate instance is refused, and the set stays as it was.
    assert!(live.add(open("second")).await.is_err());
    assert_eq!(instances(&live), ["first", "second", "third"]);
}
