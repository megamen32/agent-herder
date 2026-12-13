use serde_json::Value;

pub(super) fn normalize(status: &mut Value, messages: &mut Value, turn: Option<&str>) {
    let Some(turn) = turn else { return };
    let Some(items) = messages["page"]["messages"].as_array_mut() else {
        return;
    };
    if items
        .last()
        .is_some_and(|item| item["role"] == "user" && item["id"] == turn)
        && items
            .first()
            .is_some_and(|item| item["role"] == "assistant")
        && items[..items.len() - 1]
            .iter()
            .all(|item| item["role"] != "user")
        && items
            .first()
            .and_then(|item| item["created"].as_f64())
            .zip(items.last().and_then(|item| item["created"].as_f64()))
            .is_some_and(|(answer, prompt)| answer > prompt)
    {
        let finished = items
            .first()
            .is_some_and(|item| item["phase"] == "stop" && !item["completed"].is_null());
        items.reverse();
        if status["status"] == "idle" && finished {
            status["event"] = Value::String("completed".into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
