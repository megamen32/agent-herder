//! A new tab has to be at the home page *with its composer drawn* before the page script may navigate it
//! to a chat: the script refuses (`preflight`) to leave a home that has no composer, and the composer
//! shows up several seconds after the tab is created (`/chat` first, then `/`).
use std::time::Duration;

/// What the probe asks the page; the JSON string it answers is read by `ready`.
pub(super) const PROBE: &str = "/* herder.open-ready */ JSON.stringify({path: location.pathname, editor: !!document.querySelector('[contenteditable=\"true\"][role=\"textbox\"],#prompt-textarea,textarea#prompt-textarea')})";

const STEP: Duration = Duration::from_millis(250);
const LIMIT: Duration = Duration::from_secs(12);

/// Pure: the probe's answer says the tab is a home page with a composer.
pub(super) fn ready(answer: &serde_json::Value) -> bool {
    let parsed: Option<serde_json::Value> = answer.as_str().and_then(|text| serde_json::from_str(text).ok());
    parsed.is_some_and(|v| v["path"] == "/" && v["editor"] == true)
}

/// Pure: how long to sleep before the next probe; `None` once the allowance is spent.
pub(super) fn pause(waited: Duration) -> Option<Duration> {
    (waited < LIMIT).then_some(STEP)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn table_only_a_home_page_with_its_composer_is_ready() {
        for (answer, expected) in [
            (json!(r#"{"path":"/","editor":true}"#), true),
            (json!(r#"{"path":"/","editor":false}"#), false),
            (json!(r#"{"path":"/chat","editor":true}"#), false),
            (json!(r#"{"path":"/c/abc","editor":true}"#), false),
            (json!(r#"{"path":"/dots/home","editor":true}"#), false),
            (json!("not json"), false),
            (json!(null), false),
            (json!({"path":"/","editor":true}), false),
        ] {
            assert_eq!(ready(&answer), expected, "{answer}");
        }
    }

    #[test]
    fn table_the_wait_is_short_steps_up_to_twelve_seconds() {
        for (waited_ms, expected) in [(0, Some(250)), (11_999, Some(250)), (12_000, None), (60_000, None)] {
            assert_eq!(pause(Duration::from_millis(waited_ms)), expected.map(Duration::from_millis), "{waited_ms}");
        }
    }
}
