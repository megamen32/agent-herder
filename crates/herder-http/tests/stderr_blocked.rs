//! A journal that stopped taking records must not stop the service.
//!
//! 2026-12-23 13:11: journald took no records for three minutes, the stderr of herder-http (a journal
//! stream) was full, and every direct `eprintln!` blocked its thread: start-up waited on the
//! "listening" line, shutdown on the "shutdown draining" lines. The service must serve and must
//! stop on SIGTERM even when nobody reads its stderr and the pipe is already full.
#![cfg(any(target_os = "linux", target_os = "macos"))]
use herder::{application::target_gate::acquire_pinned, store::Writer};
use rusqlite::{Connection, functions::FunctionFlags};
use serde_json::json;
use std::{
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A pipe nobody reads that is already full: any write to it blocks the writer.
fn full_pipe() -> (std::io::PipeReader, std::io::PipeWriter) {
    let (reader, mut writer) = std::io::pipe().unwrap();
    let written = Arc::new(AtomicU64::new(0));
    let counter = written.clone();
    let mut filler = writer.try_clone().unwrap();
    // Blocks for good once the pipe is full; it ends when the reader is dropped.
    std::thread::spawn(move || {
        while filler.write(&[b'x'; 4096]).is_ok() {
            counter.fetch_add(1, Ordering::SeqCst);
        }
    });
    let mut last = u64::MAX;
    while last != written.load(Ordering::SeqCst) {
        last = written.load(Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(300));
    }
    assert!(last > 0, "the pipe never took a byte");
    let _ = &mut writer;
    (reader, writer)
}

fn fixture(root: &Path) -> std::path::PathBuf {
    // The scoped gate demands a private directory; the host's umask may leave group bits on a new one.
    fs::set_permissions(root, fs::Permissions::from_mode(0o700)).unwrap();
    let db = root.join("state.db");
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
    let gate = root.join("gate");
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
    drop(pin);
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    fs::copy(fixtures.join("adapter.py"), root.join("adapter.py")).unwrap();
    // A checkout made with umask 002 leaves the copy group-writable, which the launch profile rejects.
    fs::set_permissions(root.join("adapter.py"), fs::Permissions::from_mode(0o700)).unwrap();
    let profile = root.join("owner.json");
    let cfg = json!({"database": db,"gate": gate,"generation":"generation","owner":{"kind":"chatgpt","principal":"test-owner","node":"http-node","instance":"fixture","code_home":root,"cwd":root,"executable":fs::canonicalize("/usr/bin/python3").unwrap(),"ahap_script":root.join("adapter.py"),"ahap_env":{"AHAP_BROWSER_PAGE_ID":"fixture"}}});
    fs::write(&profile, cfg.to_string()).unwrap();
    fs::set_permissions(&profile, fs::Permissions::from_mode(0o600)).unwrap();
    profile
}

/// Start herder-http with the given stderr, wait for /health, then stop it with SIGTERM.
async fn serve_then_stop(stderr: impl FnOnce(&Path) -> Stdio) {
    let root = tempfile::Builder::new()
        .prefix("herder-http-")
        .tempdir_in(std::env::var_os("HERDER_TEST_TMPDIR").or_else(|| std::env::var_os("HOME")).unwrap())
        .unwrap();
    let profile = fixture(root.path());
    // The host's ephemeral range overlaps the k3s NodePort range (30000-32767): skip it.
    let port = loop {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        if !(30000..=32767).contains(&port) {
            break port;
        }
    };
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_herder-http"));
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root.path())
        .args(["--listen", &format!("127.0.0.1:{port}"), "--trusted-owner-profile"])
        .arg(profile)
        .stderr(stderr(root.path()));
    let mut server = Server(cmd.spawn().unwrap());
    let started = Instant::now();
    let client = reqwest::Client::builder().timeout(Duration::from_secs(2)).build().unwrap();
    let mut served = false;
    while started.elapsed() < Duration::from_secs(40) {
        if let Ok(response) = client.get(format!("http://127.0.0.1:{port}/health")).send().await {
            served = response.status().is_success();
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert!(served, "the service never answered /health: {}", fs::read_to_string(root.path().join("stderr.log")).unwrap_or_default());
    // SIGTERM must end it even though the shutdown lines have nowhere to go.
    Command::new("kill").args(["-TERM", &server.0.id().to_string()]).status().unwrap();
    let ended = Instant::now();
    loop {
        if server.0.try_wait().unwrap().is_some() {
            break;
        }
        assert!(ended.elapsed() < Duration::from_secs(15), "the service did not stop on SIGTERM within 15 s");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Control: the same fixture with a stderr that is simply discarded serves and stops.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn control_with_a_discarded_stderr_serves_and_stops() {
    serve_then_stop(|root| Stdio::from(fs::File::create(root.join("stderr.log")).unwrap())).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_full_unread_stderr_neither_stops_start_nor_stop() {
    let (reader, writer) = full_pipe();
    serve_then_stop(|_| Stdio::from(writer)).await;
    drop(reader);
}
