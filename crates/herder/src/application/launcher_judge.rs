use serde_json::Value;

#[derive(Clone, Copy)]
pub enum Format { OpenAi, Anthropic }

pub fn response_text(format: Format, body: &Value) -> Result<String, &'static str> {
    match format {
        Format::OpenAi => {
            let choice = body["choices"].as_array().and_then(|c| c.first()).ok_or("missing choice")?;
            if choice["finish_reason"] == "length" { return Err("truncated response"); }
            Ok(choice["message"]["content"].as_str().ok_or("missing content")?.to_owned())
        }
        Format::Anthropic => {
            let text = body["content"].as_array().ok_or("missing content")?.iter()
                .filter(|b| b["type"] == "text")
                .filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n");
            if text.is_empty() { Err("missing content") } else { Ok(text) }
        }
    }
}

pub fn parse_json_text(text: &str) -> Result<Value, &'static str> {
    let text = text.trim();
    let text = if let Some(rest) = text.strip_prefix("```") {
        let rest = rest.strip_prefix("json").or_else(|| rest.strip_prefix("JSON")).unwrap_or(rest);
        rest.trim_start().strip_suffix("```").unwrap_or(rest).trim()
    } else { text };
    serde_json::from_str(text).map_err(|_| "invalid JSON")
}

pub fn parse_verdict(format: Format, body: &Value) -> Result<Verdict, &'static str> {
    normalize_verdict(&parse_json_text(&response_text(format, body)?)?)
}

#[derive(Debug, PartialEq)]
pub struct Verdict {
    pub verdict: String,
    pub reason: String,
    pub confidence: f64,
}

pub fn normalize_verdict(value: &Value) -> Result<Verdict, &'static str> {
    let verdict = value["verdict"].as_str().ok_or("invalid verdict")?;
    if !matches!(verdict, "completed" | "unfinished" | "needs_human") {
        return Err("invalid verdict");
    }
    let raw_reason = value["reason"].as_str().ok_or("invalid reason")?;
    let reason = raw_reason.trim();
    if reason.is_empty() || raw_reason.encode_utf16().count() > 1024 {
        return Err("invalid reason");
    }
    let confidence = value["confidence"].as_f64().filter(|v| (0.0..=1.0).contains(v)).ok_or("invalid confidence")?;
    Ok(Verdict { verdict: verdict.into(), reason: reason.into(), confidence })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn verdict_validation() {
        assert_eq!(normalize_verdict(&json!({"verdict":"unfinished","reason":" work ","confidence":0.5})), Ok(Verdict { verdict: "unfinished".into(), reason: "work".into(), confidence: 0.5 }));
        for value in [json!({"verdict":"other","reason":"x","confidence":1}), json!({"verdict":"completed","reason":"","confidence":1}), json!({"verdict":"completed","reason":"x","confidence":2})] {
            assert!(normalize_verdict(&value).is_err());
        }
    }

    #[test]
    fn both_provider_envelopes_normalize_identically() {
        let text = r#"```json
{"verdict":"completed","reason":" done ","confidence":1}
```"#;
        let openai = json!({"choices":[{"finish_reason":"stop","message":{"content":text}}]});
        let anthropic = json!({"content":[{"type":"text","text":text}]});
        assert_eq!(parse_verdict(Format::OpenAi, &openai), parse_verdict(Format::Anthropic, &anthropic));
        assert!(parse_verdict(Format::OpenAi, &json!({"choices":[{"finish_reason":"length","message":{"content":text}}]})).is_err());
        assert!(parse_verdict(Format::Anthropic, &json!({"content":[]})).is_err());
    }

    #[test]
    fn json_text_handles_fences_and_rejects_bad_json() {
        assert_eq!(parse_json_text("```json\n{\"x\":1}\n```"), Ok(json!({"x":1})));
        assert!(parse_json_text("not json").is_err());
    }
}
