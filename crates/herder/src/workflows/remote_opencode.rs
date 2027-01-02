use serde_json::Value;

/// A serialized OpenCode row ends its turn when it stopped, or when it completed with a provider error.
fn finished_row(row: &Value) -> bool {
    row["role"] == "assistant"
        && ((row["phase"] == "stop" && row["partial"] != true)
            || (!row["completed"].is_null() && !row["terminal_failure"].is_null()))
}

/// Native stop evidence belongs to the observed prompt, not just the latest
/// idle turn. Owner projections carry the same parent link under another name.
pub(super) fn observed_stop(state: &str, row: &Value, prompt: &str) -> bool {
    matches!(state, "idle" | "completed" | "finished")
        && row["role"] == "assistant"
        && row["phase"] == "stop"
        && row["partial"] != true
        && row["endTurn"] != false
        && row.get("completionStatus").is_none_or(|status| status == "finished_successfully")
        && ["parent_id", "nativeParentMessageId"].iter()
            .all(|field| row[*field].is_null() || row[*field] == prompt)
        && (row["parent_id"] == prompt && row["completed"].as_f64().zip(row["created"].as_f64())
            .is_some_and(|(end, start)| end >= start)
            || row["nativeParentMessageId"] == prompt)
}

pub(super) fn normalize(status: &mut Value, messages: &mut Value, turn: Option<&str>) -> bool {
    let Some(turn) = turn else { return false };
    if messages["page"]["ended_message_ids"].is_array() || status["cacheMiss"] == "no_mounted_tab" {
        return false;
    }
    let Some(items) = messages["page"]["messages"].as_array_mut() else {
        return false;
    };
    // Browser replies carry their own end evidence and keep separate user windows.
    if status["turn_at_ms"].is_u64() || status["turn"].is_string()
        || items.iter().any(|row| row.get("endTurn").is_some())
        || !items.iter().any(|row| row["role"] == "assistant" && row["created"].is_number()
            && (row.get("completed").is_some() || row.get("partial").is_some()))
    {
        return false;
    }
    let prompt = super::opencode_prompt_id(turn);
    let Some(index) = items.iter().position(|row| row["role"] == "user" && row["id"] == prompt) else {
        // A stale OpenCode page cannot answer this ask.
        items.clear();
        return true;
    };
    if items.first().and_then(|r| r["created"].as_f64()) > items.last().and_then(|r| r["created"].as_f64()) {
        items.truncate(index + 1);
        items.reverse();
    } else {
        items.drain(..index);
    }
    let len = super::opencode_turn_len(items.iter().skip(1).map(|row| (
        row["role"] == "user", finished_row(row),
    )));
    items.truncate(1 + len);
    if status["status"] == "idle" && items.iter().rev().find(|r| r["role"] == "assistant")
        .is_some_and(|row| row["phase"] == "stop" && !row["completed"].is_null())
    {
        status["event"] = Value::String("completed".into());
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn observed_open_code_stop_uses_native_parent_and_completion() {
        let prompt = "msg_prompt";
        let native = json!({"role":"assistant","phase":"stop","partial":false,
            "created":10.0,"completed":11.0,"parent_id":prompt});
        let projected = json!({"role":"assistant","phase":"stop","nativeParentMessageId":prompt});
        for row in [native.clone(), projected] {
            assert!(observed_stop("idle", &row, prompt));
            assert!(!observed_stop("running", &row, prompt));
            assert!(!observed_stop("idle", &row, "different"));
            let mut partial = row;
            partial["partial"] = json!(true);
            assert!(!observed_stop("idle", &partial, prompt));
        }
        let mut unfinished = native.clone();
        unfinished["completed"] = Value::Null;
        assert!(!observed_stop("idle", &unfinished, prompt));
        let mut contradictory = native;
        contradictory["nativeParentMessageId"] = json!("different");
        assert!(!observed_stop("idle", &contradictory, prompt));
    }

    #[test]
    fn mail_during_ask_keeps_the_json_answer() {
        let status = json!({"status":"idle","complete":true,"finishedAt":"1798255877420"});
        let mut rows: Vec<Value> = serde_json::from_str(include_str!(
            "../../tests/fixtures/opencode-runner/mail_during_ask.json"
        )).unwrap();
        let prompt = "msg_2b04b76ff001aukYKCLvsUAXLs";
        let receipt = format!(r#"ahap-receipt:v1:{{"kind":"message","native_id":"{prompt}"}}"#);
        for turn in [prompt, receipt.as_str()] {
            for _ in 0..2 {
                rows.reverse();
                let page = json!({"page":{"messages":rows}});
                let answer = super::super::remote_answer(&status, &page, None, Some(turn))
                    .unwrap().unwrap();
                assert_eq!(answer.message_id, "msg_2b0671d21001Lzh7eh5ucEoqAu");
                assert_eq!(answer.text, r#"{"outcome":"done"}"#);
            }
        }
    }

    #[test]
    fn descending_page_keeps_mail_before_stop() {
        let mut status = json!({"status":"idle"});
        let mut messages = json!({"page":{"messages":[
            {"role":"assistant","id":"answer2","phase":"stop","created":140,"completed":141},
            {"role":"user","id":"prompt2","created":130},
            {"role":"assistant","id":"answer1","created":120},
            {"role":"user","id":"prompt1","created":100}
        ]}});
        let mut first = messages.clone();
        normalize(&mut status, &mut first, Some("prompt1"));
        assert_eq!(first["page"]["messages"][3]["id"], "answer2");

        normalize(&mut status, &mut messages, Some("prompt2"));
        assert_eq!(
            messages["page"]["messages"],
            json!([
                {"role":"user","id":"prompt2","created":130},
                {"role":"assistant","id":"answer2","phase":"stop","created":140,"completed":141}
            ])
        );
        assert_eq!(status["event"], "completed");
    }

    #[test]
    fn empty_completed_message_does_not_reuse_earlier_answer() {
        let status = json!({"status":"idle"});
        let messages = json!({"page":{"messages":[
            {"role":"assistant","id":"final","phase":"stop","created":140,"completed":141,"text":""},
            {"role":"assistant","id":"earlier","created":130,"text":"stale"},
            {"role":"user","id":"prompt","created":100}
        ]}});
        let answer = super::super::remote_answer(&status, &messages, None, Some("prompt"))
            .unwrap().unwrap();
        assert_eq!(answer.message_id, "final");
        assert_eq!(answer.text, "");
    }

    #[test]
    fn completed_descending_opencode_turn_becomes_an_answer() {
        let status = json!({"status":"idle", "complete":true});
        let messages = json!({"page":{"complete":false,"messages":[
            {"id":"answer","role":"assistant","partial":false,"phase":"stop","created":120,"completed":123,"text":"{\"prs\":[]}"},
            {"id":"prompt","role":"user","created":100,"text":"list"}
        ]}});
        let answer = super::super::remote_answer(&status, &messages, None, Some("prompt"))
            .unwrap()
            .unwrap();
        assert_eq!(answer.text, "{\"prs\":[]}");
    }

    #[test]
    fn unknown_turn_cannot_use_a_stale_answer() {
        let mut status = json!({"status":"idle", "complete":true});
        let mut messages = json!({"page":{"messages":[{"role":"assistant","created":120,"completed":123,"partial":false},{"role":"user","id":"other","created":100}]}});
        normalize(&mut status, &mut messages, Some("prompt"));
        assert_eq!(messages["page"]["messages"], json!([]));
        assert!(status.get("event").is_none());
    }

    #[test]
    fn newer_user_after_stop_is_a_separate_turn() {
        let status = json!({"status":"idle"});
        let messages = json!({"page":{"messages":[
            {"role":"assistant","phase":"stop","created":120,"completed":123},
            {"role":"user","id":"newer","created":110},
            {"role":"assistant","id":"first","phase":"stop","created":105,"completed":106},
            {"role":"user","id":"prompt","created":100}
        ]}});
        let answer = super::super::remote_answer(&status, &messages, None, Some("prompt"))
            .unwrap().unwrap();
        assert_eq!(answer.message_id, "first");
    }

    #[test]
    fn mail_without_a_stop_waits_even_with_idle_status() {
        let status = json!({"status":"idle","complete":true,"finishedAt":"140"});
        let messages = json!({"page":{"messages":[
            {"role":"user","id":"prompt","created":100},
            {"role":"user","id":"mail","created":110},
            {"role":"assistant","id":"tool","created":120,"completed":140,"text":"working"}
        ]}});
        assert_eq!(super::super::remote_answer(&status, &messages, None, Some("prompt")), Ok(None));
    }

    #[test]
    fn running_or_unfinished_turn_is_not_accepted() {
        let mut status = json!({"status":"running"});
        let mut messages = json!({"page":{"messages":[
            {"role":"assistant","id":"answer","created":120,"phase":"stop","completed":123,"text":"done"},
            {"role":"user","id":"prompt","created":100}
        ]}});
        assert_eq!(
            super::super::remote_answer(&status, &messages, None, Some("prompt")),
            Ok(None)
        );
        status["status"] = json!("idle");
        messages["page"]["messages"][0]["completed"] = Value::Null;
        assert_eq!(
            super::super::remote_answer(&status, &messages, None, Some("prompt")),
            Ok(None)
        );
    }

    /// The prompt gets a row that ended with a provider error, then a letter and a good answer: the ask ends with the
    /// error, not with the answer of the letter.
    #[test]
    fn an_errored_row_ends_the_ask_before_the_later_good_answer() {
        let status = json!({"status":"idle","complete":true,"finishedAt":"170"});
        let messages = json!({"page":{"messages":[
            {"role":"user","id":"prompt","created":100},
            {"role":"assistant","id":"errored","created":120,"completed":130,
             "terminal_failure":{"cause":"other","httpStatus":503}},
            {"role":"user","id":"letter","created":140},
            {"role":"assistant","id":"good","phase":"stop","created":160,"completed":170,"text":"PONG"}
        ]}});
        let error = super::super::remote_answer(&status, &messages, None, Some("prompt"))
            .unwrap_err();
        assert!(error.contains("503"), "{error}");
        assert!(!error.contains("PONG"), "{error}");
    }
}
