use super::*;

pub(super) struct Fixture {
    pub(super) root: PathBuf,
    pub(super) db: PathBuf,
    pub(super) gate: PathBuf,
    pub(super) gate_dev: u64,
    pub(super) gate_ino: u64,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}
impl Fixture {
    pub(super) fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "herder-parallel-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        let db = root.join("state.db");
        let gate = root.join("gate");
        drop(Writer::create_file(&db).unwrap());
        let mut c = Connection::open(&db).unwrap();
        c.pragma_update(None, "foreign_keys", true).unwrap();
        c.create_scalar_function(
            "herder_writer_version",
            0,
            FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
            |_| Ok(1),
        )
        .unwrap();
        let t = c.transaction().unwrap();
        t.execute_batch(include_str!("../../src/store/migration_v1_v2.sql"))
            .unwrap();
        t.commit().unwrap();
        let t = c.transaction().unwrap();
        t.execute_batch(include_str!("../../src/store/migration_v2_v3.sql"))
            .unwrap();
        t.commit().unwrap();
        drop(c);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&gate)
            .unwrap();
        let meta = file.metadata().unwrap();
        let guard = acquire_pinned(&gate, meta.dev(), meta.ino()).unwrap();
        let mut writer = Writer::open_file(&db).unwrap();
        assert!(
            writer
                .initialize_fresh_stop_authority(&guard, "authority-1", "now")
                .unwrap()
        );
        drop(writer);
        drop(guard);
        drop(file);
        let gm = fs::symlink_metadata(&gate).unwrap();
        Self {
            root,
            db,
            gate,
            gate_dev: gm.dev(),
            gate_ino: gm.ino(),
        }
    }
    pub(super) fn authority(&self) -> ScopedAuthority {
        ScopedAuthority::new(self.db.clone(), self.gate.clone(), "authority-1".into()).unwrap()
    }
}

pub(super) fn instance() -> &'static InstanceRef {
    static INSTANCE: std::sync::OnceLock<InstanceRef> = std::sync::OnceLock::new();
    INSTANCE.get_or_init(|| InstanceRef {
        node: NodeRef("node".into()),
        instance_id: INSTANCE_ID.into(),
    })
}
pub(super) const INSTANCE_ID: &str = "isolated";

pub(super) fn identity() -> ConnectionIdentity {
    ConnectionIdentity::new(
        Caller::Principal(VerifiedPrincipal {
            id: PrincipalId(PRINCIPAL.into()),
        }),
        None,
    )
}
pub(super) fn grants(session: &str) -> Vec<Grant> {
    let mut grants = vec![
        Grant {
            principal: PrincipalId(PRINCIPAL.into()),
            resource: PrivateResource::Resource("humanstop:global".into()),
            action: Action::Write,
        },
        Grant {
            principal: PrincipalId(PRINCIPAL.into()),
            resource: PrivateResource::Resource(format!(
                "instance:{}",
                serde_json::to_string(instance()).unwrap()
            )),
            action: Action::Write,
        },
    ];
    if !session.is_empty() {
        grants.push(Grant {
            principal: PrincipalId(PRINCIPAL.into()),
            resource: PrivateResource::Session(SessionRef(session.into())),
            action: Action::Write,
        });
        grants.push(Grant {
            principal: PrincipalId(PRINCIPAL.into()),
            resource: PrivateResource::Session(SessionRef(session.into())),
            action: Action::Read,
        });
    }
    grants
}
