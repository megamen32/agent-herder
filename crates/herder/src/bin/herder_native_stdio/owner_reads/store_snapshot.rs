use super::*;

#[test]
fn pinned_reader_does_not_block_authority_commit() {
    let f = super::tests::Fixture::new();
    f.own();
    let p = &f.policy;
    let authority =
        ScopedAuthority::new(p.db.clone(), p.gate.clone(), p.generation.clone()).unwrap();
    authority.enable_wal().unwrap();
    let reader = read_store(p).unwrap();
    authority
        .callback_store(|mut writer| {
            writer
                .connection()
                .busy_timeout(std::time::Duration::ZERO)
                .unwrap();
            writer
                .put_setting_once("completion-outbox-v1", "concurrent_commit", "{}", "1")
                .unwrap();
        })
        .unwrap();
    let visible = |db: &Connection| {
        db.query_row(
            "SELECT count(*) FROM settings WHERE setting_key='concurrent_commit'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap()
    };
    assert_eq!(visible(&reader), 0);
    assert_eq!(visible(&read_store(p).unwrap()), 1);
}

pub(in super::super) fn read_store(policy: &OwnerPolicy) -> ReadResult<Connection> {
    checked_store(
        policy,
        || {
            let db = Connection::open_with_flags(&policy.db, OpenFlags::SQLITE_OPEN_READ_ONLY)
                .map_err(|_| "scope_unavailable")?;
            db.execute_batch("BEGIN").map_err(|_| "scope_unavailable")?;
            Ok(db)
        },
        |db| db,
    )
}

pub(super) fn checked_store<T>(
    policy: &OwnerPolicy,
    open: impl FnOnce() -> ReadResult<T>,
    connection: impl FnOnce(&T) -> &Connection,
) -> ReadResult<T> {
    let dm = std::fs::symlink_metadata(&policy.db).map_err(|_| "scope_unavailable")?;
    let gm = std::fs::symlink_metadata(&policy.gate).map_err(|_| "scope_unavailable")?;
    if !dm.is_file()
        || !gm.is_file()
        || dm.nlink() != 1
        || gm.nlink() != 1
        || dm.uid() != gm.uid()
        || dm.mode() & 0o077 != 0
        || gm.mode() & 0o077 != 0
        || !policy.db.is_absolute()
        || !policy.gate.is_absolute()
        || policy.db.parent() != policy.gate.parent()
    {
        return Err("scope_unavailable");
    }
    let store = open()?;
    let db = connection(&store);
    Writer::validate_scoped_schema(db).map_err(|_| "scope_unavailable")?;
    let bound: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM humanstop_authority WHERE singleton=1 AND generation=?1 AND gate_device=?2 AND gate_inode=?3 AND database_device=?4 AND database_inode=?5)",
        params![policy.generation, gm.dev() as i64, gm.ino() as i64, dm.dev() as i64, dm.ino() as i64], |r|r.get(0))
        .map_err(|_| "scope_unavailable")?;
    let dn = std::fs::symlink_metadata(&policy.db).map_err(|_| "scope_unavailable")?;
    let gn = std::fs::symlink_metadata(&policy.gate).map_err(|_| "scope_unavailable")?;
    if !bound
        || dn.dev() != dm.dev()
        || dn.ino() != dm.ino()
        || gn.dev() != gm.dev()
        || gn.ino() != gm.ino()
    {
        return Err("scope_unavailable");
    }
    Ok(store)
}
