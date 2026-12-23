use super::*;

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn v4_fixture() -> (
    tempfile::TempDir,
    std::path::PathBuf,
    crate::application::target_gate::PinnedTargetGateGuard,
) {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let directory = root.path().canonicalize().unwrap();
    let path = directory.join("state.db");
    drop(Writer::create_file(&path).unwrap());
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch(include_str!("migration_v1_v2.sql"))
        .unwrap();
    conn.execute_batch(include_str!("migration_v2_v3.sql"))
        .unwrap();
    drop(conn);
    let gate_path = directory.join("gate");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&gate_path)
        .unwrap();
    let meta = file.metadata().unwrap();
    let gate =
        crate::application::target_gate::acquire_pinned(&gate_path, meta.dev(), meta.ino())
            .unwrap();
    let mut writer = Writer::open_file(&path).unwrap();
    assert!(
        writer
            .initialize_fresh_stop_authority(&gate, "v5-fixture", "now")
            .unwrap()
    );
    writer.migrate_search_v4(&gate).unwrap();
    (root, path, gate)
}

/// The real tables and keys in memory, without the write fences and foreign
/// keys, so a test can fill them with many rows and measure a query's cost.
pub(crate) fn unfenced_schema() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    for script in [include_str!("schema.sql"), include_str!("migration_v1_v2.sql"), include_str!("migration_v2_v3.sql")] {
        db.execute_batch(script).unwrap();
    }
    let drops: String = db
        .query_row("SELECT group_concat('DROP TRIGGER '||name,';') FROM sqlite_schema WHERE type='trigger'", [], |r| r.get(0))
        .unwrap();
    db.execute_batch(&format!("PRAGMA foreign_keys=OFF;{drops}")).unwrap();
    db
}

/// Counts the virtual machine steps of everything `db` runs from now on.
pub(crate) fn count_steps(db: &Connection) -> std::sync::Arc<std::sync::atomic::AtomicUsize> {
    let steps = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = steps.clone();
    db.progress_handler(1, Some(move || { seen.fetch_add(1, std::sync::atomic::Ordering::Relaxed); false })).unwrap();
    steps
}
