use super::*;

pub(super) fn mutation_connection(path: &PathBuf) -> Connection {
    let connection = Connection::open(path).unwrap();
    connection
        .pragma_update(None, "foreign_keys", true)
        .unwrap();
    connection
        .create_scalar_function(
            "herder_writer_version",
            0,
            FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
            |_| Ok(3),
        )
        .unwrap();
    connection
}
// Adversarial corruption in this private fixture only. Restore the exact schema
// before returning so the read/commit CAS, rather than schema rejection, is tested.
pub(super) fn inject_fixture_mutation(path: &PathBuf, sql: &str) {
    let mut connection = mutation_connection(path);
    connection
        .pragma_update(None, "defer_foreign_keys", true)
        .unwrap();
    let tx = connection.transaction().unwrap();
    let mut restore = Vec::new();
    for (table, trigger) in [
        ("humanstop_dispatches", "v3_dispatch_monotonic"),
        ("humanstop_sessions", "v3_session_update_immutable"),
        ("humanstop_authority", "v3_authority_update_immutable"),
    ] {
        if sql.contains(&format!("UPDATE {table}")) {
            let definition: String = tx
                .query_row(
                    "SELECT sql FROM sqlite_master WHERE type='trigger' AND name=?1",
                    [trigger],
                    |row| row.get(0),
                )
                .unwrap();
            tx.execute_batch(&format!("DROP TRIGGER {trigger}"))
                .unwrap();
            restore.push(definition);
        }
    }
    tx.execute_batch(sql).unwrap();
    for definition in restore {
        tx.execute_batch(&definition).unwrap();
    }
    tx.commit().unwrap();
}
pub(super) fn prior_error() -> String {
    "{ \"content\": [], \"isError\": true, \"structuredContent\": {\"code\":\"outcome_unknown\",\"effect\":\"unknown\",\"retry\":\"forbidden\",\"original_error\":\"lost acknowledgement\"} }".into()
}
pub(super) fn address() -> SessionAddress {
    SessionAddress {
        instance: InstanceRef {
            node: NodeRef("node".into()),
            instance_id: "instance".into(),
        },
        native_session_id: "native-session".into(),
    }
}
pub(super) fn identity(name: &str) -> ConnectionIdentity {
    ConnectionIdentity::new(
        Caller::Principal(VerifiedPrincipal {
            id: PrincipalId(name.into()),
        }),
        None,
    )
}
pub(super) fn grants(name: &str) -> Vec<Grant> {
    vec![Grant {
        principal: PrincipalId(name.into()),
        resource: PrivateResource::Session(SessionRef("issued".into())),
        action: Action::Read,
    }]
}
#[derive(Default)]
pub(super) struct NextControl(pub(super) Cell<usize>);
impl BoundedNativeHandoff for NextControl {
    fn submit_bounded(
        &self,
        plan: DispatchPlan,
        message: &str,
        key: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        assert_eq!(plan.target, address());
        assert_eq!(message, "next payload");
        assert_eq!(key.0, "next-key");
        self.0.set(self.0.get() + 1);
        Ok(Admission::from(NativeReceipt {
            target: plan.target,
            native_id: "next-native-message".into(),
        }))
    }
}
pub(super) struct Reader {
    pub(super) db: PathBuf,
    pub(super) gate: PathBuf,
    pub(super) mutation: Option<&'static str>,
    pub(super) recover_calls: Cell<usize>,
    pub(super) read_calls: Cell<usize>,
    pub(super) wrong_target: bool,
}
impl Reader {
    pub(super) fn probe_unlocked(&self) {
        let gate = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&self.gate)
            .unwrap();
        assert_eq!(
            unsafe { libc::flock(gate.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0,
            "native read must not hold the authority gate"
        );
        let db = Connection::open(&self.db).unwrap();
        db.busy_timeout(std::time::Duration::from_millis(50))
            .unwrap();
        db.execute_batch("BEGIN IMMEDIATE; ROLLBACK;").unwrap();
    }
}
impl NativeSessionReader for Reader {
    async fn snapshot(&self, _: &SessionAddress) -> Result<SessionSnapshot, ReadError> {
        unreachable!()
    }
    async fn recover_admission(
        &self,
        target: &SessionAddress,
        key: &RequestKey,
    ) -> Result<Option<NativeReceipt>, ReadError> {
        self.recover_calls.set(self.recover_calls.get() + 1);
        self.probe_unlocked();
        assert_eq!(target, &address());
        assert_eq!(key.0, "original-key");
        if let Some(sql) = self.mutation {
            inject_fixture_mutation(&self.db, sql);
        }
        let mut target = target.clone();
        if self.wrong_target {
            target.native_session_id = "foreign-session".into();
        }
        Ok(Some(NativeReceipt {
            target,
            native_id: "native-message-7".into(),
        }))
    }
    async fn reconcile(&self, receipt: &NativeReceipt) -> Result<Observation, ReadError> {
        self.read_calls.set(self.read_calls.get() + 1);
        self.probe_unlocked();
        Ok(Observation::Confirmed {
            receipt: receipt.clone(),
        })
    }
}
