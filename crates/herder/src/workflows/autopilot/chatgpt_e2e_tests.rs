//! The ChatGPT runner's recorded answers (tests/fixtures/chatgpt-runner, 22.12.2026) through the production
//! readers: the autopilot's session transport (`session_source::translate`) for the chats the tick reads
//! through herder, and the ask answer (`remote_poll::remote_answer`) followed by the strict verdict
//! (`autopilot_review::parse_verdict`). Only the prompt id and the text of a reply are substituted.
use super::session_source::{self, Translation};
use crate::adapters::chatgpt::autopilot_review::{Verdict, parse_verdict};
use crate::adapters::chatgpt::Role;
use crate::workflows::remote_poll::remote_answer;
use serde_json::Value;

fn fixture(text: &str) -> Value {
    serde_json::from_str::<Value>(text).unwrap()["result"].clone()
}

fn work_messages() -> Value {
    fixture(include_str!("../../../tests/fixtures/chatgpt-runner/work_chat.session_messages.json"))
}

fn work_status() -> Value {
    fixture(include_str!("../../../tests/fixtures/chatgpt-runner/work_chat.session_status.json"))
}

fn leader_messages() -> Value {
    fixture(include_str!("../../../tests/fixtures/chatgpt-runner/leader_escape.session_messages.json"))
}

fn leader_status() -> Value {
    fixture(include_str!("../../../tests/fixtures/chatgpt-runner/leader_escape.session_status.json"))
}

fn receipt(native_id: &str) -> String {
    format!("ahap-receipt:v1:{}", serde_json::json!({"kind": "message", "native_id": native_id}))
}

/// The reply rows of a page, as the verdict tests substitute their text.
fn with_reply_text(mut page: Value, text: &str) -> Value {
    let rows = page["page"]["messages"].as_array_mut().unwrap();
    let reply = rows.iter_mut().rev().find(|row| row["role"] == "assistant").unwrap();
    reply["text"] = Value::String(text.to_owned());
    page
}

/// The owner names the replies its evidence proves final (`ended_message_ids`). The recorded leader pages carry no
/// such field, so these two verdict-format tests name the reply as the owner would; see the report.
fn with_ended_reply(mut page: Value) -> Value {
    let reply = page["page"]["messages"].as_array().unwrap().iter().rev().find(|row| row["role"] == "assistant").unwrap()["id"].clone();
    page["page"]["ended_message_ids"] = serde_json::json!([reply]);
    page
}

fn prompt_id(page: &Value) -> String {
    page["page"]["messages"].as_array().unwrap().iter().find(|row| row["role"] == "user").unwrap()["id"].as_str().unwrap().to_owned()
}

#[test]
fn chatgpt_work_chat_rows_reach_the_session_transport_with_their_times() {
    // The tick reads a chat through `translate`; the recorded rows carry `timestamp` (ISO), not `created`.
    let Translation { snapshot, warnings } = session_source::translate("session:work", &work_messages()["page"], &work_status());
    assert!(warnings.is_empty(), "{warnings:?}");
    let roles: Vec<Role> = snapshot.messages.iter().map(|message| message.role.clone()).collect();
    assert_eq!(roles, vec![Role::User, Role::Assistant], "the /autopilot command and its answer are both read");
    assert!(snapshot.messages[0].text.starts_with("/autopilot"));
}

#[test]
fn chatgpt_leader_fenced_json_verdict_is_read() {
    let page = with_ended_reply(with_reply_text(
        leader_messages(),
        "```json\n{\"verdict\":\"done\",\"next_prompt\":null,\"reason\":null}\n```",
    ));
    let expected = receipt(&prompt_id(&page));
    let answer = remote_answer(&leader_status(), &page, None, Some(&expected)).unwrap().expect("answered");
    assert_eq!(parse_verdict(&answer.text), Ok(Verdict::Done));
}

#[test]
fn chatgpt_leader_special_characters_verdict_is_read() {
    let page = with_ended_reply(fixture(include_str!("../../../tests/fixtures/chatgpt-runner/leader_escape_special.session_messages.json")));
    let expected = receipt(&prompt_id(&page));
    let answer = remote_answer(&leader_status(), &page, None, Some(&expected)).unwrap().expect("answered");
    assert_eq!(
        parse_verdict(&answer.text),
        Ok(Verdict::Blocked(r#"Нужно проверить a < b && c > d, строку "x" и путь C:\tmp"#.into()))
    );
}
