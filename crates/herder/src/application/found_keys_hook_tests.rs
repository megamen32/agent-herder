use super::super::found_keys::tests::api_key;
use super::*;

fn ids() -> impl FnMut() -> String {
    let mut last = 0;
    move || {
        last += 1;
        format!("{last:010x}")
    }
}

const MARK: &str = "<secret:found-api-key-0000000001>";

fn read(kept: &mut Vec<Kept>) -> Value {
    let input = json!({"hook_event_name": "PostToolUse", "tool_name": "Read", "tool_input": {"file_path": "/a"},
        "tool_response": {"type": "text", "file": {"content": format!("key: {}\n", api_key()), "numLines": 1}}});
    after(&input, kept, &mut ids())
}

fn call(tool: &str, args: Value) -> Value {
    json!({"hook_event_name": "PreToolUse", "tool_name": tool, "tool_input": args})
}

#[test]
fn a_result_keeps_its_form_and_a_key_its_mark() {
    let mut kept = Vec::new();
    let answer = read(&mut kept);
    let output = &answer["hookSpecificOutput"]["updatedToolOutput"];
    assert_eq!(
        *output,
        json!({"type": "text", "file": {"content": format!("key: {MARK}\n"), "numLines": 1}})
    );
    assert_eq!(read(&mut kept), answer);
    assert_eq!(kept.len(), 1);
}

#[test]
fn a_harness_with_turn_ids_gets_the_text_as_a_reason() {
    let input = json!({"turn_id": "t", "tool_response": format!("key: {}", api_key())});
    let answer = after(&input, &mut Vec::new(), &mut ids());
    assert_eq!(
        answer,
        json!({"decision": "block", "reason": format!("key: {MARK}{REST_LOST}")})
    );
}

#[test]
fn a_result_without_a_key_is_left_alone() {
    let input =
        json!({"tool_response": {"stdout": "commit 4b105cb7f3ac17be04d5826f1b7c93ad20e648b1"}});
    assert_eq!(after(&input, &mut Vec::new(), &mut ids()), json!({}));
}

#[test]
fn a_command_and_a_file_get_the_key_back() {
    let mut kept = Vec::new();
    read(&mut kept);
    let edit = call(
        "Edit",
        json!({"file_path": "/a", "old_string": format!("key: {MARK}"), "new_string": "", "replace_all": false}),
    );
    assert_eq!(
        before(&edit, &kept),
        json!({"hookSpecificOutput": {"hookEventName": "PreToolUse", "updatedInput":
            {"file_path": "/a", "old_string": format!("key: {}", api_key()), "new_string": "", "replace_all": false}}})
    );
    let mut command = call("Bash", json!({"command": format!("curl -H 'X: {MARK}' x")}));
    command["turn_id"] = json!("t");
    let output = before(&command, &kept)["hookSpecificOutput"].clone();
    assert_eq!(
        output["updatedInput"]["command"],
        format!("curl -H 'X: {}' x", api_key())
    );
    assert_eq!(output["permissionDecision"], "allow");
}

#[test]
fn a_letter_keeps_the_mark() {
    let mut kept = Vec::new();
    read(&mut kept);
    let letter = call(
        "mcp__herder__mailbox_post",
        json!({"text": format!("the file has {MARK}")}),
    );
    assert_eq!(before(&letter, &kept), json!({}));
}

#[test]
fn a_mark_nobody_knows_never_reaches_a_file() {
    let args = json!({"file_path": "/a", "content": format!("key: {MARK}")});
    let output = before(&call("Write", args.clone()), &[])["hookSpecificOutput"].clone();
    assert_eq!(output["permissionDecision"], "deny");
    assert_eq!(
        before(&call("mcp__bezhands__exec", args), &[]),
        json!({}),
        "that server has its own marks"
    );
}

#[test]
fn old_keys_are_forgotten_first() {
    let mut kept = Vec::new();
    for n in 0..=KEPT_KEYS {
        keep(&mut kept, "k", &format!("v{n}"), &n.to_string());
        keep(&mut kept, "k", "v0", "used");
    }
    assert_eq!(kept.len(), KEPT_KEYS);
    assert!(kept.iter().any(|key| key.value == "v0") && !kept.iter().any(|key| key.value == "v1"));
}

#[cfg(unix)]
#[test]
fn the_file_outlives_the_program_and_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("keys.json");
    let shown = answer(
        &json!({"hook_event_name": "PostToolUse", "tool_response": api_key()}),
        &path,
    )
    .unwrap();
    let mark = shown["hookSpecificOutput"]["updatedToolOutput"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let used = answer(
        &call("Bash", json!({"command": format!("echo {mark}")})),
        &path,
    )
    .unwrap();
    assert_eq!(
        used["hookSpecificOutput"]["updatedInput"]["command"],
        format!("echo {}", api_key())
    );
}
