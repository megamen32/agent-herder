//! GenUI handoff of the last assistant turn. The page only lists buttons; which
//! one is a continue-style handoff is decided here, and only that one is clicked.
use super::{ChatGptReadError, ChatGptReader};
use serde::Deserialize;
use serde_json::{Value, json};

pub const MAX_KEY: usize = 512;
const MAX_TEXT: usize = 200;
/// Dialog buttons that close the dialog instead of confirming the handoff.
const DISMISS_LABELS: [&str; 9] = [
    "Cancel",
    "Отмена",
    "Close",
    "Закрыть",
    "Back",
    "Назад",
    "Skip",
    "Пропустить",
    "Dismiss",
];

/// A GenUI button that ends the last assistant turn of a chat.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct Handoff {
    /// `["<assistant message id>","<button label>"]` as the page wrote it: one exact button of one turn.
    pub key: String,
    pub text: String,
    /// `continue` for a continue-style label; any other GenUI button is left to a human.
    pub kind: String,
}

/// One line of printable text: control characters and runs of spaces collapse,
/// and long text is cut. A handoff is reported even when its label is odd.
pub fn printable(text: &str, max: usize) -> String {
    text.split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max)
        .collect()
}

/// A continue-style button: the label starts with a "continue" verb and the
/// next character does not extend it (`Продолжить разработку PR 1`, `Continue`,
/// `Resume work`), unlike `Продолжение следует` or `ContinueX`.
pub fn is_continue_label(text: &str) -> bool {
    const HEADS: [&str; 7] = [
        "продолжить",
        "продолжай",
        "продолжи",
        "продолж",
        "continue",
        "resume",
        "keep going",
    ];
    let lower = text.trim_start().to_lowercase();
    HEADS
        .iter()
        .find_map(|head| lower.strip_prefix(head))
        .is_some_and(|rest| rest.chars().next().is_none_or(|c| !c.is_alphabetic()))
}

/// Classify one GenUI button. An unusable key or an unknown label only means
/// the human decides instead of a click; the button is never dropped.
pub fn classify(key: &str, text: &str) -> Handoff {
    let text = printable(text, MAX_TEXT);
    // Only the page's own exact key can name the button in a click.
    let kind = if !key.is_empty() && key.len() <= MAX_KEY && printable(key, MAX_KEY) == key && is_continue_label(&text) {
        "continue"
    } else {
        "other"
    };
    Handoff { key: printable(key, MAX_KEY), text, kind: kind.to_owned() }
}

/// The button Rust acts on: the last continue-style one, else the last GenUI
/// button, which a human decides about.
fn pick(buttons: impl IntoIterator<Item = Handoff>) -> Option<Handoff> {
    let buttons: Vec<Handoff> = buttons.into_iter().filter(|button| !button.text.is_empty()).collect();
    let last = buttons.last()?.clone();
    Some(buttons.into_iter().rev().find(|button| button.kind == "continue").unwrap_or(last))
}

/// The page's projection: `null` when the last turn is not a finished assistant
/// turn, else its GenUI buttons. `None` is a protocol error, `Some(None)` no handoff.
pub(crate) fn handoff(value: &Value) -> Option<Option<Handoff>> {
    match value {
        Value::Null => Some(None),
        Value::Array(buttons) => Some(pick(buttons.iter().filter_map(|button| {
            Some(classify(
                button.get("key")?.as_str()?,
                button.get("text")?.as_str()?,
            ))
        }))),
        _ => None,
    }
}

/// The page's own proof of a click attempt. It never repeats a click.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandoffClick {
    /// `confirmed` is `None` when no dialog opened, `false` when one the page
    /// does not recognize is still open.
    Clicked { confirmed: Option<bool> },
    /// The button is gone, or another caller just clicked it.
    NotClicked,
}

impl HandoffClick {
    fn parse(value: &Value) -> Result<Self, ChatGptReadError> {
        match (value["clicked"].as_bool(), &value["confirmed"]) {
            (Some(true), Value::Null) => Ok(Self::Clicked { confirmed: None }),
            (Some(true), Value::Bool(confirmed)) => Ok(Self::Clicked {
                confirmed: Some(*confirmed),
            }),
            (Some(false), Value::Null) => Ok(Self::NotClicked),
            _ => Err(ChatGptReadError::InvalidResponse),
        }
    }
}

impl ChatGptReader {
    /// Read-only, and only in a tab that already shows the conversation.
    pub async fn pending_handoff(&mut self, id: &str) -> Result<Option<Handoff>, ChatGptReadError> {
        super::native::check_id(id)?;
        if super::dots::is_session(id) {
            return Ok(None);
        }
        handoff(&self.native("handoff", json!({"id": id})).await?)
            .ok_or(ChatGptReadError::InvalidResponse)
    }

    /// One click on one exact pending button. The page refuses a second click
    /// on the same key, so an ambiguous transport outcome is never replayed here.
    pub async fn click_handoff(
        &mut self,
        id: &str,
        key: &str,
    ) -> Result<HandoffClick, ChatGptReadError> {
        super::native::check_id(id)?;
        if key.is_empty() || key.len() > MAX_KEY || key.chars().any(char::is_control) {
            return Err(ChatGptReadError::InvalidResponse);
        }
        HandoffClick::parse(
            &self
                .native(
                    "clickHandoff",
                    json!({"id": id, "key": key, "dismissLabels": DISMISS_LABELS}),
                )
                .await?,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ChatGptReadError::InvalidResponse;
    use HandoffClick::*;

    const ID: &str = "90e59d60-91ff-4635-a6a0-4c705558108f";
    const LABEL: &str = "Продолжить разработку PR 1";
    const KEY: &str = r#"["90e59d60-91ff-4635-a6a0-4c705558108f","Продолжить разработку PR 1"]"#;

    fn button(key: &str, text: &str) -> Value {
        json!({"key": key, "text": text, "messageId": ID})
    }

    #[test]
    fn continue_labels_start_with_a_continue_verb_and_nothing_else() {
        for (text, expected) in [
            ("Продолжить разработку PR 1", true),
            ("Продолжи задачу до конца", true),
            ("Продолжай.", true),
            ("  продолжить работу", true),
            ("ПРОДОЛЖИТЬ РАБОТУ", true),
            ("Continue", true),
            ("Continue with GPTAdmin", true),
            ("Resume work", true),
            ("Keep going (3/5)", true),
            ("Продолж", true),
            ("Продолжение следует", false),
            ("Продолжитьx", false),
            ("ContinueX", false),
            ("Открыть PR", false),
            ("Выполнить задачу до конца", false),
            ("", false),
            ("Restart", false),
        ] {
            assert_eq!(is_continue_label(text), expected, "{text:?}");
        }
    }

    #[test]
    fn odd_buttons_are_reported_for_a_human_and_never_dropped() {
        let handoff = |key: &str, text: &str, kind: &str| Handoff {
            key: key.into(),
            text: text.into(),
            kind: kind.into(),
        };
        let long = format!("Продолжить {}", "я".repeat(400));
        let long_key = format!("{KEY}{}", "k".repeat(600));
        let cut_key: String = long_key.chars().take(MAX_KEY).collect();
        for (name, key, text, expected) in [
            ("continue", KEY, LABEL, handoff(KEY, LABEL, "continue")),
            ("unknown label", KEY, "Открыть PR", handoff(KEY, "Открыть PR", "other")),
            ("control characters in label", KEY, "Продолжить\n\tразработку", handoff(KEY, "Продолжить разработку", "continue")),
            ("oversized label", KEY, &long, handoff(KEY, &long.chars().take(MAX_TEXT).collect::<String>(), "continue")),
            // A key Rust had to change no longer names the button on the page.
            ("oversized key", &long_key, "Продолжить", handoff(&cut_key, "Продолжить", "other")),
            ("control character in key", "[\"a\u{1}b\",\"Продолжить\"]", "Продолжить", handoff("[\"a b\",\"Продолжить\"]", "Продолжить", "other")),
            ("empty key", "", "Продолжить", handoff("", "Продолжить", "other")),
        ] {
            assert_eq!(classify(key, text), expected, "{name}");
        }
        assert_eq!(printable(" a\u{0}b \n c  d ", 10), "a b c d");
    }

    #[test]
    fn handoff_projection_prefers_the_last_continue_button_and_tolerates_garbage() {
        assert_eq!(handoff(&Value::Null), Some(None), "last turn is not a finished answer");
        assert_eq!(handoff(&json!([])), Some(None), "answer without GenUI");
        assert_eq!(handoff(&json!({"key": KEY})), None, "not a list");
        let other = button(r#"["m1","Открыть PR"]"#, "Открыть PR");
        let first = button(KEY, LABEL);
        let second = button(r#"["m1","Continue"]"#, "Continue");
        for (name, value, expected) in [
            ("one continue", json!([first]), classify(KEY, LABEL)),
            ("last continue wins", json!([first, second]), classify(r#"["m1","Continue"]"#, "Continue")),
            ("unknown button goes to a human", json!([other]), classify(r#"["m1","Открыть PR"]"#, "Открыть PR")),
            ("continue before an unknown button", json!([second, other]), classify(r#"["m1","Continue"]"#, "Continue")),
            ("garbage entries are skipped", json!([Value::Null, json!({"key": KEY}), json!({"text": "x"}), first]), classify(KEY, LABEL)),
            ("button without text is skipped", json!([button(KEY, " \u{1}"), other]), classify(r#"["m1","Открыть PR"]"#, "Открыть PR")),
        ] {
            assert_eq!(handoff(&value), Some(Some(expected)), "{name}");
        }
    }

    #[test]
    fn click_receipt_distinguishes_clicked_not_clicked_and_garbage() {
        for (name, value, expected) in [
            ("clicked without dialog", json!({"clicked": true, "confirmed": null}), Ok(Clicked { confirmed: None })),
            ("clicked and confirmed", json!({"clicked": true, "confirmed": true}), Ok(Clicked { confirmed: Some(true) })),
            ("clicked, dialog left open", json!({"clicked": true, "confirmed": false}), Ok(Clicked { confirmed: Some(false) })),
            ("already clicked", json!({"clicked": false, "reason": "already_clicked"}), Ok(NotClicked)),
            ("button gone", json!({"clicked": false, "reason": "missing"}), Ok(NotClicked)),
            ("no click proof", json!({"reason": "missing"}), Err(InvalidResponse)),
            ("string click proof", json!({"clicked": "true"}), Err(InvalidResponse)),
            ("not clicked with a dialog", json!({"clicked": false, "confirmed": true}), Err(InvalidResponse)),
        ] {
            assert_eq!(HandoffClick::parse(&value), expected, "{name}");
        }
    }
}
