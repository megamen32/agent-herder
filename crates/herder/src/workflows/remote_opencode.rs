use serde_json::Value;

pub(super) fn normalize(status: &mut Value, messages: &mut Value, turn: Option<&str>) -> bool {
    let Some(turn) = turn else { return false };
    let Some(items) = messages["page"]["messages"].as_array_mut() else {
        return false;
    };
    let Some(user_index) = items.iter().position(|item| item["role"] == "user") else {
        return false;
    };
    if items[user_index]["id"] == turn
        && items
            .first()
            .is_some_and(|item| item["role"] == "assistant")
        && items
            .first()
            .and_then(|item| item["created"].as_f64())
            .zip(items[user_index]["created"].as_f64())
            .is_some_and(|(answer, prompt)| answer > prompt)
    {
        let finished = items
            .first()
            .is_some_and(|item| item["phase"] == "stop" && !item["completed"].is_null());
        items.truncate(user_index + 1);
        items.reverse();
        if status["status"] == "idle" && finished {
            status["event"] = Value::String("completed".into());
        }
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
    fn descending_page_only_normalizes_the_latest_turn() {
        let mut status = json!({"status":"idle"});
        let mut messages = json!({"page":{"messages":[
            {"role":"assistant","id":"answer2","phase":"stop","created":140,"completed":141},
            {"role":"user","id":"prompt2","created":130},
            {"role":"assistant","id":"answer1","created":120},
            {"role":"user","id":"prompt1","created":100}
        ]}});
        let original = messages.clone();
        normalize(&mut status, &mut messages, Some("prompt1"));
        assert_eq!(messages, original);
        assert!(status.get("event").is_none());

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
    fn unknown_turn_is_not_reordered_or_completed() {
        let mut status = json!({"status":"idle", "complete":true});
        let mut messages = json!({"page":{"messages":[{"role":"assistant","created":120},{"role":"user","id":"other","created":100}]}});
        let original = messages.clone();
        normalize(&mut status, &mut messages, Some("prompt"));
        assert_eq!(messages, original);
        assert!(status.get("event").is_none());
    }

    #[test]
    fn newer_user_turn_is_not_mistaken_for_the_requested_turn() {
        let mut status = json!({"status":"idle"});
        let mut messages = json!({"page":{"messages":[
            {"role":"assistant","phase":"stop","created":120,"completed":123},
            {"role":"user","id":"newer","created":110}, {"role":"user","id":"prompt","created":100}
        ]}});
        let original = messages.clone();
        normalize(&mut status, &mut messages, Some("prompt"));
        assert_eq!(messages, original);
        assert!(status.get("event").is_none());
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
}
