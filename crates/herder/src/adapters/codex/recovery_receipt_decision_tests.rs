use super::{ReceiptDecision as D, ReceiptStage as S, classify_recovery_receipt};
use serde_json::{Value, json};
use std::time::Duration;

#[test]
fn recovery_receipt_decision_table() {
    let thread = json!({"thread": {"id": "thread"}});
    let foreign_thread = json!({"thread": {"id": "foreign"}});
    let no_thread = json!({});
    let failed = json!({
        "id": "old", "rootTurnId": "old", "status": "failed",
        "startedAt": 1, "completedAt": 9,
        "error": {"codexErrorInfo": {"responseTooManyFailedAttempts": {"httpStatusCode": 429}}}
    });
    let latest = json!({
        "id": "new", "rootTurnId": "new", "status": "failed",
        "startedAt": 9, "completedAt": 10,
        "error": {"codexErrorInfo": {"responseTooManyFailedAttempts": {"httpStatusCode": 429}}}
    });
    let mut wrong_root = latest.clone();
    wrong_root["rootTurnId"] = json!("old");
    let mut overlap = latest.clone();
    overlap["startedAt"] = json!(8);
    let mut no_time = failed.clone();
    no_time.as_object_mut().unwrap().remove("completedAt");
    let mut quota = latest.clone();
    quota["error"]["codexErrorInfo"] = json!("usageLimitExceeded");
    let mut ordinary_failure = failed.clone();
    ordinary_failure["error"]["codexErrorInfo"] = Value::Null;
    let interrupted = json!({"id": "old", "status": "interrupted"});
    let completed = json!({"id": "old", "status": "completed"});
    let continuation = json!({"id": "new", "rootTurnId": "new", "status": "completed"});
    let wrong_continuation = json!({"id": "new", "rootTurnId": "old", "status": "completed"});
    let pending = json!({"id": "old", "status": "inProgress"});
    let unknown = json!({"id": "old", "status": "unknown"});
    let missing_latest_id = json!({"status": "completed"});
    let running_latest = json!({"id": "new", "status": "inProgress"});
    let staged = format!("codex-recovery:{}:primary", "a".repeat(64));
    let ordinary_users = vec![json!({"clientId": null})];
    let original_users = vec![json!({"id": "input-old", "clientId": "key"})];
    let staged_users = vec![json!({"id": "input-old", "clientId": staged})];
    let wrong_key = vec![json!({"id": "input-old", "clientId": "other"})];
    let empty_id = vec![json!({"id": "", "clientId": "key"})];
    let empty_staged_id = vec![json!({"id": "", "clientId": staged})];
    let two_users = vec![original_users[0].clone(), original_users[0].clone()];
    let two_staged_users = vec![staged_users[0].clone(), staged_users[0].clone()];
    let followup = vec![json!({"id": "input-new", "clientId": null})];
    let missing_client = vec![json!({"id": "input-new"})];
    let manual_client = vec![json!({"id": "input-new", "clientId": "composer-input"})];
    let empty_client = vec![json!({"id": "input-new", "clientId": ""})];
    let generated_client = vec![json!({"id": "input-new", "clientId": "codex-recovery:any"})];
    let numeric_client = vec![json!({"id": "input-new", "clientId": 4})];
    let same_input = vec![json!({"id": "input-old", "clientId": null})];
    let no_input_id = vec![json!({"clientId": null})];
    let two_followups = vec![followup[0].clone(), followup[0].clone()];
    let same_head = vec![latest.clone()];
    let mut changed_status = latest.clone();
    changed_status["status"] = json!("inProgress");
    let mut changed_time = latest.clone();
    changed_time["startedAt"] = json!(10);
    let mut changed_error = latest.clone();
    changed_error["error"] = Value::Null;
    let mut added_field = latest.clone();
    added_field["newMetadata"] = json!(true);
    let changed_status = vec![changed_status];
    let changed_root = vec![wrong_root.clone()];
    let changed_time = vec![changed_time];
    let changed_error = vec![changed_error];
    let added_field = vec![added_field];
    let two_heads = vec![latest.clone(), latest.clone()];
    let rows = vec![
        (
            "zero budget",
            S::BeforeRpc {
                remaining: Duration::ZERO,
            },
            D::Deadline,
        ),
        (
            "one nanosecond remains",
            S::BeforeRpc {
                remaining: Duration::from_nanos(1),
            },
            D::Rpc(Duration::from_nanos(1)),
        ),
        (
            "exact budget",
            S::BeforeRpc {
                remaining: Duration::from_nanos(1_234_567),
            },
            D::Rpc(Duration::from_nanos(1_234_567)),
        ),
        (
            "matching thread",
            S::Thread {
                expected: "thread",
                response: &thread,
            },
            D::ReadTurns,
        ),
        (
            "foreign thread",
            S::Thread {
                expected: "thread",
                response: &foreign_thread,
            },
            D::Invalid("Codex receipt thread identity mismatch"),
        ),
        (
            "missing thread",
            S::Thread {
                expected: "thread",
                response: &no_thread,
            },
            D::Invalid("Codex receipt thread identity mismatch"),
        ),
        (
            "missing receipt turn",
            S::Turns {
                found: None,
                key: "key",
            },
            D::Unknown,
        ),
        (
            "received pending",
            S::Turns {
                found: Some((&pending, &pending)),
                key: "key",
            },
            D::Pending,
        ),
        (
            "completed head",
            S::Turns {
                found: Some((&completed, &completed)),
                key: "key",
            },
            D::ReadCompletedUsers,
        ),
        (
            "completed older turn",
            S::Turns {
                found: Some((&latest, &completed)),
                key: "key",
            },
            D::ReadCompletedUsers,
        ),
        (
            "unknown status",
            S::Turns {
                found: Some((&unknown, &unknown)),
                key: "key",
            },
            D::Unknown,
        ),
        (
            "ordinary failed head",
            S::Turns {
                found: Some((&failed, &failed)),
                key: "key",
            },
            D::Unknown,
        ),
        (
            "staged failed head",
            S::Turns {
                found: Some((&failed, &failed)),
                key: &staged,
            },
            D::ReadStagedUsers,
        ),
        (
            "429 continuation at equal time",
            S::Turns {
                found: Some((&latest, &failed)),
                key: "key",
            },
            D::ReadComposer("new".into()),
        ),
        (
            "429 wrong root",
            S::Turns {
                found: Some((&wrong_root, &failed)),
                key: "key",
            },
            D::Unknown,
        ),
        (
            "429 overlapping time",
            S::Turns {
                found: Some((&overlap, &failed)),
                key: "key",
            },
            D::Unknown,
        ),
        (
            "429 missing time",
            S::Turns {
                found: Some((&latest, &no_time)),
                key: "key",
            },
            D::Unknown,
        ),
        (
            "quota is not retry exhaustion",
            S::Turns {
                found: Some((&quota, &failed)),
                key: "key",
            },
            D::Unknown,
        ),
        (
            "both turns require retry exhaustion",
            S::Turns {
                found: Some((&latest, &ordinary_failure)),
                key: "key",
            },
            D::Unknown,
        ),
        (
            "interruption has no timestamp condition",
            S::Turns {
                found: Some((&continuation, &interrupted)),
                key: "key",
            },
            D::ReadComposer("new".into()),
        ),
        (
            "interruption wrong root",
            S::Turns {
                found: Some((&wrong_continuation, &interrupted)),
                key: "key",
            },
            D::Unknown,
        ),
        (
            "interruption not completed",
            S::Turns {
                found: Some((&running_latest, &interrupted)),
                key: "key",
            },
            D::Unknown,
        ),
        (
            "interruption same turn",
            S::Turns {
                found: Some((&completed, &interrupted)),
                key: "key",
            },
            D::Unknown,
        ),
        (
            "missing latest ID",
            S::Turns {
                found: Some((&missing_latest_id, &interrupted)),
                key: "key",
            },
            D::Invalid("missing Codex latest turn"),
        ),
        (
            "completed needs one user only",
            S::CompletedUsers(&ordinary_users),
            D::Confirmed,
        ),
        ("completed without user", S::CompletedUsers(&[]), D::Unknown),
        (
            "staged exact user",
            S::StagedUsers {
                users: &staged_users,
                key: &staged,
            },
            D::Confirmed,
        ),
        (
            "staged wrong request key",
            S::StagedUsers {
                users: &staged_users,
                key: "other",
            },
            D::Unknown,
        ),
        (
            "staged empty ID",
            S::StagedUsers {
                users: &empty_staged_id,
                key: &staged,
            },
            D::Unknown,
        ),
        (
            "staged absent user",
            S::StagedUsers {
                users: &[],
                key: &staged,
            },
            D::Unknown,
        ),
        (
            "staged ambiguous users",
            S::StagedUsers {
                users: &two_staged_users,
                key: &staged,
            },
            D::Unknown,
        ),
        (
            "composer attribution",
            S::Composer(Some("composer")),
            D::ReadOriginalUsers,
        ),
        ("no attribution", S::Composer(None), D::Unknown),
        (
            "generated attribution",
            S::Composer(Some("agent")),
            D::Unknown,
        ),
        (
            "original exact user",
            S::OriginalUsers {
                users: &original_users,
                key: "key",
            },
            D::ReadFollowupUsers(original_users[0].clone()),
        ),
        (
            "original wrong key",
            S::OriginalUsers {
                users: &wrong_key,
                key: "key",
            },
            D::Unknown,
        ),
        (
            "original empty ID",
            S::OriginalUsers {
                users: &empty_id,
                key: "key",
            },
            D::Unknown,
        ),
        (
            "original absent user",
            S::OriginalUsers {
                users: &[],
                key: "key",
            },
            D::Unknown,
        ),
        (
            "original ambiguous users",
            S::OriginalUsers {
                users: &two_users,
                key: "key",
            },
            D::Unknown,
        ),
        (
            "manual null client",
            S::FollowupUsers {
                admitted: &original_users[0],
                users: &followup,
            },
            D::RecheckHead,
        ),
        (
            "missing client retains null meaning",
            S::FollowupUsers {
                admitted: &original_users[0],
                users: &missing_client,
            },
            D::RecheckHead,
        ),
        (
            "manual named client",
            S::FollowupUsers {
                admitted: &original_users[0],
                users: &manual_client,
            },
            D::RecheckHead,
        ),
        (
            "empty client is not manual",
            S::FollowupUsers {
                admitted: &original_users[0],
                users: &empty_client,
            },
            D::Unknown,
        ),
        (
            "recovery generated client",
            S::FollowupUsers {
                admitted: &original_users[0],
                users: &generated_client,
            },
            D::Unknown,
        ),
        (
            "nonstring client",
            S::FollowupUsers {
                admitted: &original_users[0],
                users: &numeric_client,
            },
            D::Unknown,
        ),
        (
            "same input",
            S::FollowupUsers {
                admitted: &original_users[0],
                users: &same_input,
            },
            D::Unknown,
        ),
        (
            "missing input ID",
            S::FollowupUsers {
                admitted: &original_users[0],
                users: &no_input_id,
            },
            D::Unknown,
        ),
        (
            "no followup",
            S::FollowupUsers {
                admitted: &original_users[0],
                users: &[],
            },
            D::Unknown,
        ),
        (
            "ambiguous followup",
            S::FollowupUsers {
                admitted: &original_users[0],
                users: &two_followups,
            },
            D::Unknown,
        ),
        (
            "same full head row",
            S::HeadRow {
                latest: &latest,
                observed: &same_head,
            },
            D::Confirmed,
        ),
        (
            "same ID changed status",
            S::HeadRow {
                latest: &latest,
                observed: &changed_status,
            },
            D::Unknown,
        ),
        (
            "same ID changed root",
            S::HeadRow {
                latest: &latest,
                observed: &changed_root,
            },
            D::Unknown,
        ),
        (
            "same ID changed timestamp",
            S::HeadRow {
                latest: &latest,
                observed: &changed_time,
            },
            D::Unknown,
        ),
        (
            "same ID changed error",
            S::HeadRow {
                latest: &latest,
                observed: &changed_error,
            },
            D::Unknown,
        ),
        (
            "same ID additional metadata",
            S::HeadRow {
                latest: &latest,
                observed: &added_field,
            },
            D::Unknown,
        ),
        (
            "no head row",
            S::HeadRow {
                latest: &latest,
                observed: &[],
            },
            D::Unknown,
        ),
        (
            "multiple head rows",
            S::HeadRow {
                latest: &latest,
                observed: &two_heads,
            },
            D::Unknown,
        ),
    ];
    for (name, stage, expected) in rows {
        assert_eq!(classify_recovery_receipt(stage), expected, "{name}");
    }
}
