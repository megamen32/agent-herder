//! Choose explicit, native-current and suggested Codex values independently per field.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TurnSettings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<serde_json::Value>,
}

impl TurnSettings {
    pub fn overlay(&self, explicit: &Self) -> Self {
        Self {
            model: explicit.model.clone().or_else(|| self.model.clone()),
            reasoning_effort: explicit
                .reasoning_effort
                .clone()
                .or_else(|| self.reasoning_effort.clone()),
            service_tier: explicit
                .service_tier
                .clone()
                .or_else(|| self.service_tier.clone()),
            output_schema: explicit
                .output_schema
                .clone()
                .or_else(|| self.output_schema.clone()),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Decision {
    #[serde(flatten)]
    pub settings: TurnSettings,
    pub model_reason: String,
    pub effort_reason: String,
    pub tier_reason: String,
}

pub fn decide(
    explicit: &TurnSettings,
    current: &TurnSettings,
    suggestion: &TurnSettings,
    class: &str,
) -> Decision {
    let reason = |caller: &Option<String>, observed: &Option<String>| {
        if caller.is_some() {
            "caller".into()
        } else if observed.is_some() {
            "session-current".into()
        } else {
            format!("policy:{class}")
        }
    };
    Decision {
        model_reason: reason(&explicit.model, &current.model),
        effort_reason: reason(&explicit.reasoning_effort, &current.reasoning_effort),
        tier_reason: reason(&explicit.service_tier, &current.service_tier),
        settings: suggestion.overlay(current).overlay(explicit),
    }
}

pub fn suggest(message: &str) -> (TurnSettings, &'static str) {
    let text: String = message
        .trim()
        .chars()
        .take(240)
        .collect::<String>()
        .to_lowercase();
    let classes: &[(&str, &str, &[&str])] = &[
        (
            "triage",
            "medium",
            &["incident triage", "urgent triage", "аварийный разбор"],
        ),
        ("architecture", "high", &["architect", "архитект"]),
        ("refactor", "high", &["refactor", "рефактор"]),
        (
            "debug",
            "high",
            &["root cause", "hard debug", "первопричин"],
        ),
        ("review", "medium", &["review", "ревью"]),
        ("monitor", "low", &["monitor", "health check", "монитор"]),
        ("judge", "low", &["judge", "вердикт"]),
        (
            "investigation",
            "low",
            &[
                "read only",
                "read-only",
                "investigat",
                "inspect",
                "проверь",
                "исслед",
            ],
        ),
    ];
    let (class, effort, _) = classes
        .iter()
        .copied()
        .find(|(_, _, terms)| terms.iter().any(|term| text.contains(term)))
        .unwrap_or(("edit", "medium", &[]));
    (
        TurnSettings {
            reasoning_effort: Some(effort.into()),
            service_tier: Some("normal".into()),
            model: None,
            output_schema: None,
        },
        class,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn caller_and_session_current_precede_policy_per_field() {
        for (current, explicit, expected, reason) in [
            (None, None, "medium", "policy:edit"),
            (Some("low"), None, "low", "session-current"),
            (Some("low"), Some("high"), "high", "caller"),
            (None, Some("low"), "low", "caller"),
        ] {
            let settings = |v: Option<&str>| TurnSettings {
                reasoning_effort: v.map(String::from),
                ..Default::default()
            };
            let (suggestion, class) = suggest("edit");
            let current = TurnSettings {
                service_tier: Some("fast".into()),
                ..settings(current)
            };
            let result = decide(&settings(explicit), &current, &suggestion, class);
            assert_eq!(result.settings.reasoning_effort.as_deref(), Some(expected));
            assert_eq!(result.effort_reason, reason);
            assert_eq!(result.settings.service_tier.as_deref(), Some("fast"));
            assert_eq!(result.tier_reason, "session-current");
        }
    }
}
