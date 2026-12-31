use serde_json::Value;

const WARNING: &str = "OpenCode не поддерживает завершение фоновых команд с запретом пробуждения от уже поставленного в очередь результата. Herder не останавливал эти команды.";

pub(super) fn annotate(dispatch: &Value, mut answer: Value) -> Value {
    // Limit this to structured answers for identified hand-out items, not ordinary
    // workflow asks or interactive OpenCode chats.
    if dispatch["harness"] == "opencode"
        && dispatch["hand_out_item"].is_array()
        && dispatch["schema"].is_object()
        && matches!(answer["outcome"].as_str(), Some("done" | "waits"))
        && let Some(result) = answer["result"].as_str()
    {
        answer["result"] = Value::String(format!("{result}\n\n{WARNING}"));
    }
    answer
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_a_closing_opencode_hand_out_answer_carries_the_warning() {
        for (harness, item, schema, outcome, warn) in [
            ("opencode", json!(["repo", "fix"]), json!({}), "waits", true),
            ("opencode", json!(["repo", "fix"]), json!({}), "done", true),
            ("opencode", json!(["repo", "fix"]), json!({}), "not_done", false),
            ("opencode", json!(["repo", "fix"]), Value::Null, "done", false),
            ("opencode", Value::Null, json!({}), "waits", false),
            ("codex", json!(["repo", "fix"]), json!({}), "waits", false),
        ] {
            let dispatch = json!({
                "harness": harness,
                "hand_out_item": item,
                "schema": schema,
            });
            let answer = json!({
                "outcome": outcome,
                "result": "worker result",
                "checked": "nothing",
                "pr": "https://github.com/example/repo/pull/1",
            });
            let mut expected = answer.clone();
            if warn {
                expected["result"] = json!(format!("worker result\n\n{WARNING}"));
            }
            assert_eq!(annotate(&dispatch, answer), expected);
        }
    }
}
