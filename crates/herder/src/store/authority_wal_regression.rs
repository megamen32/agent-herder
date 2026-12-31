//! Exercise the real pooled store in separate processes, bypassing SQLite's
//! normal close-time checkpoint to model a service restart.
use super::*;
use std::os::unix::fs::MetadataExt;
use std::process::Command;

#[test]
fn deleted_wal_writes_survive_authority_restart() {
    const TEST: &str =
        "store::authority::wal_regression::deleted_wal_writes_survive_authority_restart";
    const DB: &str = "HERDER_TEST_DELETED_WAL_DB";
    const PHASE: &str = "HERDER_TEST_DELETED_WAL_PHASE";
    if let Some(path) = std::env::var_os(DB).map(PathBuf::from) {
        let expected = ["before", "after"];
        let phase = std::env::var(PHASE).unwrap();
        if phase == "competing-writer" {
            let error = Writer::open_file(&path)
                .err()
                .expect("second writer opened the live authority");
            assert!(
                error
                    .to_string()
                    .contains("Another herder owns the authority"),
                "{error}"
            );
            Writer::open_read_only(&path).unwrap();
            // A legacy client doesn't take the advisory claim. It still must
            // not be the last SQLite connection while the owner is alive.
            let old = Connection::open(&path).unwrap();
            let _: i32 = old
                .pragma_query_value(None, "user_version", |row| row.get(0))
                .unwrap();
            drop(old);
            assert!(path.with_file_name("state.db-wal").is_file());
        } else if phase == "write" {
            let init = Writer::open_file(&path).unwrap();
            init.connection()
                .query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()))
                .unwrap();
            drop(init);
            let meta = path.metadata().unwrap();
            register(&path, (meta.dev(), meta.ino())).unwrap();
            let mut writer = Writer::open_file(&path).unwrap();
            writer
                .put_setting_once("test", expected[0], expected[0], "now")
                .unwrap();
            std::fs::remove_file(path.with_file_name("state.db-wal")).unwrap();
            writer
                .put_setting_once("test", expected[1], expected[1], "now")
                .unwrap();
            drop(writer);
            let output = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", TEST, "--nocapture"])
                .env(PHASE, "competing-writer")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "second process: {}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        } else {
            let verify = |file: &Path| {
                let reader = Writer::open_read_only(file).unwrap();
                for key in expected {
                    assert_eq!(
                        reader.get_setting("test", key).unwrap().as_deref(),
                        Some(key)
                    );
                }
            };
            verify(&path);
            let saved = std::fs::read_dir(path.parent().unwrap())
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|file| {
                    file.file_name()
                        .unwrap()
                        .to_string_lossy()
                        .starts_with("authority-rescue-")
                })
                .collect::<Vec<_>>();
            assert_eq!(saved.len(), 1);
            verify(&saved[0]);
        }
        std::process::exit(0);
    }
    let (_dir, path, _gate) = crate::store::test_support::v4_fixture();
    for phase in ["write", "restart"] {
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST, "--nocapture"])
            .env(DB, &path)
            .env(PHASE, phase)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{phase}: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
