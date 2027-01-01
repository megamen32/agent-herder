//! Owner grants on an already-open pinned read transaction.
use super::*;

impl OwnerPolicy {
    /// The caller already owns a pinned read transaction of this store. Keep
    /// the identical membership and authority binding, never infer authority
    /// from a receipt or a snapshot of another database.
    pub(super) fn grant_in_snapshot(
        &self,
        principal: &herder::auth::identity::PrincipalId,
        instance: &InstanceRef,
        session: &SessionRef,
        action: herder::auth::identity::Action,
        db: &Connection,
    ) -> Result<Option<herder::auth::identity::Grant>, ()> {
        use std::{os::unix::fs::MetadataExt, path::Path};
        if principal != &self.principal || instance != &self.instance {
            return Ok(None);
        }
        if db.is_autocommit() {
            return Err(());
        }
        let dbm = std::fs::symlink_metadata(&self.db).map_err(|_| ())?;
        let gm = std::fs::symlink_metadata(&self.gate).map_err(|_| ())?;
        if !dbm.is_file()
            || !gm.is_file()
            || dbm.uid() != gm.uid()
            || dbm.nlink() != 1
            || dbm.mode() & 0o077 != 0
            || gm.mode() & 0o077 != 0
        {
            return Err(());
        }
        let opened: String = db
            .query_row(
                "SELECT file FROM pragma_database_list WHERE name='main'",
                [],
                |r| r.get(0),
            )
            .map_err(|_| ())?;
        if opened.is_empty()
            || Path::new(&opened).canonicalize().map_err(|_| ())?
                != self.db.canonicalize().map_err(|_| ())?
        {
            return Err(());
        }
        let bound: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM humanstop_authority WHERE singleton=1 AND generation=?1 AND gate_device=?2 AND gate_inode=?3 AND database_device=?4 AND database_inode=?5)",
            params![
                self.generation,
                i64::try_from(gm.dev()).map_err(|_| ())?,
                i64::try_from(gm.ino()).map_err(|_| ())?,
                i64::try_from(dbm.dev()).map_err(|_| ())?,
                i64::try_from(dbm.ino()).map_err(|_| ())?,
            ],
            |r| r.get(0),
        ).map_err(|_| ())?;
        let matches = bound && self.is_member(db, session).map_err(|_| ())?;
        let named = std::fs::symlink_metadata(&self.db).map_err(|_| ())?;
        let gate_now = std::fs::symlink_metadata(&self.gate).map_err(|_| ())?;
        if !named.is_file()
            || named.dev() != dbm.dev()
            || named.ino() != dbm.ino()
            || gate_now.dev() != gm.dev()
            || gate_now.ino() != gm.ino()
        {
            return Err(());
        }
        Ok(matches.then(|| self.member_grant(session, action)))
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{policy, setup};
    use super::*;
    #[test]
    fn snapshot_grants_bind_the_same_generation_file_and_member() {
        use herder::auth::identity::{Action, PrincipalId};
        use std::{
            fs,
            os::unix::fs::{MetadataExt, PermissionsExt},
        };
        let (source, instance, session) = setup();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("authority.db");
        let gate = dir.path().join("gate");
        fs::write(&gate, b"fixture").unwrap();
        fs::set_permissions(&gate, fs::Permissions::from_mode(0o600)).unwrap();
        source
            .execute("VACUUM INTO ?1", [path.to_str().unwrap()])
            .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let writer = Connection::open(&path).unwrap();
        writer
            .execute_batch(
                "ALTER TABLE humanstop_authority ADD COLUMN gate_device INTEGER;
             ALTER TABLE humanstop_authority ADD COLUMN gate_inode INTEGER;
             ALTER TABLE humanstop_authority ADD COLUMN database_device INTEGER;
             ALTER TABLE humanstop_authority ADD COLUMN database_inode INTEGER;",
            )
            .unwrap();
        let gm = fs::metadata(&gate).unwrap();
        let dm = fs::metadata(&path).unwrap();
        writer.execute(
            "UPDATE humanstop_authority SET gate_device=?1,gate_inode=?2,database_device=?3,database_inode=?4",
            params![gm.dev() as i64, gm.ino() as i64, dm.dev() as i64, dm.ino() as i64],
        ).unwrap();
        drop(writer);
        let mut policy = policy(&instance, "codex");
        policy.db = path.clone();
        policy.gate = gate;
        let snapshot =
            Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let owner = PrincipalId("owner".into());
        let other = PrincipalId("other".into());
        assert!(policy
            .grant_in_snapshot(&owner, &instance, &session, Action::Read, &snapshot)
            .is_err());
        snapshot.execute_batch("BEGIN").unwrap();
        for action in [Action::Read, Action::Write] {
            assert_eq!(
                policy
                    .grant_in_snapshot(&owner, &instance, &session, action, &snapshot)
                    .unwrap(),
                Some(policy.member_grant(&session, action))
            );
            assert_eq!(
                policy
                    .grant_in_snapshot(&other, &instance, &session, action, &snapshot)
                    .unwrap(),
                None
            );
            assert_eq!(
                policy
                    .grant_in_snapshot(
                        &owner,
                        &instance,
                        &SessionRef("missing".into()),
                        action,
                        &snapshot
                    )
                    .unwrap(),
                None
            );
        }
        let foreign = Connection::open_in_memory().unwrap();
        foreign.execute_batch("BEGIN").unwrap();
        assert!(policy
            .grant_in_snapshot(&owner, &instance, &session, Action::Read, &foreign)
            .is_err());
        policy.generation = "stale".into();
        assert_eq!(
            policy
                .grant_in_snapshot(&owner, &instance, &session, Action::Read, &snapshot)
                .unwrap(),
            None
        );
    }
}
