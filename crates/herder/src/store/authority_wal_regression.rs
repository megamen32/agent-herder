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
        if phase == "client" {
            let wal = path.with_file_name("state.db-wal");
            let inode = wal.metadata().unwrap().ino();
            let mut client = Writer::open_file(&path).unwrap();
            client
                .put_setting_once("test", "client", "client", "now")
                .unwrap();
            drop(client);
            assert_eq!(wal.metadata().unwrap().ino(), inode);
            let meta = path.metadata().unwrap();
            let error = register(&path, (meta.dev(), meta.ino()))
                .expect_err("second serving owner claimed the live authority");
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
            assert_eq!(wal.metadata().unwrap().ino(), inode);
        } else if phase == "detached-client" {
            let error = Writer::open_file(&path)
                .err()
                .expect("client opened a detached authority");
            assert!(error.to_string().contains("are changing"), "{error}");
            assert!(!path.with_file_name("state.db-wal").exists());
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
            // The profile validator opens SQLite directly, outside the pool
            // and the recovery lease. Keep its read transaction alive across
            // the unlink and the first recovery attempt.
            let validator = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)
                .unwrap();
            validator.execute_batch("BEGIN").unwrap();
            let _: i32 = validator
                .query_row("SELECT count(*) FROM sqlite_schema", [], |row| row.get(0))
                .unwrap();

            let wal = path.with_file_name("state.db-wal");
            std::fs::remove_file(&wal).unwrap();
            run_phase(TEST, DB, PHASE, &path, "detached-client");
            writer
                .put_setting_once("test", expected[1], expected[1], "now")
                .unwrap();
            drop(writer);
            assert!(!wal.exists(), "reopened while the reader blocked checkpoint");
            assert!(!path.with_file_name("state.db.herder-recovery-required").exists());
            drop(validator);
            drop(Writer::open_file(&path).unwrap());
            assert!(wal.exists(), "did not retry recovery after the reader closed");
            run_phase(TEST, DB, PHASE, &path, "client");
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
            assert_eq!(
                Writer::open_read_only(&path)
                    .unwrap()
                    .get_setting("test", "client")
                    .unwrap()
                    .as_deref(),
                Some("client")
            );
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
        run_phase(TEST, DB, PHASE, &path, phase);
    }
}

fn run_phase(test: &str, db_env: &str, phase_env: &str, path: &Path, phase: &str) {
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .env(db_env, path)
        .env(phase_env, phase)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{phase}: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
