//! The `limitResets` section of the runtime settings document. Pure `parse`;
//! `load` is the only effect. A missing or broken section keeps the feature off.
use serde_json::Value;

pub const SECTION: &str = "limitResets";
/// An hour leaves a dozen attempts if the provider or this server is down for a while.
const LEAD_MINUTES: i64 = 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub enabled: bool,
    /// Providers whose resets are also spent as soon as their limit is used up;
    /// `*` is every provider. Empty unless the owner asks for it.
    pub when_exhausted: Vec<String>,
    /// How long before the expiry a reset is spent.
    pub lead_ms: i64,
    /// Mailbox ids to wake with a letter; the topic itself gets it anyway.
    pub notify: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self { enabled: false, when_exhausted: vec![], lead_ms: LEAD_MINUTES * 60_000, notify: vec![] }
    }
}

pub fn parse(section: &Value) -> Settings {
    Settings {
        enabled: section["enabled"] == true,
        when_exhausted: match &section["whenExhausted"] {
            Value::Bool(true) => vec!["*".into()],
            listed => names(listed),
        },
        lead_ms: section["leadMinutes"].as_i64().unwrap_or(LEAD_MINUTES).clamp(15, 24 * 60) * 60_000,
        notify: names(&section["notify"]),
    }
}

fn names(list: &Value) -> Vec<String> {
    let texts = list.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::trim);
    texts.filter(|text| !text.is_empty()).map(str::to_owned).collect()
}

impl Settings {
    pub fn spends_exhausted(&self, provider: &str) -> bool {
        self.when_exhausted.iter().any(|name| name == "*" || name == provider)
    }
}

pub fn load() -> Settings {
    crate::workflows::autopilot::settings::document_path()
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .map(|document| parse(&document[SECTION]))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_an_explicit_true_turns_it_on() {
        for (section, enabled, minutes) in [
            (Value::Null, false, 60),
            (json!({}), false, 60),
            (json!({"enabled": "yes"}), false, 60),
            (json!({"enabled": true}), true, 60),
            (json!({"enabled": true, "leadMinutes": 90}), true, 90),
            (json!({"enabled": true, "leadMinutes": 0}), true, 15),
            (json!({"enabled": true, "leadMinutes": 99999}), true, 1440),
        ] {
            let parsed = parse(&section);
            assert_eq!((parsed.enabled, parsed.lead_ms), (enabled, minutes * 60_000), "{section}");
        }
        assert_eq!(parse(&json!({"notify": [" a ", "", 7]})).notify, ["a"]);
    }

    #[test]
    fn a_used_up_limit_spends_nothing_unless_its_provider_is_named() {
        for (value, claude, zai) in [
            (Value::Null, false, false),
            (json!(false), false, false),
            (json!("claude"), false, false),
            (json!(["claude"]), true, false),
            (json!(true), true, true),
        ] {
            let parsed = parse(&json!({"enabled": true, "whenExhausted": value}));
            assert_eq!((parsed.spends_exhausted("claude"), parsed.spends_exhausted("zai")), (claude, zai));
        }
    }
}
