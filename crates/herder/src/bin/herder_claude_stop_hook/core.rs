//! Pure decisions of the Claude Stop hook. No I/O: callers pass text in and act on the result.
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// Bytes of the transcript tail that are read; older turns are never needed.
pub const TRANSCRIPT_TAIL_BYTES: u64 = 512 * 1024;

#[derive(Debug, PartialEq, Eq, Default, Clone)]
pub struct StopInput {
    pub session_id: String,
    pub cwd: String,
    pub transcript_path: Option<String>,
    pub stop_hook_active: bool,
    pub last_assistant_message: Option<String>,
}

#[derive(Debug, PartialEq, Eq, Default, Clone)]
pub struct TranscriptContext {
    pub last_user_message: Option<String>,
    pub last_user_id: Option<String>,
    pub last_assistant_message: Option<String>,
}

fn non_empty(value: &Value) -> Option<String> {
    value.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

/// `None` means the input is not a usable Stop event: the hook then answers `{}`.
pub fn parse_input(raw: &str) -> Option<StopInput> {
    let v: Value = serde_json::from_str(raw).ok()?;
    if v["hook_event_name"] != "Stop" {
        return None;
    }
    Some(StopInput {
        session_id: non_empty(&v["session_id"])?,
        cwd: non_empty(&v["cwd"])?,
        transcript_path: non_empty(&v["transcript_path"]),
        stop_hook_active: v["stop_hook_active"] == true,
        last_assistant_message: non_empty(&v["last_assistant_message"]),
    })
}

/// Text of a message `content`: a plain string, or the joined `text` blocks of an array.
pub fn text_content(content: &Value) -> Option<String> {
    if content.is_string() {
        return non_empty(content);
    }
    let joined = content
        .as_array()?
        .iter()
        .filter(|b| b["type"] == "text")
        .filter_map(|b| b["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    non_empty(&Value::String(joined))
}

/// Drops the partial first line when the tail started in the middle of the file.
pub fn trim_partial_head(text: &str, started_mid_file: bool) -> &str {
    match (started_mid_file, text.find('\n')) {
        (true, Some(i)) => &text[i + 1..],
        (true, None) => "",
        _ => text,
    }
}

pub fn transcript_context(text: &str) -> TranscriptContext {
    let mut ctx = TranscriptContext::default();
    for entry in text.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()) {
        let message = &entry["message"];
        let role = non_empty(&message["role"]).or_else(|| non_empty(&entry["type"]));
        let Some(content) = text_content(&message["content"]) else { continue };
        match role.as_deref() {
            Some("user" | "human") => {
                ctx.last_user_message = Some(content);
                ctx.last_user_id = non_empty(&entry["uuid"]).or_else(|| non_empty(&entry["id"])).or(ctx.last_user_id.take());
            }
            Some("assistant") => ctx.last_assistant_message = Some(content),
            _ => {}
        }
    }
    ctx
}

/// `/autopilot` control turns are never judged.
pub fn is_control_turn(message: Option<&str>) -> bool {
    let Some(m) = message else { return false };
    let lower = m.to_lowercase();
    lower.contains("<command-name>/autopilot</command-name>")
        || lower.contains("<command-name>/agent-herder:autopilot</command-name>")
        || ["/autopilot", "/agent-herder:autopilot"].iter().any(|c| {
            lower.trim_start().strip_prefix(c).is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
        })
}

pub fn turn_id(harness: &str, session_id: &str, last_user_id: Option<&str>, last_assistant: Option<&str>) -> String {
    if let Some(id) = last_user_id {
        return format!("{harness}:{id}");
    }
    let digest = Sha256::digest(format!("{session_id}\n{}", last_assistant.unwrap_or("")));
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    format!("{harness}:{}", &hex[..24])
}

/// The body posted to `/api/autopilot/stop`. `None` = nothing to notify (control turn).
pub fn stop_payload(harness: &str, input: &StopInput, ctx: &TranscriptContext) -> Option<Value> {
    if is_control_turn(ctx.last_user_message.as_deref()) {
        return None;
    }
    let assistant = input.last_assistant_message.clone().or_else(|| ctx.last_assistant_message.clone());
    Some(json!({
        "command": "stop", "harness": harness,
        "sessionId": input.session_id, "cwd": input.cwd,
        "turnId": turn_id(harness, &input.session_id, ctx.last_user_id.as_deref(), assistant.as_deref()),
        "lastUserMessage": ctx.last_user_message, "lastAssistantMessage": assistant,
        "transcriptPath": input.transcript_path, "stopHookActive": input.stop_hook_active,
    }))
}

/// The hook's answer: the notification is fire-and-forget, so it never blocks the stop.
pub fn hook_answer() -> Value {
    json!({})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_input_table() {
        let ok = r#"{"hook_event_name":"Stop","session_id":"s","cwd":"/w","stop_hook_active":true,"transcript_path":" /t "}"#;
        let got = parse_input(ok).unwrap();
        assert_eq!((got.session_id.as_str(), got.cwd.as_str(), got.stop_hook_active), ("s", "/w", true));
        assert_eq!(got.transcript_path.as_deref(), Some("/t"));
        for bad in ["", "{", r#"{"hook_event_name":"Start","session_id":"s","cwd":"/"}"#,
            r#"{"hook_event_name":"Stop","session_id":" ","cwd":"/"}"#, r#"{"hook_event_name":"Stop","session_id":"s"}"#] {
            assert!(parse_input(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn text_content_table() {
        assert_eq!(text_content(&json!(" hi ")).as_deref(), Some("hi"));
        assert_eq!(text_content(&json!([{"type":"text","text":"a"},{"type":"tool_use"},{"type":"text","text":"b"}])).as_deref(), Some("a\nb"));
        assert_eq!(text_content(&json!([{"type":"tool_use"}])), None);
        assert_eq!(text_content(&json!("  ")), None);
        assert_eq!(text_content(&json!(5)), None);
    }

    #[test]
    fn trim_partial_head_table() {
        assert_eq!(trim_partial_head("cut\nfull", true), "full");
        assert_eq!(trim_partial_head("cut", true), "");
        assert_eq!(trim_partial_head("cut\nfull", false), "cut\nfull");
    }

    #[test]
    fn transcript_context_takes_last_of_each_role_and_skips_garbage() {
        let t = concat!(
            r#"{"uuid":"u1","message":{"role":"user","content":"first"}}"#, "\nnot json\n",
            r#"{"uuid":"a1","message":{"role":"assistant","content":[{"type":"text","text":"reply"}]}}"#, "\n",
            r#"{"id":"u2","type":"human","message":{"content":"second"}}"#, "\n",
            r#"{"uuid":"x","message":{"role":"user","content":[{"type":"tool_result"}]}}"#, "\n");
        let c = transcript_context(t);
        assert_eq!(c.last_user_message.as_deref(), Some("second"));
        assert_eq!(c.last_user_id.as_deref(), Some("u2"));
        assert_eq!(c.last_assistant_message.as_deref(), Some("reply"));
        assert_eq!(transcript_context(""), TranscriptContext::default());
    }

    #[test]
    fn control_turn_table() {
        for (m, want) in [
            (Some("<command-name>/autopilot</command-name>"), true),
            (Some("<command-name>/agent-herder:autopilot</command-name>"), true),
            (Some("  /autopilot on"), true), (Some("/agent-herder:autopilot"), true),
            (Some("/autopilotx"), false), (Some("please run /autopilot"), false), (None, false),
        ] {
            assert_eq!(is_control_turn(m), want, "{m:?}");
        }
    }

    #[test]
    fn turn_id_prefers_user_id_else_stable_hash() {
        assert_eq!(turn_id("claude", "s", Some("u1"), Some("a")), "claude:u1");
        let a = turn_id("claude", "s", None, Some("a"));
        assert_eq!(a.len(), "claude:".len() + 24);
        assert_eq!(a, turn_id("claude", "s", None, Some("a")));
        assert_ne!(a, turn_id("claude", "s", None, Some("b")));
        assert_ne!(a, turn_id("claude", "t", None, Some("a")));
    }

    #[test]
    fn payload_skips_control_turns_and_prefers_hook_assistant_text() {
        let input = StopInput { session_id: "s".into(), cwd: "/w".into(), last_assistant_message: Some("from hook".into()), ..Default::default() };
        let ctx = TranscriptContext { last_user_message: Some("hi".into()), last_user_id: Some("u".into()), last_assistant_message: Some("from file".into()) };
        let p = stop_payload("claude", &input, &ctx).unwrap();
        assert_eq!((p["lastAssistantMessage"].as_str(), p["turnId"].as_str(), p["command"].as_str()), (Some("from hook"), Some("claude:u"), Some("stop")));
        let control = TranscriptContext { last_user_message: Some("/autopilot off".into()), ..ctx };
        assert!(stop_payload("claude", &input, &control).is_none());
    }

    #[test]
    fn answer_never_blocks() {
        assert_eq!(hook_answer(), json!({}));
    }
}
