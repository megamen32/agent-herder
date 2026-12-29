use rmcp::model::{CallToolResult, ContentBlock};
use serde_json::{json, Value};

const EXCERPT_LIMIT: usize = 400;
const HIT_FIELDS: [&str; 7] = [
    "session_ref",
    "title",
    "harness",
    "time",
    "role",
    "score",
    "excerpt",
];

/// Keep the public MCP answer compact; panel callers still receive the full internal result.
pub(super) fn compact_transcript_search_answer(result: &mut CallToolResult) {
    let Some(answer) = result.structured_content.as_mut() else {
        return;
    };
    let original = answer.to_string();
    compact_answer(answer);
    let compacted = answer.to_string();
    for content in &mut result.content {
        if let ContentBlock::Text(text) = content
            && text.text == original
        {
            text.text = compacted.clone();
        }
    }
}

fn compact_answer(answer: &mut Value) {
    let Some(rows) = answer.get("results").and_then(Value::as_array).cloned() else {
        return;
    };
    let hits = rows
        .iter()
        .map(|row| {
            let mut hit = serde_json::Map::new();
            for field in HIT_FIELDS {
                if let Some(value) = row.get(field).cloned() {
                    hit.insert(
                        field.into(),
                        if field == "excerpt" {
                            truncate_excerpt(value)
                        } else {
                            value
                        },
                    );
                }
            }
            Value::Object(hit)
        })
        .collect::<Vec<_>>();
    answer["hits"] = Value::Array(hits);
    answer["sources"] = answer
        .get("sources")
        .and_then(Value::as_array)
        .map(|sources| {
            sources
                .iter()
                .filter(|source| source.get("result").is_none())
                .map(|source| {
                    json!({
                        "instance_ref": source["instance_ref"],
                        "reason": source_reason(source),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    if let Some(object) = answer.as_object_mut() {
        object.remove("results");
    }
}

fn truncate_excerpt(value: Value) -> Value {
    let Some(text) = value.as_str() else {
        return value;
    };
    Value::String(text.chars().take(EXCERPT_LIMIT).collect())
}

fn source_reason(source: &Value) -> String {
    source["error"]["message"]
        .as_str()
        .or_else(|| source["error"]["reason"].as_str())
        .or_else(|| source["error"]["code"].as_str())
        .unwrap_or("source did not answer")
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::compact_transcript_search_answer;
    use rmcp::model::CallToolResult;
    use serde_json::json;

    #[test]
    fn five_large_hits_are_compact_and_not_duplicated() {
        let rows = (0..5)
            .map(|index| {
                json!({
                    "session_ref": format!("session-{index}"),
                    "title": "title",
                    "harness": "codex",
                    "time": "2026-12-29T23:38:00+03:00",
                    "role": "user",
                    "score": 0.9,
                    "excerpt": "x".repeat(4096),
                    "text": "x".repeat(4096),
                })
            })
            .collect::<Vec<_>>();
        let mut answer = json!({
            "results": rows,
            "hits": [],
            "sources": [
                {"instance_ref":"healthy", "result":{"results":rows}},
                {"instance_ref":"failed", "error":{"code":"timeout"}},
            ],
        });

        let mut result = CallToolResult::structured(answer);
        compact_transcript_search_answer(&mut result);

        let answer = result.structured_content.as_ref().unwrap();
        let encoded = serde_json::to_string(answer).unwrap();
        assert!(encoded.len() < 6_000, "{} bytes", encoded.len());
        assert!(answer.get("results").is_none());
        assert_eq!(answer["hits"].as_array().unwrap().len(), 5);
        for index in 0..5 {
            assert_eq!(encoded.matches(&format!("session-{index}")).count(), 1);
            assert_eq!(
                answer["hits"][index]["excerpt"]
                    .as_str()
                    .unwrap()
                    .chars()
                    .count(),
                400
            );
        }
        assert_eq!(
            answer["sources"],
            json!([{"instance_ref":"failed","reason":"timeout"}])
        );
        assert_eq!(result.content[0].as_text().unwrap().text, encoded);
    }
}
