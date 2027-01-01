//! The paged chat history the web UI reads, for local and neighbouring sessions:
//! pure functions that cut a native page into the newest-first pages the UI loads
//! ("latest" order) and shape each message as an event.
use serde_json::{Value, json};

/// Cursor prefix: the number of newest messages already returned.
const TAIL: &str = "tail:";
const MAX_LIMIT: usize = 100;

/// How many newest messages the previous pages already returned.
pub fn parse_cursor(cursor: Option<&str>) -> Result<usize, &'static str> {
    match cursor {
        None => Ok(0),
        Some(raw) => raw
            .strip_prefix(TAIL)
            .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|n| n.parse().ok())
            .ok_or("Invalid history cursor"),
    }
}

pub fn parse_limit(raw: Option<&str>) -> Result<usize, &'static str> {
    match raw {
        None => Ok(MAX_LIMIT),
        Some(s) => s
            .parse::<usize>()
            .ok()
            .filter(|n| (1..=MAX_LIMIT).contains(n) && n.to_string() == s)
            .ok_or("limit must be an integer from 1 to 100"),
    }
}

/// The window of `messages` (oldest first) that ends `offset` messages before
/// the newest one, and the cursor for the next older window, if any remains.
fn tail_window(messages: &[Value], limit: usize, offset: usize) -> (Vec<Value>, Option<String>) {
    let end = messages.len().saturating_sub(offset);
    let start = end.saturating_sub(limit);
    let next = (start > 0).then(|| format!("{TAIL}{}", offset + (end - start)));
    (messages[start..end].to_vec(), next)
}

fn author_kind(role: &str) -> &'static str {
    match role {
        "user" => "human",
        "assistant" => "assistant",
        "tool" => "tool",
        "system" => "system",
        _ => "unknown",
    }
}

/// Why a turn failed, in the words of the chat.
fn failure_text(failure: &Value) -> String {
    let reason = match failure["cause"].as_str() {
        _ if failure["interrupted"] == true => "ход прерван",
        Some("no_answer") => {
            "программа приняла сообщение, но не начала ход. Проверьте, доступна ли ей эта модель"
        }
        Some("auth") => "провайдер не принимает вход или ключ",
        Some("quota_exhausted") => "лимит аккаунта исчерпан",
        Some("model_capacity") => "модель перегружена",
        Some("model_unavailable") => "модель недоступна",
        Some("provider_unreachable") => "провайдер недоступен",
        _ => "провайдер ответил ошибкой",
    };
    let status = failure["httpStatus"].as_u64();
    let status = status.map_or_else(String::new, |code| format!(" (HTTP {code})"));
    format!("⚠️ Ответа нет: {reason}{status}.")
}

/// Hide recognized credentials in web message text and nested tool payloads.
pub fn without_keys(message: &Value) -> Value {
    use herder::application::found_keys::{hide, map_strings};
    map_strings(message, &mut |text| hide(text, &mut |_, _| Some("[ключ скрыт]".to_owned())))
}

/// A message as the UI shows it. A failed turn often has no text of its own,
/// and without the reason the chat would look silent.
pub fn displayed(message: &Value) -> Value {
    let mut display = without_keys(message);
    if let Some(fields) = display.as_object_mut() {
        fields.entry("parts").or_insert_with(|| json!([]));
        let silent = message["text"].as_str().is_none_or(|text| text.trim().is_empty());
        if silent && message["terminal_failure"].is_object() {
            fields.insert("text".into(), json!(failure_text(&message["terminal_failure"])));
        }
    }
    display
}

/// One history event the UI renders through its `displayMessage`.
fn event_for(message: &Value, index: usize) -> Value {
    let display = displayed(message);
    let id = display["id"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| format!("message-{index}"));
    let role = display["role"].as_str().unwrap_or("");
    let mut event = json!({
        "eventId": id,
        "kind": "message",
        "author": {"kind": author_kind(role), "sourceRole": role},
        "text": display["text"].as_str().unwrap_or(""),
        "displayMessage": display,
    });
    if let Some(turn) = display
        .get("turnId")
        .or_else(|| display.get("turn_id"))
        .and_then(Value::as_str)
    {
        event["turnId"] = json!(turn);
    }
    event
}

/// The `source` the UI accepts for an event page of this harness: Codex
/// pages are read as rollouts, every other harness as a native export.
fn history_source(harness: &Value) -> &'static str {
    if harness == "codex" {
        "codex-rollout"
    } else {
        "native-complete-export"
    }
}

/// The route's body: the session, plus one page of history for its exact scope.
pub fn transcript_body(
    session: &Value,
    messages: &[Value],
    native_complete: bool,
    limit: usize,
    offset: usize,
    latest: bool,
) -> Value {
    let (window, next) = tail_window(messages, limit, offset);
    let first = messages.len().saturating_sub(offset + window.len());
    let events: Vec<Value> = window
        .iter()
        .enumerate()
        .map(|(i, m)| event_for(m, first + i))
        .collect();
    let unknown = events
        .iter()
        .filter(|e| e["author"]["kind"] == "unknown")
        .count();
    let mut transcript = json!({
        "scope": {"hostId": session["hostId"], "harness": session["harness"], "nativeSessionId": session["id"]},
        "events": events,
        "totalEvents": messages.len(),
        "unknownRoleCount": unknown,
        "nextCursor": next,
        // The UI requires `complete` to mirror "no older cursor".
        "complete": next.is_none(),
        "nativeComplete": native_complete,
        "source": history_source(&session["harness"]),
    });
    if latest {
        transcript["order"] = json!("latest");
    }
    json!({
        "session": {"id": session["id"], "harness": session["harness"], "status": session["status"], "lastActivity": session["lastActivity"]},
        "transcript": transcript,
        "steerEndpoint": "",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_history_hides_keys_in_both_preview_and_transcript() {
        let key = format!("ghp_{}", "aB3dE6gH9k".repeat(4));
        let message = json!({"id":"m1","role":"user","text":format!("curl with {key} now"),
            "parts":[{"output":{"authorization":format!("Bearer {key}")}}]});
        let display = displayed(&message);
        assert!(!without_keys(&message).to_string().contains(&key));
        assert_eq!(display["text"], "curl with [ключ скрыт] now");
        assert_eq!(display["parts"][0]["output"]["authorization"], "Bearer [ключ скрыт]");
        let page = transcript_body(&json!({}), &[message], true, 1, 0, true);
        assert!(!page.to_string().contains(&key));
        assert_eq!(page["transcript"]["events"][0]["eventId"], "m1");
    }

    fn messages(n: usize) -> Vec<Value> {
        (0..n)
            .map(|i| json!({"id": format!("m{i}"), "role": if i % 2 == 0 {"user"} else {"assistant"}, "text": format!("t{i}")}))
            .collect()
    }

    #[test]
    fn cursor_is_a_count_of_newest_messages_already_shown() {
        assert_eq!(parse_cursor(None), Ok(0));
        assert_eq!(parse_cursor(Some("tail:40")), Ok(40));
        for bad in [
            "",
            "tail:",
            "tail:-1",
            "tail:x",
            "40",
            "message-native-v1:abc",
        ] {
            assert!(parse_cursor(Some(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn limit_accepts_only_plain_integers_from_one_to_hundred() {
        assert_eq!(parse_limit(None), Ok(100));
        assert_eq!(parse_limit(Some("50")), Ok(50));
        for bad in ["0", "101", "05", "+5", "x", ""] {
            assert!(parse_limit(Some(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn windows_walk_from_newest_to_oldest_without_overlap() {
        let all = messages(5);
        let cases = [
            (2, 0, vec!["m3", "m4"], Some("tail:2")),
            (2, 2, vec!["m1", "m2"], Some("tail:4")),
            (2, 4, vec!["m0"], None),
            (10, 0, vec!["m0", "m1", "m2", "m3", "m4"], None),
            (2, 9, vec![], None),
        ];
        for (limit, offset, ids, next) in cases {
            let (window, cursor) = tail_window(&all, limit, offset);
            let got: Vec<_> = window.iter().map(|m| m["id"].as_str().unwrap()).collect();
            assert_eq!(got, ids, "limit {limit} offset {offset}");
            assert_eq!(cursor.as_deref(), next, "limit {limit} offset {offset}");
        }
    }

    #[test]
    fn a_failed_turn_without_text_says_why() {
        let shown = |failure: Value, text: &str| {
            let message = json!({"id":"a","role":"assistant","text":text,"terminal_failure":failure});
            let event = event_for(&message, 0);
            assert_eq!(event["text"], event["displayMessage"]["text"]);
            event["text"].as_str().unwrap().to_owned()
        };
        for (failure, expected) in [
            (json!({"cause":"no_answer","httpStatus":null}), "⚠️ Ответа нет: программа приняла сообщение, но не начала ход. Проверьте, доступна ли ей эта модель."),
            (json!({"cause":"auth","httpStatus":401}), "⚠️ Ответа нет: провайдер не принимает вход или ключ (HTTP 401)."),
            (json!({"cause":"new","httpStatus":null}), "⚠️ Ответа нет: провайдер ответил ошибкой."),
            (json!({"cause":"other","httpStatus":null,"interrupted":true}), "⚠️ Ответа нет: ход прерван."),
        ] {
            assert_eq!(shown(failure, ""), expected);
        }
        assert_eq!(shown(json!({"cause":"auth"}), "partial"), "partial");
        assert_eq!(event_for(&json!({"id":"a","text":""}), 0)["text"], "", "no failure, no words");
    }

    #[test]
    fn events_carry_the_message_as_display_message() {
        let event = event_for(
            &json!({"id":"a","role":"assistant","text":"hi","turnId":"t1"}),
            0,
        );
        assert_eq!(event["eventId"], "a");
        assert_eq!(
            event["author"],
            json!({"kind":"assistant","sourceRole":"assistant"})
        );
        assert_eq!(event["displayMessage"]["parts"], json!([]));
        assert_eq!(event["turnId"], "t1");
        let anonymous = event_for(&json!({"role":"narrator"}), 7);
        assert_eq!(anonymous["eventId"], "message-7");
        assert_eq!(anonymous["author"]["kind"], "unknown");
        assert!(anonymous.get("turnId").is_none());
    }

    #[test]
    fn body_matches_the_scope_the_ui_verifies() {
        let session =
            json!({"id":"ses_1","harness":"opencode","hostId":"h1","status":"idle","title":"x"});
        let body = transcript_body(&session, &messages(3), true, 2, 0, true);
        assert_eq!(body["session"]["id"], "ses_1");
        assert_eq!(body["session"]["harness"], "opencode");
        let page = &body["transcript"];
        assert_eq!(
            page["scope"],
            json!({"hostId":"h1","harness":"opencode","nativeSessionId":"ses_1"})
        );
        assert_eq!(page["order"], "latest");
        assert_eq!(page["nextCursor"], "tail:2");
        assert_eq!(page["complete"], false);
        assert_eq!(page["events"][0]["eventId"], "m1");
        let last = transcript_body(&session, &messages(3), true, 2, 2, false);
        assert_eq!(last["transcript"]["complete"], true);
        assert!(last["transcript"].get("order").is_none());
        assert_eq!(last["transcript"]["events"][0]["eventId"], "m0");
        let partial = transcript_body(&session, &messages(1), false, 2, 0, true);
        assert_eq!(partial["transcript"]["complete"], true);
        assert_eq!(partial["transcript"]["nativeComplete"], false);
    }

    #[test]
    fn source_names_the_page_kind_the_ui_reads_per_harness() {
        assert_eq!(history_source(&json!("codex")), "codex-rollout");
        for harness in ["opencode", "claude", "zcode", "chatgpt"] {
            assert_eq!(history_source(&json!(harness)), "native-complete-export");
        }
    }

    /// The pages the UI's history validator receives, kept as committed
    /// fixtures that `tests/herder-http-transcript-contract.test.ts` feeds to
    /// the real `fetchIntegratorTranscriptPage`.
    fn contract_pages() -> Vec<(&'static str, Value)> {
        let opencode = json!({"id":"ses_1","harness":"opencode","hostId":"h1","status":"idle","lastActivity":null});
        let codex = json!({"id":"thr_1","harness":"codex","hostId":"h1","status":"idle","lastActivity":null});
        vec![
            (
                "opencode-latest-first",
                transcript_body(&opencode, &messages(3), false, 2, 0, true),
            ),
            (
                "opencode-latest-last-partial-native",
                transcript_body(&opencode, &messages(3), false, 2, 2, true),
            ),
            (
                "opencode-latest-empty",
                transcript_body(&opencode, &[], false, 100, 0, true),
            ),
            (
                "codex-latest-first",
                transcript_body(&codex, &messages(3), true, 2, 0, true),
            ),
        ]
    }

    #[test]
    fn contract_fixtures_match_what_the_route_returns() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/herder-http-transcript");
        for (name, body) in contract_pages() {
            let path = dir.join(format!("{name}.json"));
            let text = serde_json::to_string_pretty(&body).unwrap() + "\n";
            if std::env::var_os("HERDER_WRITE_FIXTURES").is_some() {
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(&path, &text).unwrap();
            }
            let committed = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            assert_eq!(
                committed, text,
                "{name}: rerun with HERDER_WRITE_FIXTURES=1"
            );
        }
    }
}
