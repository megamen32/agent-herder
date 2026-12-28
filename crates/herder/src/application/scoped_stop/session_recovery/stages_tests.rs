use super::*;
use crate::{
    application::reconcile::encode_native_receipt,
    domain::{
        adapter::NativeReceipt,
        address::{InstanceRef, NodeRef},
        recovery::RecoveryFailure,
    },
};
use std::path::PathBuf;

const ORIGINAL: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const RETRY: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const REPLACEMENT: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
const FRESH: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
const NOW: &str = "2026-11-22T00:00:00Z";
const SCOPE: &str = "owner-scope";

struct Fixture {
    path: PathBuf,
    _directory: super::super::tests::TestState,
    address: SessionAddress,
    principal: PrincipalId,
    session: SessionRef,
}

impl Fixture {
    fn new() -> Self {
        let dir = super::super::tests::TestState::new();
        let path = dir.0.join("intents.sqlite");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TABLE intents (intent_id, task_id, principal, target, request_key, state,
                                       native_receipt, created_at, updated_at);
                 CREATE TABLE tasks (task_id, principal, status, result_json, updated_at);
                 CREATE TABLE humanstop_dispatches (intent_id, phase, scope_generation, updated_at);",
        ).unwrap();
        Self {
            path,
            _directory: dir,
            address: SessionAddress {
                instance: InstanceRef {
                    node: NodeRef("local".into()),
                    instance_id: "owner".into(),
                },
                native_session_id: "native".into(),
            },
            principal: PrincipalId("recovery-owner".into()),
            session: SessionRef("session".into()),
        }
    }

    fn db(&self) -> Connection {
        Connection::open(&self.path).unwrap()
    }

    fn history<'a>(
        &'a self,
        harness: &str,
        digest: &'a str,
        boundary: &'a RecoveryBoundary,
    ) -> RecoveryHistory<'a> {
        RecoveryHistory::new(
            harness,
            &self.principal,
            &self.session,
            &self.address,
            digest,
            boundary,
            Cow::Borrowed(boundary.receipt_id(harness)),
        )
    }

    fn insert(
        &self,
        harness: &str,
        suffix: &str,
        state: &str,
        id: Option<&str>,
        phase: &str,
        no_submit: bool,
    ) {
        let db = self.db();
        let intent = format!("{harness}-recovery-intent:{suffix}");
        let task = format!("{harness}-recovery-task:{suffix}");
        let key = format!("{harness}-recovery:{suffix}");
        let receipt = id.map(|id| {
            encode_native_receipt(
                &ReceiptBinding {
                    intent_id: &intent,
                    principal: &self.principal.0,
                    target_ref: &self.session.0,
                    request_key: &key,
                    address: &self.address,
                },
                &NativeReceipt {
                    target: self.address.clone(),
                    native_id: id.into(),
                },
            )
            .unwrap()
        });
        let result = no_submit.then_some(r#"{"native_submit":"definitely_not_sent"}"#);
        db.execute(
            "INSERT INTO tasks VALUES (?1,?2,'working',?3,?4)",
            params![task, self.principal.0, result, NOW],
        )
        .unwrap();
        db.execute(
            "INSERT INTO intents VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?8)",
            params![
                intent,
                task,
                self.principal.0,
                self.session.0,
                key,
                state,
                receipt,
                NOW
            ],
        )
        .unwrap();
        db.execute(
            "INSERT INTO humanstop_dispatches VALUES (?1,?2,?3,?4)",
            params![intent, phase, SCOPE, NOW],
        )
        .unwrap();
    }
}

fn boundary(turn: &str, input: &str) -> RecoveryBoundary {
    RecoveryBoundary {
        turn_id: turn.into(),
        input_item_id: input.into(),
        cwd: "/work".into(),
        provider: "saved".into(),
        model: Some("model".into()),
        started_at_ms: 1000,
        last_work_at_ms: Some(1000),
        failure: RecoveryFailure::Throttled,
        ancestors: Vec::new(),
    }
}

#[test]
fn exact_failed_primary_advances_across_restarts_and_failed_fallback_continues() {
    for (harness, primary_id, fallback_id) in [
        ("codex", "retry-turn", "fallback-turn"),
        ("opencode", "retry-input", "fallback-input"),
        ("chatgpt", "retry-input", "fallback-input"),
    ] {
        let fixture = Fixture::new();
        let original = boundary("user-turn", "user-input");
        let retry = boundary("retry-turn", "retry-input");
        let replacement = boundary("fallback-turn", "fallback-input");
        let fresh = boundary("new-user-turn", "new-user-input");
        let primary = fixture.history(harness, ORIGINAL, &original);
        let attempt = primary
            .next_attempt(&mut fixture.db(), SCOPE, NOW)
            .unwrap()
            .unwrap();
        assert_eq!(attempt.stage, RecoveryStage::Primary);
        assert_eq!(attempt.suffix, format!("{ORIGINAL}:primary"));

        fixture.insert(
            harness,
            &attempt.suffix,
            "admitted",
            Some(primary_id),
            "finished",
            false,
        );
        assert!(
            primary
                .next_attempt(&mut fixture.db(), SCOPE, NOW)
                .unwrap()
                .is_none()
        );
        assert!(
            fixture
                .history(harness, FRESH, &fresh)
                .next_attempt(&mut fixture.db(), SCOPE, NOW)
                .unwrap()
                .is_none()
        );

        let fallback = fixture.history(harness, RETRY, &retry);
        let attempt = fallback
            .next_attempt(&mut fixture.db(), SCOPE, NOW)
            .unwrap()
            .unwrap();
        assert_eq!(attempt.stage, RecoveryStage::Fallback);
        assert_eq!(attempt.suffix, format!("{RETRY}:fallback"));
        assert_eq!(
            fallback
                .next_attempt(&mut fixture.db(), SCOPE, NOW)
                .unwrap(),
            Some(attempt)
        );
        let (state, status): (String, String) = fixture
            .db()
            .query_row(
                "SELECT i.state, t.status FROM intents i JOIN tasks t USING (task_id)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            (state.as_str(), status.as_str()),
            ("confirmed", "completed")
        );

        fixture.insert(
            harness,
            &format!("{RETRY}:fallback"),
            "admitted",
            Some(fallback_id),
            "finished",
            false,
        );
        assert!(
            fallback
                .next_attempt(&mut fixture.db(), SCOPE, NOW)
                .unwrap()
                .is_none()
        );
        let failed_fallback = fixture.history(harness, REPLACEMENT, &replacement);
        let next = failed_fallback
            .next_attempt(&mut fixture.db(), SCOPE, NOW)
            .unwrap()
            .unwrap();
        assert_eq!(next.stage, RecoveryStage::Fallback);
        assert_eq!(next.suffix, format!("{REPLACEMENT}:fallback"));
        assert_eq!(
            failed_fallback
                .next_attempt(&mut fixture.db(), SCOPE, NOW)
                .unwrap(),
            Some(next)
        );
        let next = fixture
            .history(harness, FRESH, &fresh)
            .next_attempt(&mut fixture.db(), SCOPE, NOW)
            .unwrap()
            .unwrap();
        assert_eq!(next.suffix, format!("{FRESH}:primary"));
    }
}

#[test]
fn technical_failures_continue_without_waiting_for_receipts() {
    let retry = boundary("retry-turn", "retry-input");
    for (state, phase, id) in [
        ("unknown", "finished", None),
        ("unknown", "finished", Some("retry-turn")),
        ("admitted", "finished", None),
    ] {
        let fixture = Fixture::new();
        fixture.insert(
            "codex",
            &format!("{ORIGINAL}:primary"),
            state,
            id,
            phase,
            false,
        );
        let attempt = fixture
            .history("codex", RETRY, &retry)
            .next_attempt(&mut fixture.db(), SCOPE, NOW)
            .unwrap();
        assert!(attempt.is_some(), "{state} {id:?}");
    }
    for (state, phase, id) in [
        ("dispatching", "handing_off", Some("retry-turn")),
        ("admitted", "finished", Some("retry-input")),
    ] {
        let fixture = Fixture::new();
        fixture.insert(
            "codex",
            &format!("{ORIGINAL}:primary"),
            state,
            id,
            phase,
            false,
        );
        let attempt = fixture
            .history("codex", RETRY, &retry)
            .next_attempt(&mut fixture.db(), SCOPE, NOW)
            .unwrap();
        assert!(attempt.is_none(), "{state} {id:?}");
    }
    let fixture = Fixture::new();
    fixture.insert(
        "codex",
        &format!("{ORIGINAL}:primary"),
        "admitted",
        Some("retry-turn"),
        "finished",
        false,
    );
    let mut projected = retry;
    projected.failure = RecoveryFailure::Interrupted;
    let attempt = fixture
        .history("codex", RETRY, &projected)
        .next_attempt(&mut fixture.db(), SCOPE, NOW)
        .unwrap()
        .unwrap();
    assert_eq!(attempt.stage, RecoveryStage::Fallback);
    assert_eq!(attempt.suffix, format!("{RETRY}:fallback"));
}

#[test]
fn old_keys_dedupe_and_do_not_authorize_fallback() {
    for suffix in [ORIGINAL.to_owned(), format!("{ORIGINAL}:2")] {
        let fixture = Fixture::new();
        fixture.insert(
            "codex",
            &suffix,
            "confirmed",
            Some("retry-turn"),
            "finished",
            false,
        );
        for (digest, boundary) in [
            (ORIGINAL, boundary("user-turn", "user-input")),
            (RETRY, boundary("retry-turn", "retry-input")),
        ] {
            assert!(
                fixture
                    .history("codex", digest, &boundary)
                    .next_attempt(&mut fixture.db(), SCOPE, NOW)
                    .unwrap()
                    .is_none()
            );
        }
    }
}

#[test]
fn newest_user_boundary_supersedes_older_claim_after_restart() {
    let fixture = Fixture::new();
    let mut new_user = boundary("new-user-turn", "new-user-input");
    new_user.started_at_ms = chrono::DateTime::parse_from_rfc3339(NOW)
        .unwrap()
        .timestamp_millis() as u64
        + 1000;
    let observed = "2026-11-22T00:00:02Z";
    let history = fixture.history("codex", FRESH, &new_user);

    fixture.insert(
        "codex",
        &format!("{ORIGINAL}:primary"),
        "dispatching",
        None,
        "claimed",
        false,
    );
    let next = history
        .next_attempt(&mut fixture.db(), SCOPE, observed)
        .unwrap()
        .unwrap();
    assert_eq!(next.suffix, format!("{FRESH}:primary"));
    assert_eq!(
        history
            .next_attempt(&mut fixture.db(), SCOPE, observed)
            .unwrap(),
        Some(next)
    );
    let (state, phase, result): (String, String, String) = fixture.db().query_row(
        "SELECT i.state, d.phase, json_extract(t.result_json, '$.native_submit')
             FROM intents i JOIN tasks t USING (task_id) JOIN humanstop_dispatches d USING (intent_id)",
        [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    ).unwrap();
    assert_eq!(
        (state.as_str(), phase.as_str(), result.as_str()),
        ("rejected", "stopped", "definitely_not_sent")
    );

    for (state, phase) in [
        ("dispatching", "handing_off"),
        ("admitted", "finished"),
        ("unknown", "finished"),
    ] {
        let fixture = Fixture::new();
        fixture.insert(
            "codex",
            &format!("{ORIGINAL}:primary"),
            state,
            Some("old-native"),
            phase,
            false,
        );
        let attempt = fixture
            .history("codex", FRESH, &new_user)
            .next_attempt(&mut fixture.db(), SCOPE, observed)
            .unwrap();
        if state == "unknown" {
            assert!(attempt.is_some());
        } else {
            assert!(attempt.is_none());
        }
        assert_eq!(
            fixture
                .db()
                .query_row("SELECT state FROM intents", [], |r| r.get::<_, String>(0))
                .unwrap(),
            state
        );
    }
}

#[test]
fn only_definite_no_submit_allocates_another_key_for_the_same_stage() {
    let fixture = Fixture::new();
    fixture.insert("codex", ORIGINAL, "rejected", None, "finished", true);
    let original = boundary("user-turn", "user-input");
    let history = fixture.history("codex", ORIGINAL, &original);
    let first = history
        .next_attempt(&mut fixture.db(), SCOPE, NOW)
        .unwrap()
        .unwrap();
    assert_eq!(first.suffix, format!("{ORIGINAL}:primary"));
    fixture.insert("codex", &first.suffix, "rejected", None, "finished", true);
    let retry = history
        .next_attempt(&mut fixture.db(), SCOPE, NOW)
        .unwrap()
        .unwrap();
    assert_eq!(retry.suffix, format!("{ORIGINAL}:primary:1"));
    assert_eq!(retry.stage, RecoveryStage::Primary);

    fixture.insert(
        "codex",
        &retry.suffix,
        "dispatching",
        None,
        "claimed",
        false,
    );
    let resumed = history
        .next_attempt(&mut fixture.db(), SCOPE, NOW)
        .unwrap()
        .unwrap();
    assert!(resumed.claimed);
    assert_eq!(resumed.suffix, retry.suffix);
    assert!(history.matches_claim(&fixture.db(), &resumed, NOW).unwrap());
}

#[test]
fn retry_counter_continues_past_u32_without_a_terminal_cap() {
    assert_eq!(increment_retry("4294967295"), "4294967296");
    assert_eq!(
        increment_retry("999999999999999999999999"),
        "1000000000000000000000000"
    );
    assert!(retry_is_newer(
        "1000000000000000000000000",
        "999999999999999999999999"
    ));
}
