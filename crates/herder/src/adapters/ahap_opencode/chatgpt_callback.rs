use super::{AhapOpenCode, ReadError, Value, json, valid_native_id};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::application::scoped_stop::wait_automation::{NativeTurn, native_turn};
use std::collections::{HashMap, HashSet};

// Automatic enrollments store a typed AHAP receipt, manual ones a native input.
pub(crate) fn chatgpt_callback_input(raw: &str) -> Option<String> {
    match super::ReceiptReference::decode(raw).ok()? {
        super::ReceiptReference::Message(id) => Some(id),
        super::ReceiptReference::Turn(_) => None,
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn read(
    port: &AhapOpenCode,
    session: &str,
    user: &str,
) -> Result<Option<NativeTurn>, ReadError> {
    let history = port.raw_call("getSessionMessages", history_request(session))?;
    Ok(completed(&history, session, user))
}

/// Pure: the read of herder's own round over the chats it waits for. It says so (`background`), so that the runner lets a
/// read somebody asked for go in between.
fn history_request(session: &str) -> Value {
    json!({"id": session, "limit": 200, "includeIndexObservation": true, "background": true})
}

/// Pure: the read that asks whether one message landed. A chat's history may not show it until its turn ends, so the runner
/// may answer from the receipt of its own send (`confirmMessageId`).
pub(super) fn receipt_request(session: &str, message: &str) -> Value {
    json!({"id": session, "limit": 200, "confirmMessageId": message})
}

// Browser history is the active branch. Only explicit non-final commentary
// may separate the enrolled input from a single final answer.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn completed(history: &Value, session: &str, user: &str) -> Option<NativeTurn> {
    let mut evidence = HashMap::new();
    for item in history["index_observations"].as_array()? {
        if evidence
            .insert(item["id"].as_str()?, &item["metadata"])
            .is_some()
        {
            return None;
        }
    }
    let mut seen = HashSet::new();
    let mut enrolled = false;
    let mut answer = None;
    for row in history["messages"].as_array()? {
        let id = row["id"].as_str()?;
        if row["sessionId"] != session
            || row["nativeMessageId"] != id
            || !valid_native_id(id)
            || !seen.insert(id)
        {
            return None;
        }
        if answer.is_some() {
            if row["role"] == "user" {
                break;
            }
            return None;
        }
        if !enrolled {
            if id == user {
                if row["role"] != "user" {
                    return None;
                }
                enrolled = true;
            }
            continue;
        }
        if row["role"] != "assistant" {
            return None;
        }
        let meta = evidence.get(id)?;
        if meta["phase"] == "commentary" && meta["endTurn"] == false {
            continue;
        }
        if meta["completionStatus"] != "finished_successfully"
            || meta["endTurn"] != true
            || !(meta["phase"].is_null() || meta["phase"] == "final")
        {
            return None;
        }
        answer = row["text"].as_str().filter(|s| !s.trim().is_empty());
        answer?;
    }
    let mut turn = native_turn(user, "completed")?;
    turn.last_assistant = Some(answer?.to_owned());
    Some(turn)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_callback_round_names_itself_as_background() {
        assert_eq!(receipt_request("chat", "m-1"), json!({"id":"chat","limit":200,"confirmMessageId":"m-1"}));
        assert_eq!(history_request("chat"), json!({"id":"chat","limit":200,"includeIndexObservation":true,"background":true}));
    }

    #[test]
    fn chatgpt_cloud_completion_uses_one_native_input_for_auto_and_manual_enrollment() {
        for (raw, expected) in [
            (
                r#"ahap-receipt:v1:{"kind":"message","native_id":"input"}"#,
                Some("input"),
            ),
            ("input", Some("input")),
            (
                r#"ahap-receipt:v1:{"kind":"turn","native_id":"input"}"#,
                None,
            ),
            ("ahap-receipt:v1:bad", None),
            ("", None),
        ] {
            assert_eq!(chatgpt_callback_input(raw).as_deref(), expected);
        }
    }


    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn final_answer_survives_a_later_user_message_but_not_later_assistant() {
        let base = json!({
            "messages":[
                {"sessionId":"s","nativeMessageId":"u","id":"u","role":"user"},
                {"sessionId":"s","nativeMessageId":"a","id":"a","role":"assistant","text":"answer"}
            ],
            "index_observations":[
                {"id":"a","metadata":{"phase":"final","completionStatus":"finished_successfully","endTurn":true}}
            ]
        });
        let mut user_after = base.clone();
        user_after["messages"].as_array_mut().unwrap().push(json!({
            "sessionId":"s","nativeMessageId":"u2","id":"u2","role":"user","text":"next"
        }));
        assert_eq!(completed(&user_after, "s", "u").unwrap().last_assistant.as_deref(), Some("answer"));

        let mut assistant_after = base.clone();
        assistant_after["messages"].as_array_mut().unwrap().push(json!({
            "sessionId":"s","nativeMessageId":"a2","id":"a2","role":"assistant","text":"later"
        }));
        assert!(completed(&assistant_after, "s", "u").is_none());

        let mut user_then_assistant = user_after.clone();
        user_then_assistant["messages"].as_array_mut().unwrap().push(json!({
            "sessionId":"s","nativeMessageId":"a2","id":"a2","role":"assistant","text":"later"
        }));
        assert_eq!(completed(&user_then_assistant, "s", "u").unwrap().last_assistant.as_deref(), Some("answer"));

        let only_users = json!({
            "messages":[
                {"sessionId":"s","nativeMessageId":"u","id":"u","role":"user"},
                {"sessionId":"s","nativeMessageId":"u2","id":"u2","role":"user"}
            ],
            "index_observations":[]
        });
        assert!(completed(&only_users, "s", "u").is_none());
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn chatgpt_callback_rejects_foreign_streaming_and_ambiguous_history() {
        let history = json!({"messages":[
            {"sessionId":"s","nativeMessageId":"u","id":"u","role":"user"},
            {"sessionId":"s","nativeMessageId":"c","id":"c","role":"assistant"},
            {"sessionId":"s","nativeMessageId":"a","id":"a","role":"assistant","text":"yes"}],
            "index_observations":[
            {"id":"a","metadata":{"phase":"final","completionStatus":"finished_successfully","endTurn":true}},
            {"id":"c","metadata":{"phase":"commentary","endTurn":false}}]});
        assert_eq!(
            completed(&history, "s", "u")
                .unwrap()
                .last_assistant
                .as_deref(),
            Some("yes")
        );
        assert!(completed(&history, "s", "other").is_none());
        for (path, value) in [
            ("/messages/0/sessionId", json!("other")),
            ("/messages/2/nativeMessageId", json!("other")),
            ("/messages/1/role", json!("user")),
            ("/messages/2/text", json!("  ")),
            ("/messages/1", history["messages"][0].clone()),
            ("/index_observations/0/id", json!("other")),
            ("/index_observations/1/id", json!("a")),
            (
                "/index_observations/1/metadata",
                history["index_observations"][0]["metadata"].clone(),
            ),
            ("/index_observations/0/metadata/endTurn", json!(false)),
            ("/index_observations/0/metadata/phase", json!("analysis")),
            (
                "/index_observations/0/metadata/completionStatus",
                json!("in_progress"),
            ),
        ] {
            let mut bad = history.clone();
            *bad.pointer_mut(path).unwrap() = value;
            assert!(completed(&bad, "s", "u").is_none(), "{path}");
        }
    }
}
pub(super) fn binding(
    adapter: &super::AhapOpenCode,
    target: &crate::domain::address::SessionAddress,
    input: &str,
    confirm: Option<&str>,
) -> Option<serde_json::Value> {
    if adapter.policy.harness != "chatgpt" || !adapter.matches(target) {
        return None;
    }
    adapter
        .raw_call(
            "chatgptBinding",
            serde_json::json!({"id":target.native_session_id,"input":input,"confirm":confirm}),
        )
        .ok()
}
