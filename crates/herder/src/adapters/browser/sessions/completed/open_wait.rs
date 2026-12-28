//! A new tab has to be at the home page *with its composer drawn* before the page script may navigate it
//! to a chat: the script refuses (`preflight`) to leave a home that has no composer, and the composer
//! shows up several seconds after the tab is created (`/chat` first, then `/`).
use std::time::Duration;

/// What the probe asks the page; the JSON string it answers is read by `ready`.
pub(super) const PROBE: &str = "/* herder.open-ready */ JSON.stringify({path: location.pathname, rs: document.readyState, form: !!document.querySelector('form'), editor: !!document.querySelector('[contenteditable=\"true\"][role=\"textbox\"],#prompt-textarea,textarea#prompt-textarea')})";

const STEP: Duration = Duration::from_millis(250);
const LIMIT: Duration = if cfg!(test) { Duration::from_secs(3) } else { Duration::from_secs(12) };

/// Pure: the probe's answer (a JSON string, or the object itself) says the tab is a home page with a composer.
pub(super) fn ready(answer: &serde_json::Value) -> bool {
    let parsed: Option<serde_json::Value> = match answer {
        serde_json::Value::String(text) => serde_json::from_str(text).ok(),
        serde_json::Value::Object(_) => Some(answer.clone()),
        _ => None,
    };
    parsed.is_some_and(|v| v["path"] == "/" && v["editor"] == true)
}

/// Pure: the page is a finished Dot (`/dots/<id>…`), where a new tab of an account that resumes its last Dot lands:
/// it never turns into a home page, so waiting for a composer there only burns the read's deadline.
pub(super) fn landed_on_a_dot(answer: &serde_json::Value) -> bool {
    let parsed: Option<serde_json::Value> = match answer {
        serde_json::Value::String(text) => serde_json::from_str(text).ok(),
        serde_json::Value::Object(_) => Some(answer.clone()),
        _ => None,
    };
    parsed.is_some_and(|v| {
        let path = v["path"].as_str().unwrap_or("");
        path.starts_with("/dots/") && path != "/dots/home" && v["rs"] == "complete"
    })
}

/// How long a finished Dot page is given to redirect before the wait gives up on it.
pub(super) const DOT_GRACE: Duration = Duration::from_millis(1500);

/// Pure: what the diag line says about the last answer when the wait gives up (printable ASCII, short).
pub(super) fn describe(answer: &serde_json::Value) -> String {
    answer.to_string().chars().filter(|c| c.is_ascii_graphic() || *c == ' ').take(160).collect()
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
            (json!({"path":"/","editor":true}), true),
            (json!({"path":"/chat","editor":true}), false),
        ] {
            assert_eq!(ready(&answer), expected, "{answer}");
        }
    }

    #[test]
    fn table_a_finished_dot_page_is_not_a_home_page_to_wait_for() {
        for (answer, expected) in [
            (json!(r#"{"path":"/dots/35ff~6b19","rs":"complete","form":false,"editor":false}"#), true),
            (json!({"path":"/dots/35ff~6b19","rs":"complete"}), true),
            (json!({"path":"/dots/35ff~6b19","rs":"loading"}), false),
            (json!({"path":"/dots/home","rs":"complete"}), false),
            (json!({"path":"/","rs":"complete"}), false),
            (json!({"path":"/chat","rs":"complete"}), false),
            (json!(null), false),
        ] {
            assert_eq!(landed_on_a_dot(&answer), expected, "{answer}");
        }
    }

    #[test]
    fn table_the_last_answer_is_described_short_and_printable() {
        assert_eq!(describe(&serde_json::json!(r#"{"path":"/","editor":false}"#)), r#""{\"path\":\"/\",\"editor\":false}""#);
        assert_eq!(describe(&serde_json::json!(null)), "null");
        assert!(describe(&serde_json::json!("x\n".repeat(400))).len() <= 160);
        assert!(!describe(&serde_json::json!("a\u{7}b")).contains('\u{7}'));
    }

    #[test]
    fn table_the_wait_is_short_steps_up_to_the_limit() {
        let ms = |d: Duration| d.as_millis() as u64;
        for (waited_ms, expected) in [(0, Some(250)), (ms(LIMIT) - 1, Some(250)), (ms(LIMIT), None), (ms(LIMIT) * 10, None)] {
            assert_eq!(pause(Duration::from_millis(waited_ms)), expected.map(Duration::from_millis), "{waited_ms}");
        }
    }
}
