use super::native::*;
use super::web::*;
use serde_json::json;

#[test]
fn control_never_crosses_transports() {
    for (id, stop, interrupt) in [
        ("local", true, false),
        ("session_ABC", false, true),
        ("session_../x", false, false),
        ("cse_123", false, false),
    ] {
        assert_eq!(route("stopSession", id), if stop { Route::Cli } else { Route::Reject });
        assert_eq!(route("cancelTurn", id), if interrupt { Route::Web } else { Route::Reject });
        assert_eq!(route("sendMessage", id) == Route::Cli, stop);
    }
    assert_eq!(route("listSessions", ""), Route::Both);
    assert_eq!(route("getParent", "session_X"), Route::Web);
}

#[test]
fn native_history_preserves_identity_and_bytes() {
    let text = r#"broken
{"type":"human","cwd":"/work","message":{"content":"hello"}}
{"type":"assistant","uuid":"u","message":{"model":"m","content":[{"type":"text","text":"hi"},{"type":"thinking","text":"hidden"}]}}
{"customTitle":"Named"}
{"sessionId":"elsewhere","cwd":"/other"}"#;
    let (row, msgs) = project("s", text, "now", "host", true).unwrap();
    assert_eq!(row["title"], "Named");
    assert_eq!(row["cwd"], "/work");
    assert_eq!(row["model"], "m");
    assert_eq!(msgs[1]["id"], "u");
    assert_eq!(transcript(&msgs), "User: hello\n\nAssistant: hi");
    assert!(message(json!({"type":"system"}), "s", 0).is_none());
    assert!(project("s", "broken", "now", "host", false).is_none());
    let export = raw(std::path::Path::new("/f"), &[0, 255]);
    assert_eq!(export["bytes_base64"], "AP8=");
    assert_eq!(export["source"]["location"], "/f");
}

#[test]
fn event_mentions_need_parent_confirmation() {
    assert!(!web_id("session_/interrupt"));
    let child = json!({"id":"session_B","parent_session_id":"session_A","connection_status":"connected"});
    let other = json!({"id":"session_C","parent_session_id":"session_D"});
    let found = children(&[child.clone(), other], "session_A", "now");
    assert_eq!(found.len(), 1);
    assert_eq!(found["session_B"]["status"], "running");
    let mentions = [json!("session_A session_B session_C session_C")];
    assert_eq!(references(&mentions, "session_A", &found), ["session_C"]);
    let web = session(&child, "now").unwrap();
    let local = json!({"hostId":"local","id":"s","cwd":"/work"});
    let rows = merge(vec![local.clone()], Ok(json!([web, web])), None);
    assert_eq!(rows.as_array().unwrap().len(), 2);
    assert_eq!(merge(vec![local.clone()], Ok(json!([web])), Some("/work")), json!([local]));
}
