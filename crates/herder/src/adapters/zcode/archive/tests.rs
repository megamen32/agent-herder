use super::*;
use serde_json::json;

fn target() -> Target {
    Target {
        cwd: "/repo".into(),
        identity: "/repo".into(),
        key: "/repo".into(),
    }
}

#[test]
fn ids_must_be_exact_and_bounded_before_any_io() {
    for (id, ok) in [
        ("", false),
        ("   ", false),
        ("ses_1", true),
        ("a\u{0}", false),
        ("a\u{1f}", false),
        ("a\u{7f}", false),
        ("é", true),
    ] {
        assert_eq!(valid_id(id), ok, "{id:?}");
    }
    assert!(valid_id(&"a".repeat(4096)));
    assert!(!valid_id(&"a".repeat(4097)));
    assert_eq!(validate("ses_1"), Ok("ses_1"));
    assert_eq!(validate(" "), Err(INVALID_ID));
}

#[test]
fn target_prefers_native_directory_and_identity_then_index() {
    let row = |path: Option<&str>, identity: Option<&str>, key: Option<&str>| TaskRow {
        workspace_path: path.map(Into::into),
        identity: identity.map(Into::into),
        key: key.map(Into::into),
    };
    let native = |dir: Option<&str>, ws: Option<&str>| NativeRow {
        directory: dir.map(Into::into),
        workspace_id: ws.map(Into::into),
    };
    let cases = [
        (
            row(Some("/index"), Some("idx"), Some("key")),
            native(Some("/native"), Some("ws")),
            Some(("/native", "ws", "key")),
        ),
        (
            row(Some("/repo"), None, None),
            native(None, None),
            Some(("/repo", "/repo", "/repo")),
        ),
        (
            row(Some("/repo"), None, None),
            native(Some("  "), None),
            Some(("/repo", "/repo", "/repo")),
        ),
        (
            row(Some("/repo"), Some("idx"), None),
            native(None, Some("")),
            Some(("/repo", "idx", "/repo")),
        ),
        (row(Some("relative"), None, None), native(None, None), None),
        (row(None, None, None), native(None, None), None),
    ];
    for (task, nat, expected) in cases {
        let got = resolve_target(&task, &nat);
        let want = expected.map(|(cwd, identity, key)| Target {
            cwd: cwd.into(),
            identity: identity.into(),
            key: key.into(),
        });
        assert_eq!(got, want, "{task:?} {nat:?}");
    }
}

#[test]
fn ack_must_name_the_same_task_and_workspace() {
    let t = target();
    let confirms = |v: Value| ack_confirms(&v, "ses_1", &t);
    assert!(confirms(
        json!({"taskId":"ses_1","workspacePath":"/repo","workspaceIdentity":"/repo"})
    ));
    assert!(confirms(json!({"taskId":"ses_1","workspacePath":"/repo"})));
    assert!(confirms(
        json!({"taskId":"ses_1","workspacePath":"/repo","workspaceIdentity":""})
    ));
    for bad in [
        json!(null),
        json!("ses_1"),
        json!({}),
        json!({"taskId":"ses_2","workspacePath":"/repo"}),
        json!({"taskId":"ses_1","workspacePath":"/other"}),
        json!({"taskId":"ses_1","workspacePath":"/repo","workspaceIdentity":"other"}),
    ] {
        assert!(!confirms(bad.clone()), "{bad}");
    }
}

#[test]
fn archived_list_must_contain_the_task_to_confirm_the_receipt() {
    let t = target();
    let confirms = |v: Value| list_confirms(&v, "ses_1", &t);
    let row = json!({"taskId":"ses_1","workspacePath":"/repo"});
    assert!(confirms(json!([row.clone()])));
    assert!(confirms(json!(["junk", row])));
    // The index keeps the registered root, which may end with a slash.
    assert!(confirms(json!([{"taskId":"ses_1","workspacePath":"/repo/"}])));
    assert!(!confirms(json!([])));
    assert!(!confirms(json!({"taskId":"ses_1","workspacePath":"/repo"})));
    assert!(!confirms(
        json!([{"taskId":"ses_2","workspacePath":"/repo"}])
    ));
    assert!(!confirms(json!(null)));
}

#[test]
fn rpc_errors_say_whether_the_native_side_may_have_archived() {
    assert_eq!(
        rpc_failure(&ZcodeConnectionError::RemoteRpcError("no".into())),
        Failure::Rejected
    );
    assert_eq!(
        rpc_failure(&ZcodeConnectionError::ServerUnavailable),
        Failure::NotAttempted {
            reason: "runtime_unavailable",
            retryable: true
        }
    );
    assert_eq!(
        rpc_failure(&ZcodeConnectionError::OutcomeUnknown),
        Failure::Unknown("native_rpc_outcome_unknown")
    );
    assert_eq!(
        rpc_failure(&ZcodeConnectionError::TimedOut),
        Failure::Unknown("native_rpc_outcome_unknown")
    );
}

#[test]
fn faults_carry_the_outcome_a_caller_needs_to_avoid_a_blind_retry() {
    let unknown = fault(&Failure::Unknown("not_in_archived_list"));
    assert_eq!(unknown.code, -32000);
    assert_eq!(
        unknown.data,
        Some(
            json!({"method":"archiveSession","outcome":"unknown","retryable":false,"reason":"not_in_archived_list"})
        )
    );
    assert_eq!(
        fault(&Failure::Rejected).data.unwrap()["outcome"],
        "rejected"
    );
    let missing = fault(&Failure::NotAttempted {
        reason: "target_missing",
        retryable: false,
    });
    assert_eq!(missing.data.unwrap()["retryable"], false);
}

#[test]
fn native_calls_send_the_exact_workspace_triple() {
    assert_eq!(
        workspace(&target()),
        json!({"workspacePath":"/repo","workspaceIdentity":"/repo","workspaceKey":"/repo"})
    );
    assert_eq!(
        params_for(&target(), "ses_1"),
        json!({"workspacePath":"/repo","workspaceIdentity":"/repo","workspaceKey":"/repo","taskId":"ses_1"})
    );
}

#[test]
fn success_reply_names_the_archived_session() {
    assert_eq!(archived("ses_1"), json!({"ok":true,"sessionId":"ses_1"}));
}

#[test]
fn target_rows_are_read_with_optional_columns_and_deleted_rows_excluded() {
    let tasks = Connection::open_in_memory().unwrap();
    tasks
        .execute_batch(
            "create table tasks(task_id,workspace_path,updated_at,deleted);
             insert into tasks values('ses_1','/index',1,0),('gone','/x',1,1);",
        )
        .unwrap();
    let native = Connection::open_in_memory().unwrap();
    native
        .execute_batch(
            "create table session(id,directory);
             insert into session values('ses_1','/native');",
        )
        .unwrap();
    let (task, nat) = read_rows(&tasks, Some(&native), "ses_1").unwrap().unwrap();
    assert_eq!(
        task,
        TaskRow {
            workspace_path: Some("/index".into()),
            identity: None,
            key: None
        }
    );
    assert_eq!(
        nat,
        NativeRow {
            directory: Some("/native".into()),
            workspace_id: None
        }
    );
    assert!(read_rows(&tasks, Some(&native), "gone").unwrap().is_none());
    assert!(
        read_rows(&tasks, Some(&native), "missing")
            .unwrap()
            .is_none()
    );
    let (_, without_native) = read_rows(&tasks, None, "ses_1").unwrap().unwrap();
    assert_eq!(without_native, NativeRow::default());
}
