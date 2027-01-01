//! Block only check-watchers in Herder hand-out chats; never cancel native jobs.
use regex::Regex;
use serde_json::{json, Value};
use std::sync::LazyLock;

const FEEDBACK: &str = "Herder follows the GitHub checks. Finish with waits.";
static RECEIPT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^job-[0-9a-f]{64}:[0-9]+:agent\.ask:g[0-9]+$").unwrap());
// No free-form shell parsing: recognize complete, narrow loop shapes.
static WATCH_LOOP: LazyLock<Regex> = LazyLock::new(|| {
    let sep = r"[ \t]*(?:;[ \t\r\n]*|\r?\n[ \t\r\n]*)";
    let sleep = r"sleep[ \t]+[0-9]+(?:\.[0-9]+)?[smh]?";
    Regex::new(&format!(
        r"\A(?:while[ \t]+true{sep}do[ \t\r\n]+(?P<body>[^;\r\n]+){sep}{sleep}{sep}done|(?:until|while[ \t]+!)[ \t]+(?P<check>[^;\r\n]+){sep}do[ \t\r\n]+{sleep}{sep}done)\z"
    ))
    .unwrap()
});

pub(super) fn answer(event: &Value) -> Value {
    let input = &event["tool_input"];
    if input["persistent"] == true
        || !event["title"]
            .as_str()
            .is_some_and(|s| s.starts_with("hand-out · "))
        || !event["inputId"]
            .as_str()
            .is_some_and(|s| RECEIPT.is_match(s))
        || !event["firstLine"].as_str().is_some_and(|s| {
            s.split_once(": you do this one item of the shared list \"")
                .is_some_and(|(id, topic)| !id.is_empty() && topic.ends_with("\"."))
        })
        || !input["command"].as_str().is_some_and(is_watcher)
    {
        return json!({});
    }
    json!({"hookSpecificOutput": {
        "permissionDecision": "deny",
        "permissionDecisionReason": FEEDBACK,
    }})
}

fn is_watcher(command: &str) -> bool {
    if command.len() > 4096 {
        return false;
    }
    let command = command.trim();
    let command = command.strip_suffix('&').unwrap_or(command).trim_end();
    if let Some(captures) = WATCH_LOOP.captures(command) {
        return captures
            .name("body")
            .or_else(|| captures.name("check"))
            .is_some_and(|m| gh_checks(m.as_str(), true));
    }
    gh_checks(command, false)
}

fn gh_checks(command: &str, in_loop: bool) -> bool {
    if command.contains(['\n', '\r']) {
        return false;
    }
    let mut args = command.split_ascii_whitespace();
    if !matches!(args.next(), Some("gh" | "/usr/bin/gh" | "/bin/gh")) {
        return false;
    }
    let run = match (args.next(), args.next()) {
        (Some("run"), Some("watch")) => true,
        (Some("pr"), Some("checks")) => false,
        _ => return false,
    };
    let mut watch = run;
    let mut positional = false;
    while let Some(arg) = args.next() {
        let (flag, inline) = arg
            .split_once('=')
            .map_or((arg, None), |(a, b)| (a, Some(b)));
        match flag {
            "--watch" if !run && inline.is_none() => watch = true,
            "--exit-status" | "--compact" if run && inline.is_none() => (),
            "--required" | "--fail-fast" if !run && inline.is_none() => (),
            "-i" | "--interval" => {
                if !inline
                    .or_else(|| args.next())
                    .is_some_and(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
                {
                    return false;
                }
            }
            "-R" | "--repo" => {
                if !inline.or_else(|| args.next()).is_some_and(literal) {
                    return false;
                }
            }
            _ if !positional && inline.is_none() && !arg.starts_with('-') && literal(arg) => {
                positional = true;
            }
            _ => return false,
        }
    }
    watch || in_loop
}

fn literal(s: &str) -> bool {
    // Opaque PR/branch/repository literals cannot contain shell syntax.
    !s.is_empty()
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"/:._-".contains(&c))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watches_only_ci_and_only_with_recognized_shell_syntax() {
        for (command, expected) in [
            ("gh run watch 123 --interval 20", true),
            ("gh run watch -R owner/repo --exit-status &", true),
            ("gh pr checks 123 --watch --interval=20", true),
            ("gh pr checks --required", false),
            ("while true; do gh pr checks 123; sleep 20; done", true),
            ("until gh pr checks; do\n sleep 20s\ndone", true),
            ("while ! gh pr checks 7; do sleep 0.5; done &", true),
            ("gh pr checks --watch; make deploy", false),
            ("gh run watch 12 >service.log", false),
            ("gh run watch $(deploy)", false),
            ("gh run watch\n123", false),
            ("while true; do gh pr checks; deploy; sleep 20; done", false),
            ("npm run start", false),
            ("sleep 20", false),
        ] {
            assert_eq!(is_watcher(command), expected, "{command}");
        }
        assert!(gh_checks("gh pr checks", true));
        assert!(!gh_checks("gh pr checks", false));
        assert!(literal("https://github.com/owner/repo/pull/42"));
        assert!(!literal("$(command)"));
    }

    #[test]
    fn requires_a_hand_out_delivery_and_leaves_persistent_work_alone() {
        let event = json!({
            "title": "hand-out · one",
            "firstLine": "one: you do this one item of the shared list \"topic\".",
            "inputId": format!("job-{}:1:agent.ask:g0", "a".repeat(64)),
            "tool_input": {"command": "gh run watch 123", "background": true},
        });
        assert_eq!(
            answer(&event)["hookSpecificOutput"]["permissionDecision"],
            "deny"
        );
        for (key, value) in [
            ("title", json!("an interactive chat")),
            ("inputId", Value::Null),
            ("inputId", json!("user:click")),
            ("firstLine", json!("not a worker")),
            (
                "tool_input",
                json!({"command": "gh run watch 123", "persistent": true}),
            ),
            (
                "tool_input",
                json!({"command": "npm run dev", "background": true}),
            ),
        ] {
            let mut other = event.clone();
            other[key] = value;
            assert_eq!(answer(&other), json!({}), "{key}");
        }
    }
}
