use serde_json::Value;

fn owns_claim(metadata: &Value, key: &str, question: &Value) -> bool {
    !question.is_null()
        && metadata["leader"]["inflight"]["key"] == key
        && metadata["leader"]["inflight"]["id"] == *question
}

pub(super) fn release(metadata: &mut Option<Value>, key: &str, question: &Value) {
    if let Some(metadata) = metadata
        && owns_claim(metadata, key, question)
    {
        metadata["leader"]["inflight"] = Value::Null;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn claim_matches_only_the_original_question() {
        let metadata = json!({"leader": {"inflight": {"key": "child", "id": "q2"}}});
        for (key, question, expected) in [
            ("child", json!("q2"), true),
            ("other", json!("q2"), false),
            ("child", json!("q1"), false),
            ("child", Value::Null, false),
        ] {
            assert_eq!(owns_claim(&metadata, key, &question), expected);
        }
    }
}
