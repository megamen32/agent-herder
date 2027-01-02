//! Catalogue and composition. The edge translates wire-specific output.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const EVENTS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "SubagentStart",
    "SubagentStop",
    "Stop",
    "SessionEnd",
];

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Part {
    pub id: String,
    pub title: String,
    pub description: String,
    pub events: Vec<String>,
    #[serde(default)]
    pub matcher: Option<String>,
    pub timeout_ms: u64,
    #[serde(default = "enabled")]
    pub enabled: bool,
    /// An absolute executable followed by its arguments, never shell text.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
    /// Optional local profile ID; built-ins use all profiles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
}

fn enabled() -> bool {
    true
}

pub fn builtins() -> Vec<Part> {
    [
        (
            "hidden-keys",
            "Скрытые ключи",
            "Скрывает ключи в выводе и подставляет их обратно там, где они нужны.",
            &["PreToolUse", "PostToolUse"][..],
            700,
        ),
        (
            "ci-marks",
            "CI-метки",
            "Подсказывает замену перед правкой замороженного кода, не запрещая её.",
            &["PreToolUse"][..],
            800,
        ),
        (
            "turn-end",
            "Вопрос в конце хода",
            "Один раз уточняет, что осталось сделать по открытому пункту.",
            &["Stop"][..],
            900,
        ),
        (
            "account-rule",
            "Правило аккаунта",
            "Проверяет, разрешено ли этому аккаунту работать с проектом.",
            &["UserPromptSubmit"][..],
            800,
        ),
        (
            "loop-guard",
            "Контроль длинного цикла",
            "После каждых 25 вызовов без сообщения пользователя просит коротко отчитаться.",
            &["UserPromptSubmit", "PostToolUse"][..],
            350,
        ),
        (
            "memory-brief",
            "Память проекта в новом чате",
            "Добавляет сводку общей памяти проекта и всех проектов.",
            &["SessionStart"][..],
            2000,
        ),
    ]
    .into_iter()
    .map(|(id, title, description, events, timeout_ms)| Part {
        id: id.into(),
        title: title.into(),
        description: description.into(),
        events: events.iter().map(|event| (*event).into()).collect(),
        matcher: (id == "ci-marks").then(|| "Edit|MultiEdit|Write|edit|multiedit|write|apply_patch|patch".into()),
        timeout_ms,
        enabled: true,
        command: Vec::new(),
        profile: None,
    })
    .collect()
}

pub fn matches(part: &Part, event: &str, selector: &str) -> bool {
    part.enabled
        && part.events.iter().any(|e| e == event)
        && matches_selector(part.matcher.as_deref(), selector)
}

pub(super) fn matches_selector(matcher: Option<&str>, selector: &str) -> bool {
    matcher.is_none_or(|matcher| {
        matcher == "*"
            || regex::Regex::new(&format!("^(?:{matcher})$")).is_ok_and(|re| re.is_match(selector))
    })
}

#[derive(Default)]
pub struct Joined {
    pub output: serde_json::Map<String, Value>,
    pub blocked: bool,
}

impl Joined {
    /// The first explicit refusal wins. Context and replacements still accumulate.
    pub fn apply(&mut self, input: &mut Value, title: &str, mut answer: Value) {
        let Some(answer) = answer.as_object_mut() else {
            return;
        };
        let mut specific = answer
            .remove("hookSpecificOutput")
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        for (out, into) in [
            ("updatedInput", "tool_input"),
            ("updatedToolOutput", "tool_response"),
            ("updatedMCPToolOutput", "tool_response"),
        ] {
            if let Some(v) = specific.get(out) {
                input[into] = v.clone();
            }
        }
        let refusal = [
            (
                answer.get("decision") == Some(&json!("block")),
                "reason",
                false,
            ),
            (
                answer.get("continue") == Some(&json!(false)),
                "stopReason",
                false,
            ),
            (
                specific.get("permissionDecision") == Some(&json!("deny")),
                "permissionDecisionReason",
                true,
            ),
        ]
        .into_iter()
        .find(|(flag, _, _)| *flag);
        if let Some((_, reason, nested)) = refusal {
            let fields = if nested { &mut specific } else { &mut *answer };
            let explanation = fields
                .get(reason)
                .and_then(Value::as_str)
                .unwrap_or("Действие остановлено.");
            fields.insert(reason.into(), json!(format!("{title}: {explanation}")));
            if !self.blocked {
                for key in ["decision", "reason", "continue", "stopReason"] {
                    self.output.remove(key);
                }
                if let Some(detail) = self
                    .output
                    .get_mut("hookSpecificOutput")
                    .and_then(Value::as_object_mut)
                {
                    detail.remove("permissionDecision");
                    detail.remove("permissionDecisionReason");
                }
            }
        }
        let detail = self
            .output
            .entry("hookSpecificOutput")
            .or_insert_with(|| json!({}));
        let detail = detail.as_object_mut().expect("joined map");
        merge_fields(detail, specific, self.blocked, "additionalContext");
        merge_fields(
            &mut self.output,
            std::mem::take(answer),
            self.blocked,
            "systemMessage",
        );
        self.blocked |= refusal.is_some();
        if self
            .output
            .get("hookSpecificOutput")
            .and_then(Value::as_object)
            .is_some_and(|v| v.is_empty())
        {
            self.output.remove("hookSpecificOutput");
        }
    }
}

fn merge_fields(
    target: &mut serde_json::Map<String, Value>,
    fields: serde_json::Map<String, Value>,
    blocked: bool,
    context: &str,
) {
    for (key, value) in fields {
        if key == context {
            if let Some(text) = value.as_str().filter(|v| !v.is_empty()) {
                let text = target
                    .get(&key)
                    .and_then(Value::as_str)
                    .map_or_else(|| text.to_owned(), |old| format!("{old}\n\n{text}"));
                target.insert(key, json!(text));
            }
        } else if !blocked
            || !matches!(
                key.as_str(),
                "decision"
                    | "reason"
                    | "continue"
                    | "stopReason"
                    | "permissionDecision"
                    | "permissionDecisionReason"
            )
        {
            target.insert(key, value);
        }
    }
}

pub const LOOP_LIMIT: u64 = 25;
const LOOP_TEXT: &str = "tool calls since the user's last message. Stop and reply to the user \
now, in at most five lines: (1) their goal in their words, (2) the cheapest check that would \
decide it the way the user would see it, and whether you have run it, (3) what is blocking you, \
(4) the next action, or ONE question if it needs their decision. Do not write a report file \
instead of replying. Continue only if the next action is reversible and clearly advances the goal.";

pub fn loop_step(event: &str, previous: u64, limit: u64) -> (u64, Value) {
    if event == "UserPromptSubmit" {
        return (0, json!({}));
    }
    let next = previous.checked_add(1).unwrap_or(1);
    if next % limit.max(1) != 0 {
        return (next, json!({}));
    }
    (
        next,
        json!({"hookSpecificOutput": {"hookEventName": "PostToolUse",
        "additionalContext": format!("TRAZ loop guard: {next} {LOOP_TEXT}")}}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalogue_and_match() {
        let mut part = builtins().remove(0);
        assert!(part.enabled && enabled());
        assert!(matches(&part, "PreToolUse", "Bash"));
        part.matcher = Some("Bash|Read".into());
        assert!(!matches(&part, "PreToolUse", "BashOther"));
        part.enabled = false;
        assert!(!matches(&part, "PreToolUse", "Bash"));
        assert!(
            builtins()
                .iter()
                .flat_map(|part| &part.events)
                .all(|e| EVENTS.contains(&e.as_str()))
        );
    }

    #[test]
    fn selectors_use_full_regex_matches_and_ignore_invalid_patterns() {
        for (matcher, selector, expected) in [
            (None, "Bash", true),
            (Some("*"), "", true),
            (Some("Read|Glob"), "Glob", true),
            (Some("Read|Glob"), "ReadFile", false),
            (Some("["), "Bash", false),
        ] {
            assert_eq!(matches_selector(matcher, selector), expected);
        }
    }

    #[test]
    fn first_refusal_context_and_chained_changes() {
        let mut joined = Joined::default();
        let mut input = json!({"tool_input":{"old":1}, "tool_response":"old"});
        joined.apply(
            &mut input,
            "Сначала",
            json!({"hookSpecificOutput":{
                "additionalContext":"first", "updatedInput":{"new":2}, "permissionDecision":"deny",
                "permissionDecisionReason":"stop"
            }}),
        );
        assert_eq!(input["tool_input"], json!({"new":2}));
        joined.apply(
            &mut input,
            "Потом",
            json!({"decision":"block", "reason":"loses",
                "hookSpecificOutput":{"additionalContext":"second","updatedToolOutput":"new"}
            }),
        );
        assert_eq!(input["tool_response"], "new");
        assert_eq!(
            joined.output["hookSpecificOutput"]["additionalContext"],
            "first\n\nsecond"
        );
        assert_eq!(
            joined.output["hookSpecificOutput"]["permissionDecisionReason"],
            "Сначала: stop"
        );
        assert!(!joined.output.contains_key("decision"));
    }

    #[test]
    fn twenty_fifth_call_and_reset() {
        assert_eq!(loop_step("PostToolUse", 23, LOOP_LIMIT), (24, json!({})));
        let (count, answer) = loop_step("PostToolUse", 24, LOOP_LIMIT);
        assert_eq!(count, 25);
        assert_eq!(
            answer["hookSpecificOutput"]["additionalContext"],
            format!("TRAZ loop guard: 25 {LOOP_TEXT}")
        );
        assert_eq!(
            loop_step("UserPromptSubmit", 25, LOOP_LIMIT),
            (0, json!({}))
        );
        assert_eq!(loop_step("PostToolUse", 49, LOOP_LIMIT).0, 50);
    }
}
