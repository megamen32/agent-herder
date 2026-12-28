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

/// In a claude.ai project an agent answers through a tool call; the row shape
/// is the one the live events API returned for a project thread.
#[test]
fn a_project_thread_answer_is_read_from_the_tool_it_speaks_through() {
    let row = |content| json!({"type":"assistant","uuid":"u","message":{"role":"assistant","content":content}});
    let call = |name: &str, input| json!({"type":"tool_use","id":"toolu_1","name":name,"input":input});
    let said = call("mcp__hearthbot__post_message", json!({"text":"Готово","update_type":"result"}));
    let ask = json!({"question":"Катить?","context":"Тесты зелёные","options":[{"label":"Да"},{"label":"Нет"}]});
    let long = json!([{"type":"text","text":"note"}, said]);
    for (content, expected) in [
        (json!([said]), Some("Готово")),
        (long, Some("note Готово")),
        (json!([call("mcp__hearthbot__request_decision", ask)]), Some("Катить?\nТесты зелёные\n- Да\n- Нет")),
        (json!([call("Bash", json!({"text":"ls"}))]), None),
        (json!([call("post_message", json!({"text":"other tool"}))]), None),
        (json!([call("mcp__hearthbot__post_message", json!({"text":7}))]), None),
    ] {
        let read = message(row(content), "session_A", 0);
        assert_eq!(read.as_ref().and_then(|m| m["text"].as_str()), expected);
    }
}

#[test]
fn result_events_mark_only_their_next_assistant_before_a_user() {
    let marked = mark_result_events(vec![
        json!({"payload":{"type":"result","is_error":false}}),
        json!({"payload":{"type":"assistant","message":{"content":"A2"}}}),
        json!({"payload":{"type":"tool_result"}}),
        json!({"payload":{"type":"user","message":{"role":"user","content":"U2"}}}),
        json!({"payload":{"type":"result","is_error":true}}),
        json!({"payload":{"type":"assistant","message":{"content":"A1"}}}),
        json!({"payload":{"type":"user","message":{"role":"user","content":"U1"}}}),
    ]);
    assert_eq!(marked[1]["payload"]["completionStatus"], "finished_successfully");
    assert_eq!(marked[5]["payload"]["completionStatus"], "failed");
}

#[test]
fn result_marker_does_not_cross_a_user_row() {
    let marked = mark_result_events(vec![
        json!({"payload":{"type":"result","is_error":false}}),
        json!({"payload":{"type":"user","message":{"role":"user","content":"U"}}}),
        json!({"payload":{"type":"assistant","message":{"content":"old"}}}),
    ]);
    assert!(marked[2]["payload"]["endTurn"].is_null());
}

#[test]
fn result_marker_tool_result_clears_and_post_message_marks() {
    let marked = mark_result_events(vec![
        json!({"payload":{"type":"result","is_error":false}}),
        json!({"payload":{"type":"tool_result"}}),
        json!({"payload":{"type":"post_message","message":{"content":"reply"}}}),
    ]);
    assert!(marked[2]["payload"]["endTurn"].is_null());
    let marked = mark_result_events(vec![
        json!({"payload":{"type":"result","is_error":false}}),
        json!({"payload":{"type":"post_message","message":{"content":"reply"}}}),
    ]);
    assert_eq!(marked[1]["payload"]["completionStatus"], "finished_successfully");
}
