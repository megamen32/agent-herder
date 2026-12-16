use super::*;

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
