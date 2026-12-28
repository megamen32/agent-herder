use super::*;

pub(super) struct Fixture {
    pub(super) root: PathBuf,
    pub(super) db: PathBuf,
    pub(super) gate: PathBuf,
    pub(super) _directory: tempfile::TempDir,
}
impl Fixture {
    pub(super) fn new(state: &str, completed: bool) -> Self {
        let directory = tempfile::Builder::new()
            .prefix("herder-receipt-recovery-")
            .tempdir()
            .unwrap();
        let root = directory.path().to_path_buf();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        let db = root.join("state.db");
        let gate = root.join("gate");
        drop(Writer::create_file(&db).unwrap());
        let mut connection = Connection::open(&db).unwrap();
        connection
            .pragma_update(None, "foreign_keys", true)
            .unwrap();
        connection
            .create_scalar_function(
                "herder_writer_version",
                0,
                FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
                |_| Ok(1),
            )
            .unwrap();
        for migration in [
            include_str!("../../src/store/migration_v1_v2.sql"),
            include_str!("../../src/store/migration_v2_v3.sql"),
        ] {
            let tx = connection.transaction().unwrap();
            tx.execute_batch(migration).unwrap();
            tx.commit().unwrap();
        }
        drop(connection);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&gate)
            .unwrap();
        let metadata = file.metadata().unwrap();
        let pinned = acquire_pinned(&gate, metadata.dev(), metadata.ino()).unwrap();
        let mut writer = Writer::open_file(&db).unwrap();
        assert!(
            writer
                .initialize_fresh_stop_authority(&pinned, "authority-1", "initial")
                .unwrap()
        );
        drop(writer);
        let mut connection = mutation_connection(&db);
        let tx = connection.transaction().unwrap();
        tx.execute(
            "INSERT INTO session_bindings VALUES ('issued','node','instance','native-session')",
            [],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO humanstop_scopes VALUES ('issued','global'),('issued','session:issued')",
            [],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO humanstop_sessions VALUES ('issued','authority-1','scope-1','initial')",
            [],
        )
        .unwrap();
        let prior = prior_error();
        tx.execute(
            "INSERT INTO tasks(task_id,principal,status,created_at,updated_at,result_json) VALUES ('task','alice',?1,'created','updated',?2)",
            params![if completed { "completed" } else { "working" }, prior],
        ).unwrap();
        tx.execute(
            "INSERT INTO intents VALUES ('intent','task','alice','issued','original-key','exact-payload',?1,NULL,'created','updated','retain')",
            [state],
        ).unwrap();
        tx.commit().unwrap();
        drop(connection);
        drop(pinned);
        drop(file);
        Self {
            root,
            db,
            gate,
            _directory: directory,
        }
    }
    pub(super) fn authority(&self) -> ScopedAuthority {
        ScopedAuthority::new(self.db.clone(), self.gate.clone(), "authority-1".into()).unwrap()
    }
    pub(super) fn reader(&self, mutation: Option<&'static str>) -> Reader {
        Reader {
            db: self.db.clone(),
            gate: self.gate.clone(),
            mutation,
            recover_calls: Cell::new(0),
            read_calls: Cell::new(0),
            wrong_target: false,
        }
    }
    pub(super) fn execute(&self, sql: &str) {
        mutation_connection(&self.db).execute_batch(sql).unwrap();
    }
    pub(super) fn rows(&self) -> (String, Option<String>, String, String) {
        Connection::open(&self.db).unwrap().query_row(
            "SELECT i.state,i.native_receipt,t.result_json,t.updated_at FROM intents i JOIN tasks t ON t.task_id=i.task_id WHERE i.intent_id='intent'",
            [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        ).unwrap()
    }
    pub(super) fn dispatch(&self, generation: &str, phase: &str) {
        mutation_connection(&self.db)
            .execute(
                "INSERT INTO humanstop_dispatches VALUES ('intent',?1,?2,'handoff-time')",
                params![generation, phase],
            )
            .unwrap();
    }
    pub(super) fn dispatch_phase(&self) -> (String, String, String) {
        Connection::open(&self.db).unwrap().query_row(
            "SELECT scope_generation,phase,updated_at FROM humanstop_dispatches WHERE intent_id='intent'",
            [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ).unwrap()
    }
    pub(super) fn other_scope(&self) {
        let mut connection = mutation_connection(&self.db);
        let tx = connection.transaction().unwrap();
        tx.execute(
            "INSERT INTO session_bindings VALUES ('other-issued','node','instance','other-native')",
            [],
        )
        .unwrap();
        tx.execute("INSERT INTO humanstop_scopes VALUES ('other-issued','global'),('other-issued','session:other-issued')", []).unwrap();
        tx.execute("INSERT INTO humanstop_sessions VALUES ('other-issued','authority-1','another-scope','initial')", []).unwrap();
        tx.commit().unwrap();
    }
    pub(super) fn next_delivery(&self, control: &NextControl) -> bool {
        let authority = self.authority();
        let target = address();
        let binding = ReceiptBinding {
            intent_id: "next-intent",
            principal: "alice",
            target_ref: "issued",
            request_key: "next-key",
            address: &target,
        };
        let plan = DispatchPlan {
            target: target.clone(),
            mode: SendMode::Start,
            expected_turn: None,
        };
        let mut allowed = grants("alice");
        allowed.push(Grant {
            principal: PrincipalId("alice".into()),
            resource: PrivateResource::Session(SessionRef("issued".into())),
            action: Action::Write,
        });
        if authority
            .prepare(
                &identity("alice"),
                &allowed,
                &binding,
                "scope-1",
                &plan,
                "next payload",
                "next-task",
                "later",
                "retain",
            )
            .unwrap()
            .is_none()
        {
            return false;
        }
        if !authority
            .claim(
                &identity("alice"),
                &allowed,
                &binding,
                "scope-1",
                &plan,
                "next payload",
                "later",
            )
            .unwrap()
        {
            return false;
        }
        matches!(
            authority
                .handoff(
                    &identity("alice"),
                    &allowed,
                    &binding,
                    "scope-1",
                    plan,
                    "next payload",
                    "later",
                    control
                )
                .unwrap(),
            DurableDispatch::Admitted(_)
        )
    }

    pub(super) fn legacy_combined(&self, ambiguous: bool) -> (String, String, String) {
        let create_key = "original-create-key";
        let suffix = Sha256::digest(
            serde_json::to_vec(&("create-prompt-v1", "alice", &address().instance, create_key))
                .unwrap(),
        )
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
        let child_key = format!("create-prompt:{suffix}");
        let child_intent = format!("create-prompt-intent:{suffix}");
        let child_task = format!("create-prompt-task:{suffix}");
        let mut connection = mutation_connection(&self.db);
        connection
            .pragma_update(None, "defer_foreign_keys", true)
            .unwrap();
        let tx = connection.transaction().unwrap();
        tx.execute(
            "UPDATE tasks SET task_id=?1 WHERE task_id='task'",
            [&child_task],
        )
        .unwrap();
        tx.execute(
            "UPDATE intents SET intent_id=?1,task_id=?2,request_key=?3 WHERE intent_id='intent'",
            params![child_intent, child_task, child_key],
        )
        .unwrap();
        tx.execute("INSERT INTO lineage(session_ref,creator_ref,parent_ref,created_at) VALUES ('issued','alice',NULL,'created')", []).unwrap();
        let receipt = json!({"version":1,"request_key":create_key,"instance":address().instance,
            "native_session_id":"native-session","session_ref":"issued","parent_ref":null});
        let target = serde_json::to_string(&address().instance).unwrap();
        tx.execute("INSERT INTO tasks(task_id,principal,status,created_at,updated_at) VALUES ('root-task','alice','working','created','updated')", []).unwrap();
        tx.execute("INSERT INTO intents VALUES ('root-intent','root-task','alice',?1,?2,'create-v1:fixture','admitted',?3,'created','updated','retain')",
            params![target, create_key, receipt.to_string()]).unwrap();
        if ambiguous {
            let mut second = receipt.clone();
            second["request_key"] = json!("other-create-key");
            tx.execute("INSERT INTO tasks(task_id,principal,status,created_at,updated_at) VALUES ('other-root-task','alice','working','created','updated')", []).unwrap();
            tx.execute("INSERT INTO intents VALUES ('other-root-intent','other-root-task','alice',?1,'other-create-key','create-v1:fixture','admitted',?2,'created','updated','retain')",
                params![target, second.to_string()]).unwrap();
        }
        let parent = json!({"kind":"fresh_create_prompt_v1","instance":address().instance,
            "session_ref":"issued","delivery_task":null,
            "result":{"content":[],"isError":true,"structuredContent":{
                "create":{"effect":"confirmed","session_ref":"issued"},"prompt":{"effect":"unknown","retry":"forbidden"}}}}).to_string();
        tx.execute("INSERT INTO tasks(task_id,principal,status,created_at,updated_at,result_json) VALUES ('combined','alice','completed','created','updated',?1)", [&parent]).unwrap();
        tx.commit().unwrap();
        (child_task, child_key, parent)
    }
}
// Controlled fixture construction and fault injection only. Production writes
// use the scoped authority's fenced Writer and compare-and-swap transaction.
