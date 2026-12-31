//! The one door for the hooks of the plugin (`plugins/agent-herder`): Codex and
//! Claude Code start `herder-http --hook` with their JSON on stdin and read the
//! answer. `{}` means that herder has nothing to say.

use super::{coordination::turn_end, found_keys_hook};
use serde_json::{Value, json};

pub fn run(input: &str) -> Value {
    let input: Value = serde_json::from_str(input).unwrap_or_default();
    if let Some(home) = std::env::home_dir() {
        crate::adapters::unfinished::record_claude_hook(&home, &input);
    }
    match input["hook_event_name"].as_str() {
        Some("Stop") => turn_end::run(&input),
        Some("PreToolUse" | "PostToolUse") => found_keys_hook::run(&input),
        _ => json!({}),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_event_nobody_answers_gets_an_empty_answer() {
        for input in ["no json", "{}", r#"{"hook_event_name":"PreToolUse","tool_name":"Bash"}"#] {
            assert_eq!(super::run(input), serde_json::json!({}), "{input}");
        }
    }
}
