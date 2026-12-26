//! The seam between the runner and the core, end to end for the read path of a session's messages (the ask without a
//! tab): the page shows the answer cut (786 characters, no end of the turn), the page script's stream carried it whole
//! (898); `read_conversation` (a display read) returns the whole text with the end of the turn. A fake bezbrowser answers
//! the CDP evaluations of the page and the ring of script events; everything else is the real code.
use super::{ChatGptReader, Role};
use crate::{adapters::{browser::page::PageConnection, cdp::CdpTargetIdentity}, application::{browser_chat_parent::BrowserMcp, completion::ParentSinkError}};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

const CHAT: &str = "6b2b8c27-fab0-83e8-84e9-782dd4d8bd0c";

struct Page {
    scope: String,
    events: Vec<Value>,
    calls: Mutex<Vec<String>>,
}

/// A page whose data stopped at the first turn while it draws the second; loaded again, its data have both.
struct OldCopy { scope: String, calm: bool, loads: Mutex<usize> }

impl BrowserMcp for OldCopy {
    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        crate::adapters::browser::schema_check::assert_valid(tool, &args);
        let mut loads = self.loads.lock().unwrap();
        Ok(match tool {
            "browser_tab_claim" => json!({"lease": {"leaseId": "lease-1"}, "sessionId": "session"}),
            // The request of the page failed: its script knows no answer, only an uncertain end.
            "browser_script_events" => json!({"events": [event("conversation", 6_000, json!({"conversationId": CHAT, "startedAt": 6_000})),
                event("done", 6_001, json!({"conversationId": CHAT, "reason": "aborted", "uncertain": true}))], "next": 2}),
            "browser_cdp" => {
                let expression = args["params"]["expression"].as_str().unwrap_or_default();
                let row = |id: &str, role: &str| json!({"id": id, "role": role, "text": id, "attachments": [], "create_time": 1.0, "model": null,
                    "completionStatus": "finished_successfully", "endTurn": role == "assistant"});
                let rows = [row("u1", "user"), row("a1", "assistant"), row("u2", "user"), row("a2", "assistant")];
                let value = if expression.contains("herder.chatgpt.read") {
                    json!({"origin": "https://chatgpt.com", "scope": self.scope, "value": {"id": CHAT, "omitted": false, "contiguous_tail_start": null,
                        "messages": if *loads == 0 { &rows[..2] } else { &rows[..] },
                        "page_nodes": [{"accepted": "u1", "text": "u1"}, {"response": "a1"}, {"accepted": "u2", "text": "u2"}, {"response": "a2"}]}})
                } else if expression.contains("location.reload") {
                    *loads += 1;
                    json!(true)
                } else if expression.contains("data-final-response") {
                    json!(self.calm)
                } else {
                    json!(true)
                };
                json!({"result": {"value": value}})
            }
            _ => Value::Null,
        })
    }
}

/// Live 24.12: the sweep of the autopilot reads the page's data, and they never get a turn whose request failed.
#[tokio::test(start_paused = true)]
async fn the_sweep_loads_a_page_whose_data_lack_the_turn_it_draws_unless_somebody_is_busy_in_it() {
    for (calm, expected, loads) in [(false, vec!["u1", "a1"], 0), (true, vec!["u1", "a1", "u2", "a2"], 1)] {
        let page = Arc::new(OldCopy { scope: "a".repeat(64), calm, loads: Mutex::new(0) });
        let identity = CdpTargetIdentity { node_id: "n".into(), instance_id: "i".into(), browser_context_id: String::new(), target_id: String::new() };
        let connection = PageConnection::claim_bezbrowser(page.clone(), "browser".into(), identity, Some("bezbrowser-tab-6"), "https://chatgpt.com", None, None).await.unwrap();
        let mut reader = ChatGptReader::from_connection(connection, &page.scope, false);
        let read = reader.current_snapshot(CHAT).await.unwrap();
        assert_eq!(read.messages.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(), expected, "calm={calm}");
        assert_eq!(*page.loads.lock().unwrap(), loads, "calm={calm}");
    }
}

/// A page whose last turn has one message and no final one; `calm`: no stop button, no open stream, an empty box.
struct Unfinished { scope: String, calm: bool, last: Value }

impl BrowserMcp for Unfinished {
    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        crate::adapters::browser::schema_check::assert_valid(tool, &args);
        Ok(match tool {
            "browser_tab_claim" => json!({"lease": {"leaseId": "lease-1"}, "sessionId": "session"}),
            "browser_script_events" => json!({"events": [], "next": 0}),
            "browser_cdp" => {
                let expression = args["params"]["expression"].as_str().unwrap_or_default();
                let value = if expression.contains("herder.chatgpt.read") {
                    json!({"origin": "https://chatgpt.com", "scope": self.scope, "value": {"id": CHAT, "omitted": false, "contiguous_tail_start": null,
                        "messages": [{"id": "u1", "role": "user", "text": "go on", "attachments": [], "create_time": 1.0, "model": null}, self.last]}})
                } else if expression.contains("data-final-response") {
                    // A prompt without its final answer: the page is never "every prompt answered".
                    json!(false)
                } else if expression.contains("reloadPageClear") {
                    json!(self.calm)
                } else {
                    json!(true)
                };
                json!({"result": {"value": value}})
            }
            _ => Value::Null,
        })
    }
}

/// Live 26.12 10:19, chat 6b2f55f2: the answer broke off after one sentence and the page showed no stop button. Its data look
/// like those of a turn that still runs; only the page tells them apart.
#[tokio::test(start_paused = true)]
async fn the_sweep_names_a_turn_without_a_final_answer_that_the_page_does_not_work_on() {
    let row = |change: Value| {
        let mut row = json!({"id": "a1", "role": "assistant", "text": "one sentence", "attachments": [], "create_time": 2.0, "model": null});
        for (key, value) in change.as_object().unwrap() { row[key] = value.clone(); }
        row
    };
    for (name, calm, last, broke_off) in [
        ("it broke off", true, row(json!({})), true),
        ("a note between two calls", true, row(json!({"completionStatus": "finished_successfully", "endTurn": false})), true),
        ("no answer at all", true, row(json!({"role": "user"})), true),
        ("the page works on it", false, row(json!({})), false),
        ("it is finished", true, row(json!({"completionStatus": "finished_successfully", "endTurn": true})), false),
    ] {
        let page = Arc::new(Unfinished { scope: "b".repeat(64), calm, last });
        let identity = CdpTargetIdentity { node_id: "n".into(), instance_id: "i".into(), browser_context_id: String::new(), target_id: String::new() };
        let connection = PageConnection::claim_bezbrowser(page.clone(), "browser".into(), identity, Some("bezbrowser-tab-6"), "https://chatgpt.com", None, None).await.unwrap();
        let mut reader = ChatGptReader::from_connection(connection, &page.scope, false);
        let read = reader.current_snapshot(CHAT).await.unwrap();
        assert_eq!(read.messages.last().unwrap().completion_status.as_deref() == Some(super::BROKE_OFF), broke_off, "{name}");
    }
}

impl BrowserMcp for Page {
    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        crate::adapters::browser::schema_check::assert_valid(tool, &args);
        self.calls.lock().unwrap().push(tool.to_owned());
        Ok(match tool {
            "browser_tab_claim" => json!({"lease": {"leaseId": "lease-1"}, "sessionId": "session"}),
            "browser_script_events" => json!({"events": self.events, "next": self.events.len()}),
            "browser_cdp" => {
                let expression = args["params"]["expression"].as_str().unwrap_or_default();
                let value = if expression.contains("herder.chatgpt.read") {
                    json!({"origin": "https://chatgpt.com", "scope": self.scope, "value": {
                        "id": CHAT, "omitted": false, "contiguous_tail_start": null,
                        "messages": [
                            {"id": "u2", "role": "user", "text": "second prompt", "attachments": [], "create_time": 1.0, "model": null},
                            {"id": "a2", "role": "assistant", "text": "x".repeat(786), "attachments": [], "create_time": 2.0, "model": null},
                        ]}})
                } else if expression.contains("timeOrigin") {
                    json!(1_000)
                } else {
                    json!(true)
                };
                json!({"result": {"value": value}})
            }
            _ => Value::Null,
        })
    }
}

async fn reader(page: Arc<Page>) -> ChatGptReader {
    let identity = CdpTargetIdentity { node_id: "n".into(), instance_id: "i".into(), browser_context_id: String::new(), target_id: String::new() };
    let connection = PageConnection::claim_bezbrowser(page.clone(), "browser".into(), identity, Some("bezbrowser-tab-5"), "https://chatgpt.com", None, None).await.unwrap();
    ChatGptReader::from_connection(connection, &page.scope, false)
}

fn event(name: &str, ts: u64, data: Value) -> Value {
    json!({"name": name, "ts": ts, "data": data})
}

#[tokio::test]
async fn a_display_read_returns_the_whole_answer_of_the_stream_where_the_page_shows_a_part() {
    let scope = "a".repeat(64);
    let whole = "y".repeat(898);
    let events = vec![
        event("ready", 5_000, json!({"href": "https://chatgpt.com/"})),
        event("conversation", 6_000, json!({"conversationId": CHAT, "startedAt": 6_000})),
        event("prompt", 6_001, json!({"conversationId": CHAT, "messageId": "u2", "part": 1, "parts": 1, "text": "second prompt"})),
        event("answer", 9_000, json!({"conversationId": CHAT, "messageId": "a2", "part": 1, "parts": 1, "text": whole, "complete": true})),
        event("done", 9_100, json!({"conversationId": CHAT, "reason": "turn_complete", "currentMessageId": "a2"})),
    ];
    let page = Arc::new(Page { scope: scope.clone(), events, calls: Mutex::new(vec![]) });
    let mut reader = reader(page.clone()).await;
    let rows = reader.read_conversation(CHAT).await.unwrap();
    let answer = rows.iter().find(|row| row.id == "a2" && row.role == Role::Assistant).expect("the answer row");
    assert_eq!((answer.text.len(), answer.end_turn, answer.completion_status.as_deref()), (898, Some(true), Some("finished_successfully")));
    assert_eq!(rows.iter().filter(|row| row.id == "a2").count(), 1, "one row, not a second copy");
    assert_eq!(rows.iter().find(|row| row.id == "u2").map(|row| row.text.as_str()), Some("second prompt"));
}

#[tokio::test]
async fn a_turn_the_stream_did_not_finish_leaves_the_page_rows_as_they_are() {
    let scope = "a".repeat(64);
    let events = vec![
        event("ready", 5_000, json!({"href": "https://chatgpt.com/"})),
        event("conversation", 6_000, json!({"conversationId": CHAT, "startedAt": 6_000})),
        event("answer", 9_000, json!({"conversationId": CHAT, "messageId": "a2", "part": 1, "parts": 1, "text": "y".repeat(898), "complete": false})),
    ];
    let page = Arc::new(Page { scope: scope.clone(), events, calls: Mutex::new(vec![]) });
    let mut reader = reader(page).await;
    let rows = reader.read_conversation(CHAT).await.unwrap();
    let answer = rows.iter().find(|row| row.id == "a2").unwrap();
    assert_eq!((answer.text.len(), answer.end_turn), (786, None), "no end of the turn in the stream: the page's part stays a part");
}
