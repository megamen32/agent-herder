use super::*;

#[test]
fn stale_or_missing_evidence_is_not_a_complete_empty_list() {
    let s = session(&json!({"session_id":"x"}), Some(2), "host", 0);
    assert!(snapshot(vec![s.clone()], true, 15000).is_err());
    assert_eq!(snapshot(vec![s.clone()], false, 14999).unwrap(), json!([s]));
    assert!(snapshot(vec![], false, 0).is_err());
    assert_eq!(snapshot(vec![], true, 0).unwrap(), json!([]));
}

#[test]
fn exact_identity_and_current_state_only() {
    let row = json!({"session_id":"x","title":"C2","workspace_dir":"/work","status":{"status_type":2}});
    assert!(identity("other", &row).is_err());
    assert!(identity("x", &Value::Null).is_err());
    assert!(identity("x", &row).is_ok());
    for (n, status, permission) in [(0, "idle", false), (1, "idle", false), (2, "running", false), (3, "idle", true)] {
        let state = continuation(&json!({"state":n})).unwrap();
        let s = session(&row, Some(state), "host", 1000);
        assert_eq!(s["status"], status);
        assert_eq!(s["needsPermission"], permission);
        assert_eq!(s["title"], "C2");
        assert_eq!(s["meta"]["nativeContinuationState"], n);
    }
    assert!(continuation(&json!({"state":4})).is_err());
    assert_eq!(iso(0), "1970-01-01T00:00:00.000Z");
}

#[test]
fn bounded_messages_validate_even_discarded_rows() {
    let mut rows =
        json!([{"session_id":"other"},{"msg_id":"native","turn_id":"t","msg_content":"answer","role":"assistant"}]);
    assert!(messages("x", &rows, 1).is_err());
    rows[0]["session_id"] = json!("x");
    let result = messages("x", &rows, 1).unwrap();
    assert_eq!(result.as_array().unwrap().len(), 1);
    assert_eq!(result[0]["turnId"], "t");
    assert_eq!(result[0]["parts"][0]["text"], "answer");
    assert!(messages("x", &Value::Null, 2).is_err());
}

#[test]
fn goals_hide_system_and_context() {
    for (prompt, expected) in [
        ("[System]\nsecret", ""),
        ("<system>\n[User]\nПредыдущие реплики: a\n[User]\nТекущая реплика: ответь", "ответь"),
        ("[system]\n[user]\nзапрос", "запрос"),
        ("a\nb", "a b"),
    ] {
        assert_eq!(goal(prompt), expected);
    }
    assert_eq!(clip(&"я".repeat(161), 160).chars().count(), 160);
    let row = json!({"session_id":"x","title":"[system] secret","first":"hello"});
    let s = session(&row, None, "host", 1);
    assert_eq!(s["title"], "hello");
    assert_eq!(s["meta"]["goalSource"], "runtime_first_message");
    assert_eq!(thread_goal(&json!({"verification":" ","proposal":"ok","reason":"no"}))["result"], "ok");
}

#[test]
fn lease_and_workspace_guards() {
    let lease = json!({"session_id":"x"});
    assert!(proven(&lease, 2, 1, true));
    assert!(!proven(&lease, 1, 1, true));
    assert!(!proven(&lease, 2, 1, false));
    assert!(system(" [SYSTEM]"));
    assert!(!system("user"));
    assert_eq!(pid("turn-lease:123:abc"), Some(123));
    for bad in ["turn-lease:0:x", "turn-lease:-2:x", "turn-lease:12", "stale"] {
        assert_eq!(pid(bad), None);
    }
    assert!(valid("x"));
    assert!(!valid("a\nb"));
    assert!(!valid(&"x".repeat(513)));
    let row = json!({"session_id":"x","runtime":"pi-agent","archived":0,"workspace_dir":"/work"});
    assert_eq!(workspace("x", &row), Some("/work"));
    assert_eq!(workspace("y", &row), None);
    for field in ["runtime", "archived", "workspace_dir"] {
        let mut bad = row.clone();
        bad[field] = json!("bad");
        assert_eq!(workspace("x", &bad), None);
    }
}
