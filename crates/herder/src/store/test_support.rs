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

