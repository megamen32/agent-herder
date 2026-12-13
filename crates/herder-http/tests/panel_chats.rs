//! Real launcher, isolated private authority, curl and a loopback-only test issuer.
#![cfg(any(target_os = "linux", target_os = "macos"))]
use herder::{application::target_gate::acquire_pinned, store::Writer};
use rusqlite::{Connection, functions::FunctionFlags};
use std::{
    fs::{self, OpenOptions},
    io::{BufRead, BufReader},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    process::{Child, Command, Stdio},
};

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test]
async fn mounted_chats_returns_query_projection() {
    let root = tempfile::Builder::new()
        .prefix("herder-http-")
        .tempdir_in(std::env::var_os("HOME").unwrap())
        .unwrap();
    let db = root.path().join("state.db");
    drop(Writer::create_file(&db).unwrap());
    let conn = Connection::open(&db).unwrap();
    for (version, sql) in [
        (
            1,
            include_str!("../../herder/src/store/migration_v1_v2.sql"),
        ),
        (
            2,
            include_str!("../../herder/src/store/migration_v2_v3.sql"),
        ),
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
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    fs::copy(fixtures.join("adapter.py"), root.path().join("adapter.py")).unwrap();
    let profile = root.path().join("owner.json");
    use serde_json::{Value, json};
    use std::os::unix::fs::PermissionsExt;
    let cfg = json!({"database": db,"gate": gate,"generation":"generation","owner":{"kind":"chatgpt","principal":"test-owner","node":"http-node","instance":"fixture","code_home":root.path(),"cwd":root.path(),"executable":fs::canonicalize("/usr/bin/python3").unwrap(),"ahap_script":root.path().join("adapter.py"),"ahap_env":{"AHAP_BROWSER_PAGE_ID":"fixture"}}});
    fs::write(&profile, cfg.to_string()).unwrap();
    fs::set_permissions(&profile, fs::Permissions::from_mode(0o600)).unwrap();
    let mut server = Server(
        Command::new(env!("CARGO_BIN_EXE_herder-http"))
            .args(["--listen", "127.0.0.1:0", "--trusted-owner-profile"])
            .arg(profile)
            .env("HOME", root.path())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut line = String::new();
    let mut stderr = BufReader::new(server.0.stderr.take().unwrap());
    stderr.read_line(&mut line).unwrap();
    let drain = std::thread::spawn(move || std::io::copy(&mut stderr, &mut std::io::sink()));
    let addr = line
        .trim()
        .strip_prefix("herder-http: listening on ")
        .expect("fixture startup");
    let response = reqwest::get(format!(
        "http://{addr}/api/fleet/chats?search=target&limit=1"
    ))
    .await
    .unwrap();
    assert_eq!(response.status(), 200);
    let page: Value = response.json().await.unwrap();
    assert_eq!(page["sessions"], json!([]));
    assert_eq!(page["applied"]["search"], "target");
    assert_eq!(page["counts"]["total"], 0);
    let models = reqwest::get(format!("http://{addr}/api/models?harness=chatgpt"))
        .await
        .unwrap();
    assert!(matches!(models.status().as_u16(), 200 | 501));
    if models.status() == 200 {
        let models: serde_json::Value = models.json().await.unwrap();
        assert!(models["models"].is_array());
    }
    drop(server);
    drain.join().unwrap().unwrap();
}
