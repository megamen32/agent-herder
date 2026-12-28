//! Digest of native JSONL. Line numbers refer to original bytes, including skipped records.
use serde_json::{Value, json};
use std::collections::BTreeSet;

#[derive(Default)]
pub(super) struct Records {
    rows: Vec<(usize, usize, String, String)>,
    activity: Option<i64>,
    failure: Option<Value>,
    provider: Option<String>,
    model: Option<String>,
    event: Option<&'static str>,
    finished: Option<i64>,
    boundary: bool,
    malformed: usize,
    tools: usize,
    errors: usize,
}
fn content(value: &Value) -> String {
    if let Some(text) = value.as_str() {
        return text.into();
    }
    if let Some(parts) = value.as_array() {
        return parts
            .iter()
            .filter_map(|p| p["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n");
    }
    String::new()
}
impl Records {
    fn add(&mut self, line: usize, end: usize, row: &Value) {
        if let Some(messages) = row["messages"]
            .as_array()
            .or_else(|| row["data"].as_array())
        {
            for message in messages {
                self.add(line, end, message)
            }
            return;
        }
        let payload = row.get("payload").unwrap_or(row);
        if row["type"] == "session_meta" {
            self.provider = payload["model_provider"].as_str().map(str::to_owned);
        }
        if row["type"] == "turn_context" {
            self.model = payload["model"].as_str().map(str::to_owned);
        }
        let kind = payload["type"].as_str().unwrap_or("");
        let completed = payload["time"]["completed"].as_f64().map(|t| t as i64);
        let stamp = row["timestamp"]
            .as_str()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|t| t.timestamp_millis())
            .or(completed)
            .or_else(|| payload["time"]["created"].as_f64().map(|t| t as i64));
        self.activity = self.activity.max(stamp);
        let event = match kind {
            "task_complete" | "turn_completed" if !payload["error"].is_null() => Some("failed"),
            "task_started" | "turn_started" | "user_message" => Some("running"),
            "user" => Some("running"),
            "assistant" if !payload["error"].is_null() => Some("failed"),
            "assistant" if completed.is_some() && payload["finish"] == "stop" => Some("completed"),
            "message" if payload["role"] == "user" => Some("running"),
            "task_complete" | "turn_completed" => Some("completed"),
            "turn_aborted" => Some("stopped"),
            "task_failed" | "turn_failed" => Some("failed"),
            _ => None,
        };
        if let Some(event) = event {
            self.event = Some(event);
            self.boundary = true;
            self.failure = (event == "failed").then(|| {
                herder::application::provider_failure::describe(
                    payload
                        .get("error")
                        .filter(|v| !v.is_null())
                        .unwrap_or(payload),
                )
            });
            self.finished = if event == "running" { None } else { stamp };
        }
        // Codex event_msg user_message/agent_message mirror response_item messages.
        if matches!(kind, "function_call" | "custom_tool_call" | "tool_use") {
            self.tools += 1;
        }
        if kind == "error"
            || payload["is_error"] == true
            || payload.get("error").is_some_and(|e| !e.is_null())
        {
            self.errors += 1;
        }
        let role = payload["role"]
            .as_str()
            .or_else(|| payload["info"]["role"].as_str())
            .unwrap_or(kind);
        if let Some(parts) = payload["parts"].as_array() {
            for part in parts {
                if matches!(part["type"].as_str(), Some("tool" | "tool_use")) {
                    self.tools += 1
                }
                if part["state"]["status"] == "error" {
                    self.errors += 1
                }
            }
        }
        let body = content(
            payload
                .get("content")
                .or_else(|| payload.get("parts"))
                .unwrap_or(&payload["text"]),
        );
        if matches!(role, "user" | "assistant") {
            self.rows.push((line, end, role.into(), body));
        } else if !matches!(kind, "user_message" | "agent_message") {
            self.rows
                .push((line, end, String::new(), payload.to_string()));
        }
    }
}
pub(super) fn parse_document(bytes: &[u8], format: &str) -> Records {
    if matches!(format, "json" | "json-pages") {
        let mut docs = serde_json::Deserializer::from_slice(bytes).into_iter::<Value>();
        let mut records = Records::default();
        let mut offset = 0;
        let mut line = 1;
        while let Some(Ok(value)) = docs.next() {
            let next = docs.byte_offset();
            let start = bytes[offset..next]
                .iter()
                .position(|b| !b.is_ascii_whitespace())
                .unwrap_or(0)
                + offset;
            line += bytes[offset..start].iter().filter(|b| **b == b'\n').count();
            let end = line + bytes[start..next].iter().filter(|b| **b == b'\n').count();
            match value {
                Value::Array(rows) => {
                    for row in rows {
                        records.add(line, end, &row)
                    }
                }
                row => records.add(line, end, &row),
            }
            offset = next;
            line = end;
        }
        if bytes[offset..].iter().all(u8::is_ascii_whitespace) {
            return records;
        }
    }
    parse(bytes)
}
pub(super) fn parse(bytes: &[u8]) -> Records {
    let mut records = Records::default();
    for (index, line) in bytes.split_inclusive(|b| *b == b'\n').enumerate() {
        match serde_json::from_slice::<Value>(line) {
            Ok(Value::Array(rows)) => {
                for row in rows {
                    records.add(index + 1, index + 1, &row)
                }
            }
            Ok(row) if row.is_object() => records.add(index + 1, index + 1, &row),
            _ => records.malformed += 1,
        }
    }
    records
}
impl Records {
    /// True once the parsed window holds a turn boundary (start or end event).
    pub(super) fn boundary_seen(&self) -> bool {
        self.boundary
    }
}
/// Read-only watch projection over the same parsed native records as export.
pub(super) fn observation(bytes: &[u8], raw: &Value, status: &str) -> Value {
    let records = parse_document(bytes, raw["source"]["format"].as_str().unwrap_or(""));
    observe_records(&records, raw, status)
}

pub(super) fn observe_records(records: &Records, raw: &Value, status: &str) -> Value {
    let messages = records
        .rows
        .iter()
        .filter(|(_, _, role, _)| !role.is_empty())
        .count();
    let last = records
        .rows
        .iter()
        .rev()
        .find(|(_, _, role, _)| role == "assistant");
    let state = herder::application::scoped_stop::watchlist::classify(status, records.event);
    json!({"status":state,"runtimeStatus":status,"runtimeUpdatedAt":raw["lastActivityAt"],"failure":records.failure,"provider":records.provider,"model":records.model.as_deref().or_else(||raw["model"].as_str()),"event":records.event,"finishedAt":raw["finishedAt"].as_i64().or(records.finished),"lastActivityAt":records.activity.or_else(||raw["lastActivityAt"].as_i64()),
        "assistant":last.map(|(_,_,_,s)|herder::application::scoped_stop::watchlist::excerpt(s,160)),
        "counts":{"messages":messages,"toolCalls":records.tools,"errors":records.errors}})
}
fn words(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
}
struct Chunk<'a> {
    line: usize,
    end_line: usize,
    start: usize,
    text: &'a str,
}
fn chunks(records: &Records) -> Vec<Chunk<'_>> {
    let mut chunks = Vec::new();
    for (line, end_line, _, text) in &records.rows {
        let mut start = 0;
        while start < text.len() {
            let mut end = (start + 512).min(text.len());
            while !text.is_char_boundary(end) {
                end -= 1
            }
            if end < text.len()
                && let Some(space) = text[start..end].rfind(char::is_whitespace)
                && space > 256
            {
                end = start + space
            }
            chunks.push(Chunk {
                line: *line,
                end_line: *end_line,
                start,
                text: &text[start..end],
            });
            start = end;
        }
    }
    chunks
}
fn ranked<'a>(records: &'a Records, query: &str) -> Vec<(Chunk<'a>, f64)> {
    let terms: BTreeSet<_> = words(query).collect();
    if terms.is_empty() {
        return vec![];
    }
    let chunks = chunks(records);
    let n = chunks.len() as f64;
    let docs: Vec<_> = chunks
        .iter()
        .map(|c| words(c.text).collect::<Vec<_>>())
        .collect();
    let avg = (docs.iter().map(Vec::len).sum::<usize>() as f64 / n).max(1.0);
    let mut scores = vec![0.; docs.len()];
    for term in terms {
        let freqs: Vec<_> = docs
            .iter()
            .map(|d| d.iter().filter(|w| **w == term).count() as f64)
            .collect();
        let df = freqs.iter().filter(|f| **f > 0.).count() as f64;
        let idf = (1. + (n - df + 0.5) / (df + 0.5)).ln();
        for (i, f) in freqs.into_iter().enumerate() {
            scores[i] += idf * f * 2.2 / (f + 1.2 * (0.25 + 0.75 * docs[i].len() as f64 / avg));
        }
    }
    let mut ranks: Vec<_> = chunks
        .into_iter()
        .zip(scores)
        .filter(|(_, s)| *s > 0.)
        .collect();
    ranks.sort_by(|a, b| {
        b.1.total_cmp(&a.1)
            .then(a.0.line.cmp(&b.0.line))
            .then(a.0.start.cmp(&b.0.start))
    });
    ranks
}
fn shorten(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.into();
    }
    let mut end = limit.saturating_sub(13).min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1
    }
    format!("{}…[truncated]", &text[..end])
}
/// Serialized UTF-8 bytes conservatively bound byte-tokenizer token counts.
pub(super) fn digest(
    records: &Records,
    status: &str,
    task: Option<&str>,
    query: &str,
    budget: usize,
) -> Value {
    let status = match status {
        "running" | "active" | "busy" => "running",
        "idle" => "idle",
        "waiting" | "needs_input" => "needs_input",
        "stopped" | "archived" => "stopped",
        _ => "unknown",
    };
    let messages: Vec<_> = records
        .rows
        .iter()
        .filter(|(_, _, role, _)| !role.is_empty())
        .collect();
    let mut result = json!({"status":status,"currentTask":task.map(|s|shorten(s,48)),"counts":{"messages":messages.len(),"toolCalls":records.tools,"errors":records.errors,"malformed":records.malformed},"recent":[],"matches":[]});
    let ranked = ranked(records, query);
    let cap = (budget.saturating_sub(250) / 9).max(20);
    for (chunk, score) in ranked.into_iter().take(3) {
        let line = chunk.line;
        let text = chunk.text;
        result["matches"].as_array_mut().unwrap().push(json!({"lines":[line,chunk.end_line],"score":score,"nextLine":chunk.end_line+1,"textByteOffset":chunk.start,"text":shorten(text,cap.min(512))}));
        if result.to_string().len() > budget.saturating_sub(180) {
            result["matches"].as_array_mut().unwrap().pop();
            break;
        }
    }
    for (line, _, role, text) in messages.into_iter().rev().take(6) {
        result["recent"].as_array_mut().unwrap().insert(
            0,
            json!({"line":line,"role":role,"text":shorten(text,cap.min(512))}),
        );
        if result.to_string().len() > budget {
            result["recent"].as_array_mut().unwrap().remove(0);
            break;
        }
    }
    result
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn watch_snapshot_uses_native_opencode_finish_time() {
        let bytes=br#"{"data":[{"type":"user","text":"go","time":{"created":200}},{"type":"assistant","content":[{"type":"text","text":"done"}],"time":{"created":300,"completed":400.5},"finish":"stop"}]}"#;
        let raw = json!({"source":{"format":"json-pages"}});
        let result = observation(bytes, &raw, "idle");
        assert_eq!(result["event"], "completed");
        assert_eq!(result["finishedAt"], 400);
        assert_eq!(result["assistant"], "done");
    }
    #[test]
    fn budget_ranking_and_malformed_records() {
        for (bytes, expected) in [(b"".as_slice(), 0), (b"bad\n", 1), (b"{}\nbad\n", 1)] {
            assert_eq!(parse(bytes).malformed, expected);
        }
        let rows = [
            json!({"role":"user","text":"проверка"}),
            json!({"role":"assistant","text":"проверка одна две три"}),
            json!({"role":"user","text":"z".repeat(9000)}),
        ];
        let r = parse(rows.map(|v| v.to_string()).join("\n").as_bytes());
        assert_eq!(
            ranked(&r, "ПРОВЕРКА")
                .iter()
                .map(|(c, _)| c.line)
                .collect::<Vec<_>>(),
            [1, 2]
        );
        for budget in [512, 1500, 4096] {
            let d = digest(&r, "idle", None, "ПРОВЕРКА", budget);
            assert!(d.to_string().len() <= budget);
            assert!(d.to_string().contains("[truncated]"));
            assert_eq!(d["matches"][0]["lines"], json!([1, 1]));
        }
    }
}
