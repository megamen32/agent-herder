use super::*;

#[test]
fn queued_and_sync_share_a_deadline_and_slots() {
    let mut rows = Sessions::from([("s".into(), (Value::Null, vec![]))]);
    for queue in [true, false] {
        let p = serde_json::from_value(json!({"id":"s","options":{"queue":queue,"message":"m"}})).unwrap();
        let action = plan("sendMessage", &p, &mut rows, None, false, 3);
        assert!(matches!(action, Plan::Run(_, 300, q) if q == queue));
        let full = plan("sendMessage", &p, &mut rows, None, false, 4);
        assert!(matches!(full, Plan::Reply(v) if v["ok"] == false));
    }
}

#[test]
fn stop_requires_ownership() {
    for owned in [false, true] {
        let params = Params::default();
        let action = plan("stopSession", &params, &mut Sessions::new(), None, owned, 0);
        assert_eq!(matches!(action, Plan::Stop), owned);
    }
}

#[test]
fn session_projection_skips_broken_records_and_preserves_models() {
    let text = r#"{"type":"user","timestamp":"2026-07-19T00:00:00Z","cwd":"/work","message":{"role":"user","content":"Inspect"}}
broken
{"type":"assistant","message":{"role":"assistant","model":"Lite","content":[{"type":"text","text":"Done"}]}}"#;
    let (row, msgs) = project_session("qs_test", text, "/default", "fallback", "local", false).unwrap();
    assert_eq!(msgs[1]["id"], "qs_test:3");
    assert!(project_session("s", "broken", "", "", "", false).is_none());
    assert_eq!(row["id"], "qs_test");
    assert_eq!(row["cwd"], "/work");
    assert_eq!(row["title"], "Inspect");
    assert_eq!(row["model"], "Lite");
    assert_eq!(row["messageCount"], 2);
    assert_eq!(row["lastMessage"], "Done");
}

#[test]
fn model_catalog_and_resume_arguments_are_exact() {
    assert_eq!(models("Models\nUltimate\nLite\nUltimate\nnot valid!\n"), ["Ultimate", "Lite"]);
    let opts = json!({"message":"Continue"});
    let args = resume_args("s", &opts, Some("Ultimate"), false, 0).unwrap();
    assert_eq!(args.join(" "), "-p Continue --resume s --output-format json --model Ultimate");
}

#[test]
fn identifiers_and_launch_are_restricted() {
    assert!(valid_id("qs_test"));
    assert!(!valid_id("../secret"));
    assert!(!valid_id(""));
    for (busy, n) in [(true, 1), (false, 4)] {
        assert!(resume_args("s", &json!({"message":"m"}), None, busy, n).is_err());
    }
    assert!(resume_args("s", &json!({"message":"m","steer":true}), None, false, 0).is_err());
    assert_eq!(control(None), json!({"ok":true}));
    assert_eq!(control(Some("x")), json!({"ok":false,"error":"x"}));
}
