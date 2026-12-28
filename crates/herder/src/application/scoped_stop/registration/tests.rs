use super::*;
use crate::{
    application::{
        scoped_stop::{BoundedFreshRootCreate, ScopeGenerationIssuer},
        target::{CreateRequest, CreateResult, RegistryUnavailable, SessionRefIssuer},
        target_gate::{PinnedTargetGateGuard, acquire_pinned},
    },
    auth::identity::{PrincipalId, VerifiedPrincipal},
    domain::{
        adapter::{SessionActivity, SessionSnapshot, SubmitError},
        address::NodeRef,
    },
    store::Writer,
};
use rusqlite::functions::FunctionFlags;
use std::{
    cell::Cell,
    fs::{self, OpenOptions},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};
use std::{sync::mpsc, time::Duration};

pub(super) struct Fixture {
    root: PathBuf,
    db: PathBuf,
    gate: PathBuf,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}
impl Fixture {
    pub(super) fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "herder-registration-{}-{}",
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
        for migration in [
            include_str!("../../../store/migration_v1_v2.sql"),
            include_str!("../../../store/migration_v2_v3.sql"),
        ] {
            let tx = c.transaction().unwrap();
            tx.execute_batch(migration).unwrap();
            tx.commit().unwrap();
        }
        drop(c);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&gate)
            .unwrap();
        let m = file.metadata().unwrap();
        let guard = acquire_pinned(&gate, m.dev(), m.ino()).unwrap();
        assert!(
            Writer::open_file(&db)
                .unwrap()
                .initialize_fresh_stop_authority(&guard, "authority", "now")
                .unwrap()
        );
        drop(guard);
        drop(file);
        Self { root, db, gate }
    }
    pub(super) fn authority(&self) -> ScopedAuthority {
        ScopedAuthority::new(self.db.clone(), self.gate.clone(), "authority".into()).unwrap()
    }
    fn register(
        &self,
        probe: &Probe,
        key: &str,
        workspace: Option<&WorkspaceDeclaration>,
    ) -> Result<RegistrationResult, RegistrationError> {
        self.authority().register_existing(
            &identity("owner"),
            &instance_grants("owner", probe.instance()),
            probe,
            RegistrationRequest {
                native_session_id: "native",
                workspace,
                request_key: key,
                now: "now",
                wait: Duration::ZERO,
            },
        )
    }
    fn db(&self) -> Writer {
        Writer::open_file(&self.db).unwrap()
    }
    pub(super) fn count(&self, table: &str) -> i64 {
        self.db()
            .connection()
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap()
    }
    fn source(&self, session: &str, instance: &InstanceRef) -> Option<&'static str> {
        membership_source(
            self.db().connection(),
            "owner",
            instance,
            "authority",
            &SessionRef(session.into()),
        )
        .unwrap()
    }
}
#[test]
fn membership_skips_foreign_receipts() {
    let f = Fixture::new();
    let probe = Probe::new("profile-a");
    let session = SessionRef(f.register(&probe, "first", None).unwrap().session_ref);
    let writer = f.db();
    let db = writer.connection();
    db.execute_batch(
        "BEGIN;
         WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<20000)
         INSERT INTO tasks(task_id,principal,status,created_at,updated_at)
         SELECT 'foreign-'||x,'owner','confirmed','0','0' FROM n;
         INSERT INTO intents SELECT t.task_id,t.task_id,i.principal,i.target,t.task_id,
           CASE t.rowid%3 WHEN 0 THEN 'owner-enroll-v1:x' WHEN 1 THEN 'create-v1:x' ELSE 'register-v1:x' END,
           'confirmed',json_object('session_ref',t.task_id),'0','0','0'
         FROM tasks t CROSS JOIN intents i WHERE t.task_id LIKE 'foreign-%' AND i.request_key='first';
         COMMIT;",
    ).unwrap();
    assert_eq!(db.query_row("SELECT count(*) FROM intents", [], |r| r.get::<_, i64>(0)).unwrap(), 20001);
    index_receipts(db).unwrap();
    Writer::validate_exact_v3(db).unwrap();
    let steps = crate::store::count_steps(db);
    assert_eq!(membership_source(db, "owner", probe.instance(), "authority", &session).unwrap(), Some("verified_native_registration"));
    assert!(public_provenance_present(db, "owner", probe.instance(), &session).unwrap());
    let steps = steps.load(std::sync::atomic::Ordering::Relaxed);
    assert!(steps < 1000, "membership took {steps} steps");
    db.execute_batch(
        "INSERT INTO tasks(task_id,principal,status,created_at,updated_at) VALUES ('second','owner','completed','0','0');
         INSERT INTO intents SELECT 'second','second',principal,target,'second',payload_hash,state,
           json_set(native_receipt,'$.request_key','second'),created_at,updated_at,retain_until
         FROM intents WHERE request_key='first';",
    ).unwrap();
    assert_eq!(membership_source(db, "owner", probe.instance(), "authority", &session).unwrap(), None);
}

#[test]
fn escaped_receipt_pointers_still_block_adoption() {
    let db = crate::store::unfenced_schema();
    index_receipts(&db).unwrap();
    let instance = instance("profile-a");
    db.execute(
        r#"INSERT INTO intents VALUES
           ('a','a','owner',?1,'a','owner-enroll-v1:x','confirmed','{"session_ref":"\u0073"}','0','0','0'),
           ('b','b','owner',?1,'b','register-v1:x','confirmed','{"session_ref":"other","session_ref":"s"}','0','0','0')"#,
        [serde_json::to_string(&instance).unwrap()],
    ).unwrap();
    let session = SessionRef("s".into());
    assert!(enrollment_provenance_present(&db, "owner", &instance, &session).unwrap());
    assert!(public_provenance_present(&db, "owner", &instance, &session).unwrap());
}

fn instance(profile: &str) -> InstanceRef {
    InstanceRef {
        node: NodeRef("browser-node".into()),
        instance_id: profile.into(),
    }
}
pub(super) fn identity(owner: &str) -> ConnectionIdentity {
    ConnectionIdentity::new(
        Caller::Principal(VerifiedPrincipal {
            id: PrincipalId(owner.into()),
        }),
        None,
    )
}
pub(super) fn instance_grants(owner: &str, instance: &InstanceRef) -> Vec<Grant> {
    vec![Grant {
        principal: PrincipalId(owner.into()),
        resource: PrivateResource::Resource(format!(
            "instance:{}",
            serde_json::to_string(instance).unwrap()
        )),
        action: Action::Write,
    }]
}
fn session_grants(session: &str) -> Vec<Grant> {
    [Action::Read, Action::Write]
        .into_iter()
        .map(|action| Grant {
            principal: PrincipalId("owner".into()),
            resource: PrivateResource::Session(SessionRef(session.into())),
            action,
        })
        .collect()
}
fn workspace(path: &str) -> WorkspaceDeclaration {
    WorkspaceDeclaration {
        node_ref: "workspace-node".into(),
        path: path.into(),
        project_ref: Some("project".into()),
        purpose: Some("implementation".into()),
    }
}
pub(super) struct Probe {
    configured: InstanceRef,
    returned: InstanceRef,
    pub(super) calls: Cell<u32>,
    pub(super) fail: bool,
    stopped: bool,
    pub(super) harness: &'static str,
    /// Runs while the harness is being asked.
    during: Option<Box<dyn Fn()>>,
}
impl Probe {
    pub(super) fn new(profile: &str) -> Self {
        Self {
            configured: instance(profile),
            returned: instance(profile),
            calls: Cell::new(0),
            fail: false,
            stopped: false,
            harness: "chatgpt",
            during: None,
        }
    }
}
impl BoundedSessionProbe for Probe {
    fn instance(&self) -> &InstanceRef {
        &self.configured
    }
    fn harness(&self) -> &str {
        self.harness
    }
    fn probe_session(&self, native_session_id: &str) -> Result<SessionSnapshot, ()> {
        self.calls.set(self.calls.get() + 1);
        if let Some(during) = &self.during {
            during();
        }
        if self.fail {
            return Err(());
        }
        Ok(SessionSnapshot {
            address: SessionAddress {
                instance: self.returned.clone(),
                native_session_id: native_session_id.into(),
            },
            human_stop: self.stopped,
            activity: SessionActivity::Idle,
            capabilities: vec![],
        })
    }
}

/// Registers one session on its own thread while the caller holds the write gate.
fn register_against_held_gate(
    f: &Fixture,
    wait: Duration,
) -> mpsc::Receiver<Result<RegistrationResult, RegistrationError>> {
    let (started, has_started) = mpsc::channel();
    let (done, result) = mpsc::channel();
    let (db, gate) = (f.db.clone(), f.gate.clone());
    std::thread::spawn(move || {
        let authority = ScopedAuthority::new(db, gate, "authority".into()).unwrap();
        let probe = Probe::new("profile");
        started.send(()).unwrap();
        let registered = authority.register_existing(
            &identity("owner"),
            &instance_grants("owner", probe.instance()),
            &probe,
            RegistrationRequest {
                native_session_id: "native",
                workspace: None,
                request_key: "bounded",
                now: "now",
                wait,
            },
        );
        done.send(registered).unwrap();
    });
    has_started.recv().unwrap();
    result
}
fn hold_gate(f: &Fixture) -> PinnedTargetGateGuard {
    let meta = std::fs::metadata(&f.gate).unwrap();
    acquire_pinned(&f.gate, meta.dev(), meta.ino()).unwrap()
}

#[test]
fn registration_waits_for_a_short_gate_writer_and_then_succeeds() {
    let f = Fixture::new();
    let held = hold_gate(&f);
    let result = register_against_held_gate(&f, Duration::from_secs(60));
    // On a gate it does not wait for, the refusal is here at once.
    assert!(result.recv_timeout(Duration::from_millis(100)).is_err());
    drop(held);
    let registered = result.recv().unwrap();
    assert!(registered.is_ok(), "{registered:?}");
}

#[test]
fn registration_gives_up_on_a_gate_that_stays_held() {
    let f = Fixture::new();
    let _held = hold_gate(&f);
    let result = register_against_held_gate(&f, Duration::from_millis(50));
    assert_eq!(
        result.recv().unwrap(),
        Err(RegistrationError::Gate(GateError::Busy))
    );
}

#[test]
fn registration_asks_the_harness_without_holding_the_gate() {
    let f = Fixture::new();
    let mut probe = Probe::new("profile");
    let gate = f.gate.clone();
    probe.during = Some(Box::new(move || {
        let meta = fs::metadata(&gate).unwrap();
        acquire_pinned(&gate, meta.dev(), meta.ino()).expect("another writer gets the gate");
    }));
    assert!(f.register(&probe, "first", None).unwrap().registered);
    assert_eq!(probe.calls.get(), 1);
}

#[test]
fn registration_reopens_reuses_route_and_never_releases_stop() {
    for migrate_v4 in [false, true] {
        let f = Fixture::new();
        if migrate_v4 {
            let meta = fs::metadata(&f.gate).unwrap();
            let guard = acquire_pinned(&f.gate, meta.dev(), meta.ino()).unwrap();
            f.db().migrate_search_v4(&guard).unwrap();
        }
        let mut probe = Probe::new("profile-a");
        probe.stopped = true;
        let first = f
            .register(&probe, "first", Some(&workspace("/repo")))
            .unwrap();
        assert!(first.registered);
        assert!(!first.replayed);
        assert_eq!(
            f.source(&first.session_ref, probe.instance()),
            Some("verified_native_registration")
        );
        assert_eq!(probe.calls.get(), 1);
        probe.fail = true;
        let replay = f
            .register(&probe, "first", Some(&workspace("/repo")))
            .unwrap();
        assert!(replay.replayed);
        assert_eq!(replay.session_ref, first.session_ref);
        assert_eq!(
            probe.calls.get(),
            1,
            "exact replay must not depend on another provider read"
        );
        probe.fail = false;
        probe.stopped = false;
        let again = f.register(&probe, "new-key", None).unwrap();
        assert!(!again.registered);
        assert_eq!(again.session_ref, first.session_ref);
        assert_eq!(again.workspace, Some(workspace("/repo")));
        assert_eq!(f.count("session_bindings"), 1);
        assert_eq!(f.count("humanstop_sessions"), 1);
        assert_eq!(f.count("humanstop_scopes"), 2);
        let stopped:bool=f.db().connection().query_row("SELECT EXISTS(SELECT 1 FROM humanstop_holds WHERE scope_ref=?1 AND released_at IS NULL)",
            [format!("session:{}",first.session_ref)],|r|r.get(0)).unwrap();
        assert!(stopped);
        assert_eq!(
            f.source(&first.session_ref, probe.instance()),
            Some("verified_native_registration")
        );
        let proofs: i64 = f
            .db()
            .connection()
            .query_row(
                "SELECT count(*) FROM intents WHERE payload_hash LIKE 'register-v1:%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(proofs, 1);
        assert_eq!(
            identity("owner").require_self(None),
            Err(crate::auth::identity::IdentityError::SelfBindingRequired)
        );
    }
}

#[test]
fn busy_commit_leaves_no_registration_and_the_same_key_can_commit_once() {
    let f = Fixture::new();
    let probe = Probe::new("profile-a");
    let mut reader = f.db();
    let snapshot = reader.connection_mut().transaction().unwrap();
    snapshot
        .query_row("SELECT count(*) FROM session_bindings", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap();
    assert!(matches!(
        f.register(&probe, "blocked", None),
        Err(RegistrationError::Sqlite {
            code: Some(ErrorCode::DatabaseBusy),
            commit_unverified: false,
            ..
        })
    ));
    snapshot.rollback().unwrap();
    for table in ["session_bindings", "tasks", "intents"] {
        assert_eq!(f.count(table), 0);
    }
    let result = f.register(&probe, "blocked", None).unwrap();
    assert!(result.registered);
    let replay = f.register(&probe, "blocked", None).unwrap();
    assert!(replay.replayed);
    assert_eq!(result.session_ref, replay.session_ref);
    for table in ["session_bindings", "tasks", "intents"] {
        assert_eq!(f.count(table), 1);
    }
}

#[test]
fn mismatched_or_unavailable_native_probe_creates_no_registration() {
    let f = Fixture::new();
    let mut probe = Probe::new("profile-a");
    probe.returned = instance("wrong-profile");
    assert_eq!(
        f.register(&probe, "mismatch", None),
        Err(RegistrationError::IdentityMismatch)
    );
    probe.fail = true;
    assert_eq!(
        f.register(&probe, "unavailable", None),
        Err(RegistrationError::ProbeUnavailable)
    );
    for table in [
        "session_bindings",
        "humanstop_sessions",
        "lineage",
        "tasks",
        "intents",
        "settings",
    ] {
        assert_eq!(f.count(table), 0);
    }
}

#[test]
fn registration_rejects_ungranted_callers_bad_ids_and_reused_key_changes() {
    let f = Fixture::new();
    let probe = Probe::new("profile-a");
    let request = || RegistrationRequest {
        native_session_id: "native",
        workspace: None,
        request_key: "first",
        now: "now",
        wait: Duration::ZERO,
    };
    assert_eq!(
        f.authority()
            .register_existing(&identity("owner"), &[], &probe, request()),
        Err(RegistrationError::Unauthorized)
    );
    assert_eq!(probe.calls.get(), 0);
    let grants = instance_grants("owner", probe.instance());
    for native in ["", "  ", "bad\nidentifier"] {
        assert_eq!(
            f.authority().register_existing(
                &identity("owner"),
                &grants,
                &probe,
                RegistrationRequest {
                    native_session_id: native,
                    ..request()
                }
            ),
            Err(RegistrationError::InvalidInput)
        );
    }
    assert_eq!(
        f.register(&probe, "first", Some(&workspace("relative"))),
        Err(RegistrationError::InvalidInput)
    );
    assert_eq!(probe.calls.get(), 0);
    f.register(&probe, "first", Some(&workspace("/one")))
        .unwrap();
    assert_eq!(
        f.register(&probe, "first", Some(&workspace("/two"))),
        Err(RegistrationError::RequestKeyConflict)
    );
    assert_eq!(
        f.authority().register_existing(
            &identity("owner"),
            &grants,
            &probe,
            RegistrationRequest {
                native_session_id: "different",
                workspace: Some(&workspace("/one")),
                request_key: "first",
                now: "now",
                wait: Duration::ZERO,
            }
        ),
        Err(RegistrationError::RequestKeyConflict)
    );
    assert_eq!(probe.calls.get(), 1);
    assert_eq!(
        f.authority().register_existing(
            &identity("other"),
            &instance_grants("other", probe.instance()),
            &probe,
            RegistrationRequest {
                native_session_id: "native",
                workspace: None,
                request_key: "other",
                now: "now",
                wait: Duration::ZERO,
            }
        ),
        Err(RegistrationError::UnverifiedExistingSession)
    );
    assert_eq!(f.count("session_bindings"), 1);
}

#[test]
fn equal_native_ids_on_different_profiles_remain_distinct() {
    let f = Fixture::new();
    let a = Probe::new("profile-a");
    let mut b = Probe::new("profile-b");
    b.harness = "zai";
    let first = f.register(&a, "same-key", None).unwrap();
    let second = f.register(&b, "same-key", None).unwrap();
    assert_ne!(first.session_ref, second.session_ref);
    assert_eq!(f.count("session_bindings"), 2);
    assert!(
        !is_owned_session(
            f.db().connection(),
            "owner",
            b.instance(),
            "authority",
            &SessionRef(first.session_ref)
        )
        .unwrap()
    );
}

#[test]
fn changing_configured_provider_cannot_adopt_the_registered_route() {
    let f = Fixture::new();
    let mut probe = Probe::new("profile-a");
    let first = f
        .register(&probe, "first", Some(&workspace("/original")))
        .unwrap();
    let session = SessionRef(first.session_ref);
    probe.harness = "zai";
    assert_eq!(
        f.register(&probe, "fresh-key", Some(&workspace("/changed"))),
        Err(RegistrationError::UnverifiedExistingSession)
    );
    assert_eq!(
        f.register(&probe, "first", Some(&workspace("/original"))),
        Err(RegistrationError::RequestKeyConflict)
    );
    assert!(
        !is_owned_session_for_harness(
            f.db().connection(),
            "owner",
            probe.instance(),
            "authority",
            &session,
            "zai"
        )
        .unwrap()
    );
    assert!(
        is_owned_session_for_harness(
            f.db().connection(),
            "owner",
            probe.instance(),
            "authority",
            &session,
            "chatgpt"
        )
        .unwrap()
    );
    for table in [
        "session_bindings",
        "humanstop_sessions",
        "tasks",
        "intents",
        "settings",
    ] {
        assert_eq!(f.count(table), 1);
    }
    assert_eq!(
        read_workspace(f.db().connection(), &session)
            .unwrap()
            .workspace,
        Some(workspace("/original"))
    );
}

#[cfg(test)]
mod workspace_and_projects;
