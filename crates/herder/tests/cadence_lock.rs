use herder::application::cadence::Store;
use std::{env, fs, io, process::Command, time::SystemTime};

#[test]
fn cadence_stale_writer_cannot_replace_successor() -> io::Result<()> {
    const CHILD: &str = "HERDER_TEST_CADENCE_SUCCESSOR_DIR";
    if let Some(dir) = env::var_os(CHILD) {
        return Store::new(std::path::PathBuf::from(dir).join("cadence.json")).update(|rows| {
            rows.push(serde_json::from_str(r#"{"id":"winner","sessionId":"s","requestId":"r","message":"m","activatedAt":"a","nextAt":"b","state":"scheduled","sequence":1}"#)?);
            Ok(())
        });
    }
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("cadence.json");
    let lock = dir.path().join("cadence.json.lock.lock");
    let store = Store::new(&path);
    let result = store.update(|_| {
        assert!(dir.path().join("cadence.json.lock").is_file());
        fs::File::open(&lock)?.set_modified(SystemTime::UNIX_EPOCH)?;
        assert!(
            Command::new(env::current_exe()?)
                .args(["--exact", "cadence_stale_writer_cannot_replace_successor"])
                .env(CHILD, dir.path())
                .status()?
                .success()
        );
        fs::create_dir(&lock)?;
        Ok(())
    });
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::WouldBlock);
    assert!(lock.is_dir());
    fs::remove_dir(lock)?;
    assert_eq!(store.load()?[0].id, "winner");
    Ok(())
}
