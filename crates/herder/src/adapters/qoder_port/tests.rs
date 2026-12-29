use super::*;
use crate::adapters::ahap_contract::by_name;
use crate::adapters::ahap_dispatch::Profile;

#[test]
fn cloud_creation_only_with_web_profiles() {
    for (claude, web) in [(true,true),(true,false),(false,true),(false,false)] {
        assert_eq!(method_names(claude, web).contains(&"createSession"), claude && web);
    }
}

#[test]
fn literal_qoder_args() {
    for raw in [None, Some(""), Some(" [] ")] {
        assert!(qoder_args(raw).unwrap().is_empty());
    }
    assert_eq!(
        qoder_args(Some(r#" ["", " a b ", "$(echo foo);$HOME", "*"] "#)).unwrap(),
        ["", " a b ", "$(echo foo);$HOME", "*"]
    );
    for raw in [" \t", "null", "{}", "secret", r#""secret""#, r#"["secret",1]"#] {
        assert_eq!(qoder_args(Some(raw)).unwrap_err(), "QODER_ARGS must be a JSON array of strings");
    }
}

/// Every method of the TS `QoderAdapter` class (`src/adapters/qoder.ts`).
const TS_METHODS: [&str; 12] = [
    "init",
    "listSessions",
    "getSession",
    "sendMessage",
    "stopSession",
    "respondPermission",
    "setPermissions",
    "changeModel",
    "listModels",
    "resumeSession",
    "getTranscript",
    "getRawTranscript",
];

#[test]
fn queued_and_sync_share_a_deadline_and_slots() {
    let mut rows = Sessions::from([("s".into(), (Value::Null, vec![]))]);
    for queue in [true, false] {
        let p = serde_json::from_value(json!({"id":"s","options":{"queue":queue,"message":"m"}}))
            .unwrap();
        let action = plan("sendMessage", &p, &mut rows, None, false, 3, false);
        assert!(matches!(action, Plan::Run(_, 300_000, q) if q == queue));
        let full = plan("sendMessage", &p, &mut rows, None, false, 4, false);
        assert!(matches!(full, Plan::Reply(v) if v["ok"] == false));
    }
}

#[test]
fn stop_requires_an_owned_or_external_process() {
    let cases = [
        (false, false, false),
        (true, false, true),
        (false, true, true),
        (true, true, true),
    ];
    for (owned, external, want_stop) in cases {
        let params = Params::default();
        let action = plan(
            "stopSession",
            &params,
            &mut Sessions::new(),
            None,
            owned,
            0,
            external,
        );
        let is_stop = matches!(action, Plan::Stop);
        assert_eq!(is_stop, want_stop, "owned {owned} external {external}");
        if !is_stop {
            let Plan::Reply(v) = action else {
                panic!("expected reply")
            };
            assert_eq!(v["error"], "No running Qoder process found for session ''");
        }
    }
}

#[test]
fn session_projection_skips_broken_records_and_preserves_models() {
    let text = r#"{"type":"user","timestamp":"2026-07-19T00:00:00Z","cwd":"/work","message":{"role":"user","content":"Inspect"}}
broken
{"type":"assistant","message":{"role":"assistant","model":"Lite","content":[{"type":"text","text":"Done"}]}}"#;
    let (row, msgs) = project_session("qs_test", text, "/default", "fallback", "local", false);
    assert_eq!(msgs[1]["id"], "qs_test:3");
    assert_eq!(row["id"], "qs_test");
    assert_eq!(row["cwd"], "/work");
    assert_eq!(row["title"], "Inspect");
    assert_eq!(row["model"], "Lite");
    assert_eq!(row["messageCount"], 2);
    assert_eq!(row["lastMessage"], "Done");
}

#[test]
fn unreadable_or_empty_session_is_still_listed_like_ts() {
    for text in ["broken", ""] {
        let (row, msgs) = project_session("s", text, "/default", "fallback", "local", true);
        assert!(msgs.is_empty(), "text {text:?}");
        assert_eq!(row["messageCount"], 0);
        assert_eq!(row["title"], "Untitled Qoder session");
        assert_eq!(row["status"], "running");
        assert!(row.get("lastMessage").is_none());
    }
}

#[test]
fn message_count_counts_user_and_assistant_rows_even_without_text() {
    let text = concat!(
        r#"{"type":"user","message":{"role":"user","content":""}}"#,
        "\n",
        r#"{"type":"assistant","message":{"role":"assistant","content":"Done"}}"#,
        "\n",
        r#"{"type":"system","message":{"role":"system","content":"x"}}"#,
    );
    let (row, msgs) = project_session("s", text, "/d", "t", "local", false);
    assert_eq!(row["messageCount"], 2);
    assert_eq!(msgs.len(), 1);
}

#[test]
fn model_catalog_and_resume_arguments_are_exact() {
    assert_eq!(
        models("Models\nUltimate\nLite\nUltimate\nnot valid!\n"),
        ["Ultimate", "Lite"]
    );
    let opts = json!({"message":"Continue"});
    let args = resume_args("s", &opts, Some("Ultimate"), false, 0).unwrap();
    assert_eq!(
        args.join(" "),
        "-p Continue --resume s --output-format json --model Ultimate"
    );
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
    assert_eq!(
        resume_args("s", &Value::Null, None, false, 0).unwrap_err(),
        "Missing message"
    );
    assert_eq!(control(None), json!({"ok":true}));
    assert_eq!(control(Some("x")), json!({"ok":false,"error":"x"}));
}

#[test]
fn every_ts_adapter_method_is_declared_on_the_ahap_profile() {
    let names = method_names(false, false);
    for name in TS_METHODS {
        assert!(names.contains(&name), "missing AHAP method {name}");
        assert!(
            by_name(name).is_some(),
            "AHAP contract has no method {name}"
        );
    }
    assert!(Profile::new("qoder", &names).is_ok());
}

#[test]
fn permission_methods_report_the_ts_errors_without_a_session() {
    let p = Params::default();
    let permission = plan(
        "respondPermission",
        &p,
        &mut Sessions::new(),
        None,
        false,
        0,
        false,
    );
    let Plan::Reply(v) = permission else {
        panic!("expected reply")
    };
    assert_eq!(
        v,
        json!({"ok":false,"error":"Qoder CLI permission prompts are not exposed through its remote CLI protocol"})
    );
    let perms = plan(
        "setPermissions",
        &p,
        &mut Sessions::new(),
        None,
        false,
        0,
        false,
    );
    let Plan::Reply(v) = perms else {
        panic!("expected reply")
    };
    assert_eq!(
        v,
        json!({"ok":false,"error":"Qoder permissions must be configured at CLI startup"})
    );
}

#[test]
fn change_model_without_session_sets_the_default_model() {
    let p: Params = serde_json::from_value(json!({"id":"","model":"Lite"})).unwrap();
    let action = plan(
        "changeModel",
        &p,
        &mut Sessions::new(),
        None,
        false,
        0,
        false,
    );
    assert!(matches!(action, Plan::SetDefault(m) if m == "Lite"));
}

#[test]
fn change_model_checks_the_model_and_the_session() {
    let mut rows = Sessions::from([("s".into(), (Value::Null, vec![]))]);
    let cases = [
        (json!({"id":"s"}), "Missing model"),
        (
            json!({"id":"gone","model":"Lite"}),
            "Qoder session 'gone' not found",
        ),
    ];
    for (params, want) in cases {
        let p: Params = serde_json::from_value(params.clone()).unwrap();
        let action = plan("changeModel", &p, &mut rows, None, false, 0, false);
        match action {
            Plan::Reply(v) => assert_eq!(v["error"], want, "params {params}"),
            _ => panic!("expected reply for {params}"),
        }
    }
    let p: Params = serde_json::from_value(json!({"id":"s","model":"Lite"})).unwrap();
    assert!(matches!(
        plan("changeModel", &p, &mut rows, None, false, 0, false),
        Plan::Set("Lite")
    ));
}

#[test]
fn models_filters_non_model_lines() {
    let cases: [(&str, &[&str]); 7] = [
        ("Model\nModels\nqoder-pro", &["qoder-pro"]),
        ("----\nqoder-pro", &["qoder-pro"]),
        ("error reading model list\nqoder-pro", &["qoder-pro"]),
        ("", &[]),
        ("  qoder-pro  \n\tqoder-lite\t", &["qoder-pro", "qoder-lite"]),
        (
            "qoder-pro\nqoder-lite\nvendor/model:v2",
            &["qoder-pro", "qoder-lite", "vendor/model:v2"],
        ),
        (
            "Model\n----\nerror reading model list\nModels\nqoder-pro\nqoder-pro",
            &["qoder-pro"],
        ),
    ];
    for (raw, expected) in cases {
        assert_eq!(models(raw), expected, "input: {raw:?}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn shared_run_preserves_large_cli_output() {
    let child = tokio::process::Command::new("head")
        .args(["-c", "200000", "/dev/zero"])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("spawn head");
    let (_keep, stop) = tokio::sync::oneshot::channel();
    let output = runtime::run(child, stop, 10_000).await.ok();
    assert_eq!(output.as_ref().map(String::len), Some(200000));
    assert!(output.unwrap().bytes().all(|byte| byte == 0));
}

#[test]
fn list_models_deadline_is_2400_milliseconds() {
    let params = Params::default();
    let action = plan("listModels", &params, &mut Sessions::new(), None, false, 0, false);
    let Plan::Run(args, deadline, queued) = action else {
        panic!("expected CLI plan");
    };
    assert_eq!(args, vec!["--list-models"]);
    assert!(!queued);
    assert_eq!(deadline, 2400);
}
