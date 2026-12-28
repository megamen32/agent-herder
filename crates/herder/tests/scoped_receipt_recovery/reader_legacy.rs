use super::*;

#[tokio::test]
async fn reader_without_exact_key_capability_leaves_lost_ack_unknown() {
    struct LegacyReader;
    impl NativeSessionReader for LegacyReader {
        async fn snapshot(&self, _: &SessionAddress) -> Result<SessionSnapshot, ReadError> {
            unreachable!()
        }
        async fn reconcile(&self, _: &NativeReceipt) -> Result<Observation, ReadError> {
            panic!("missing receipt cannot be reconciled")
        }
    }
    let fixture = Fixture::new("unknown", true);
    let before = fixture.rows();
    assert_eq!(
        fixture
            .authority()
            .reconcile_delivery_task(&identity("alice"), &grants("alice"), "task", &LegacyReader)
            .await
            .unwrap(),
        Reconciliation::Unknown
    );
    assert_eq!(fixture.rows(), before);
}

pub(super) struct CombinedReader {
    pub(super) key: String,
    pub(super) reads: AtomicUsize,
}
impl NativeSessionReader for CombinedReader {
    async fn snapshot(&self, _: &SessionAddress) -> Result<SessionSnapshot, ReadError> {
        unreachable!()
    }
    async fn recover_admission(
        &self,
        target: &SessionAddress,
        key: &RequestKey,
    ) -> Result<Option<NativeReceipt>, ReadError> {
        assert_eq!(target, &address());
        assert_eq!(key.0, self.key);
        self.reads.fetch_add(1, Ordering::SeqCst);
        Ok(Some(NativeReceipt {
            target: target.clone(),
            native_id: "native-message-7".into(),
        }))
    }
    async fn reconcile(&self, receipt: &NativeReceipt) -> Result<Observation, ReadError> {
        Ok(Observation::Confirmed {
            receipt: receipt.clone(),
        })
    }
}
pub(super) fn combined_grants() -> Vec<Grant> {
    let mut allowed = grants("alice");
    allowed.push(Grant {
        principal: PrincipalId("alice".into()),
        action: Action::Write,
        resource: PrivateResource::Resource(format!(
            "instance:{}",
            serde_json::to_string(&address().instance).unwrap()
        )),
    });
    allowed
}

#[test]
fn legacy_combined_unknown_recovers_exact_derived_child_without_rewriting_the_parent_error() {
    use herder::application::scoped_stop::task_reconcile::{
        ScopedReceiptReconciler, TaskReconciler,
    };
    let fixture = Fixture::new("unknown", true);
    let (_child_task, child_key, original) = fixture.legacy_combined(false);
    let authority = Arc::new(fixture.authority());
    let reader = Arc::new(CombinedReader {
        key: child_key,
        reads: AtomicUsize::new(0),
    });
    let reconciler = ScopedReceiptReconciler::new(authority.clone(), reader.clone());
    reconciler.reconcile(
        identity("alice"),
        combined_grants(),
        "combined".into(),
        None,
    );
    let task = authority
        .get_create_task(&identity("alice"), &combined_grants(), "combined")
        .unwrap()
        .unwrap();
    let wire = serde_json::to_value(task).unwrap();
    assert_eq!(
        wire["result"]["structuredContent"]["prompt"]["outcome"],
        "confirmed"
    );
    assert_eq!(
        wire["result"]["structuredContent"]["reconciliation"]["original_result_json"],
        original
    );
    let stored: String = Connection::open(&fixture.db)
        .unwrap()
        .query_row(
            "SELECT result_json FROM tasks WHERE task_id='combined'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(stored, original);
    reconciler.reconcile(
        identity("alice"),
        combined_grants(),
        "combined".into(),
        None,
    );
    assert_eq!(reader.reads.load(Ordering::SeqCst), 1);
}

#[test]
fn ambiguous_create_receipts_never_choose_a_recent_child_or_trigger_native_recovery() {
    use herder::application::scoped_stop::task_reconcile::{
        ScopedReceiptReconciler, TaskReconciler,
    };
    let fixture = Fixture::new("unknown", true);
    let (_child_task, child_key, original) = fixture.legacy_combined(true);
    let authority = Arc::new(fixture.authority());
    let reader = Arc::new(CombinedReader {
        key: child_key,
        reads: AtomicUsize::new(0),
    });
    ScopedReceiptReconciler::new(authority.clone(), reader.clone()).reconcile(
        identity("alice"),
        combined_grants(),
        "combined".into(),
        None,
    );
    let wire = serde_json::to_value(
        authority
            .get_create_task(&identity("alice"), &combined_grants(), "combined")
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        wire["result"]["structuredContent"]["prompt"]["effect"],
        "unknown"
    );
    assert_eq!(reader.reads.load(Ordering::SeqCst), 0);
    let stored: String = Connection::open(&fixture.db)
        .unwrap()
        .query_row(
            "SELECT result_json FROM tasks WHERE task_id='combined'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(stored, original);
}
