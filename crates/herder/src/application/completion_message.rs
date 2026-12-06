//! Plain text shared by native and remote parent sinks.
use super::scoped_stop::watchlist::excerpt;

/// One message per finished child turn. The parent addresses the child by
/// session_ref through Herder and by native id in its own tools.
pub fn render(
    session_ref: &str,
    native_id: &str,
    title: Option<&str>,
    status: &str,
    assistant: Option<&str>,
    cause: Option<&str>,
) -> String {
    let field = |value: &str, limit| {
        let short = excerpt(value.trim(), limit);
        short.replace(char::is_control, " ")
    };
    let mut message = format!(
        "[Herder] Child {} (native {}",
        field(session_ref, 160),
        field(native_id, 160)
    );
    if let Some(title) = title.filter(|s| !s.trim().is_empty()) {
        message.push_str(&format!("; {}", field(title, 96)));
    }
    message.push_str(&format!(") finished this turn: {}", field(status, 32)));
    if let Some(cause) = cause {
        message.push_str(&format!(" [{}]", field(cause, 48)));
    }
    if let Some(text) = assistant.filter(|s| !s.trim().is_empty()) {
        message.push_str(&format!("\nLast assistant message: {}", field(text, 480)));
    }
    message
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parent_message_names_both_ids_preserves_cause_and_bounds_unicode_excerpt() {
        let message = render(
            "session:child-1",
            "native-1",
            Some("Probe"),
            "failed",
            Some(&"Ошибка\n".repeat(1000)),
            Some("model_unavailable"),
        );
        assert!(message.starts_with(
            "[Herder] Child session:child-1 (native native-1; Probe) finished this turn: failed [model_unavailable]"
        ));
        assert!(message.ends_with('…'));
        assert!(message.len() <= 1100);
        assert_eq!(message.lines().count(), 2);
        assert_eq!(
            render("session:a", "native-a", None, "needs_input", None, None),
            "[Herder] Child session:a (native native-a) finished this turn: needs_input"
        );
    }
}
