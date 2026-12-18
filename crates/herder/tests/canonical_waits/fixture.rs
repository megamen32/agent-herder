use super::*;

pub(super) fn identity() -> ConnectionIdentity {
    ConnectionIdentity::new(
        Caller::Principal(VerifiedPrincipal {
            id: PrincipalId("alice".into()),
        }),
        None,
    )
}
pub(super) struct Store {
    pub(super) root: PathBuf,
    pub(super) db: PathBuf,
    pub(super) gate: PathBuf,
}
impl Drop for Store {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}
impl Store {
    pub(super) fn new() -> Arc<Self> {
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "herder-canonical-waits-{}-{}",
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
        let c = Connection::open(&db).unwrap();
        c.pragma_update(None, "foreign_keys", true).unwrap();
        c.create_scalar_function(
            "herder_writer_version",
            0,
            FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
            |_| Ok(1),
        )
        .unwrap();
        c.execute_batch(include_str!("../../src/store/migration_v1_v2.sql"))
            .unwrap();
        c.execute_batch(include_str!("../../src/store/migration_v2_v3.sql"))
            .unwrap();
        drop(c);
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&gate)
            .unwrap();
        let m = f.metadata().unwrap();
        let guard = acquire_pinned(&gate, m.dev(), m.ino()).unwrap();
        assert!(
            Writer::open_file(&db)
                .unwrap()
                .initialize_fresh_stop_authority(&guard, "authority-1", "now")
                .unwrap()
        );
        drop(guard);
        drop(f);
        Arc::new(Self { root, db, gate })
    }
    pub(super) fn authority(&self) -> Arc<ScopedAuthority> {
        Arc::new(
            ScopedAuthority::new(self.db.clone(), self.gate.clone(), "authority-1".into()).unwrap(),
        )
    }
    pub(super) fn change(&self, sql: &str) {
        let m = fs::metadata(&self.gate).unwrap();
        let _gate = acquire_pinned(&self.gate, m.dev(), m.ino()).unwrap();
        let c = Connection::open(&self.db).unwrap();
        let version: i64 = c
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        c.create_scalar_function(
            "herder_writer_version",
            0,
            FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
            move |_| Ok(version),
        )
        .unwrap();
        c.execute_batch(sql).unwrap();
    }
    pub(super) fn wake_count(&self) -> usize {
        Connection::open(&self.db)
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM intents WHERE request_key LIKE 'wait-wake:%'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }
}
pub(super) fn registry(owners: &[&Owner]) -> Arc<DependencyRegistry> {
    let r = Arc::new(DependencyRegistry::new());
    r.configure(owners.iter().map(|o| o.source.clone()).collect())
        .unwrap();
    r
}
pub(super) async fn call(app: &WaitAutomationApplication, action: catalog::Automation) -> Value {
    app.call(&identity(), catalog::Request::Automation(action))
        .await
        .unwrap()
        .structured_content
        .unwrap()
}
pub(super) async fn get(app: &WaitAutomationApplication, reference: &str) -> Value {
    call(
        app,
        catalog::Automation::Get {
            rule_ref: reference.into(),
        },
    )
    .await
}
pub(super) fn reference(v: &Value) -> String {
    v.get("rule_ref")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("{v}"))
        .into()
}
pub(super) fn past() -> catalog::TimerTrigger {
    catalog::TimerTrigger::At {
        at: "2020-02-29T03:04:05.006+03:00".into(),
    }
}
