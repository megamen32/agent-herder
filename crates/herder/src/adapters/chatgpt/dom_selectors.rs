//! The markup of the ChatGPT page that the page scripts look for, in one place. The site changed its message markup
//! (`[data-message-author-role]` gave way to `[data-user-message-bubble]` and `[data-chatgpt-assistant-response]`, live 24.12),
//! and a script that still named only the old one saw no turn at all. A script names a selector with a placeholder
//! (`__ASSISTANT_TURN__`), `fill` puts the selector in; the next change of the markup is a change here.

/// A turn of the assistant (old and new markup).
pub const ASSISTANT_TURN: &str = "[data-message-author-role=\"assistant\"],[data-chatgpt-assistant-response]";
/// A turn of the user.
pub const USER_TURN: &str = "[data-message-author-role=\"user\"],[data-user-message-bubble]";
/// The element that carries the id of a message.
pub const ID_HOLDER: &str = "[data-message-id],[data-dil-message-id]";

/// Pure: the script with the placeholders replaced by the selectors.
pub fn fill(source: &str) -> String {
    source
        .replace("__ASSISTANT_TURN__", ASSISTANT_TURN)
        .replace("__USER_TURN__", USER_TURN)
        .replace("__ID_HOLDER__", ID_HOLDER)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_selectors_know_both_markups_and_a_script_has_no_placeholder_left() {
        for selector in [ASSISTANT_TURN, USER_TURN] {
            assert!(selector.contains("data-message-author-role") && selector.matches(',').count() == 1);
        }
        assert!(ASSISTANT_TURN.contains("data-chatgpt-assistant-response") && USER_TURN.contains("data-user-message-bubble"));
        for source in [include_str!("answer-ready.js"), include_str!("cancel.js")] {
            let filled = fill(source);
            assert!(!filled.contains("__ASSISTANT_TURN__") && !filled.contains("__USER_TURN__") && !filled.contains("__ID_HOLDER__"));
        }
    }

    /// The scripts that must follow a change of the markup name their selectors through here: no literal of the old
    /// markup in them (the others, `read.js` and `handoff.js`, know the new markup themselves and are not listed).
    #[test]
    fn answer_ready_and_cancel_name_no_markup_themselves() {
        for (name, source) in [("answer-ready.js", include_str!("answer-ready.js")), ("cancel.js", include_str!("cancel.js"))] {
            assert!(!source.contains("data-message-author-role"), "{name} names the old markup itself");
        }
    }
}
