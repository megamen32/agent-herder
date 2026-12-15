//! GenUI handoff of the last assistant turn: observe it, then click it once.
use super::native::{check_id, native_id};
use super::{ChatGptReadError, ChatGptReader};
use serde::Deserialize;
use serde_json::{Value, json};

/// A model-authored button that ends the last assistant turn of a chat.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct Handoff {
    /// `["<assistant message id>","<button label>"]`: one exact button of one turn.
    pub key: String,
    pub text: String,
    /// `continue` for a continue-style label; any other GenUI button is left to a human.
    pub kind: String,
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

fn handoff_key(id: Option<&str>, text: &str) -> String {
    serde_json::to_string(&json!([id, text])).expect("two strings always serialize")
}

fn clean(value: &str, max: usize) -> bool {
    !value.is_empty() && value.len() <= max && !value.chars().any(char::is_control)
}

/// Accept only a projection whose key names exactly this message and label.
pub(crate) fn handoff(value: &Value) -> Option<Handoff> {
    let text = value["text"].as_str().filter(|text| clean(text, 200))?;
    let id = match &value["messageId"] {
        Value::Null => None,
        Value::String(id) if native_id(id) => Some(id.as_str()),
        _ => return None,
    };
    let key = value["key"].as_str().filter(|key| clean(key, 512))?;
    (key == handoff_key(id, text)).then_some(Handoff {
        key: key.to_owned(),
        text: text.to_owned(),
        kind: if value["kind"] == "continue" {
            "continue"
        } else {
            "other"
        }
        .to_owned(),
    })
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
        check_id(id)?;
        match self.native("handoff", json!({"id": id})).await? {
            Value::Null => Ok(None),
            value => handoff(&value)
                .map(Some)
                .ok_or(ChatGptReadError::InvalidResponse),
        }
    }

    /// One click on one exact pending button. The page refuses a second click
    /// on the same key, so an ambiguous transport outcome is never replayed here.
    pub async fn click_handoff(
        &mut self,
        id: &str,
        key: &str,
    ) -> Result<HandoffClick, ChatGptReadError> {
        check_id(id)?;
        if !clean(key, 512) {
            return Err(ChatGptReadError::InvalidResponse);
        }
        HandoffClick::parse(
            &self
                .native("clickHandoff", json!({"id": id, "key": key}))
                .await?,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "90e59d60-91ff-4635-a6a0-4c705558108f";

    fn page(kind: &str) -> Value {
        json!({"key": handoff_key(Some(ID), "Продолжить разработку PR 1"),
            "text": "Продолжить разработку PR 1", "kind": kind, "messageId": ID, "clicked": false})
    }

    #[test]
    fn handoff_projection_is_accepted_only_when_its_key_names_this_button() {
        let expected = |kind: &str| Handoff {
            key: handoff_key(Some(ID), "Продолжить разработку PR 1"),
            text: "Продолжить разработку PR 1".into(),
            kind: kind.into(),
        };
        for (name, value, expected) in [
            ("continue", page("continue"), Some(expected("continue"))),
            ("unknown label", page("button"), Some(expected("other"))),
            ("no message id", {
                let mut value = page("continue");
                value["messageId"] = Value::Null;
                value["key"] = json!(handoff_key(None, "Продолжить разработку PR 1"));
                value
            }, Some(Handoff {
                key: handoff_key(None, "Продолжить разработку PR 1"),
                text: "Продолжить разработку PR 1".into(),
                kind: "continue".into(),
            })),
            ("key from another label", {
                let mut value = page("continue");
                value["text"] = json!("Другая кнопка");
                value
            }, None),
            ("key from another message", {
                let mut value = page("continue");
                value["messageId"] = json!("8f52170a-1111-4111-8111-111111111111");
                value
            }, None),
            ("empty label", {
                let mut value = page("continue");
                value["text"] = json!("");
                value["key"] = json!(handoff_key(Some(ID), ""));
                value
            }, None),
            ("control character in label", {
                let mut value = page("continue");
                value["text"] = json!("Продолжить\nразработку");
                value["key"] = json!(handoff_key(Some(ID), "Продолжить\nразработку"));
                value
            }, None),
            ("oversized label", {
                let mut value = page("continue");
                value["text"] = json!("я".repeat(201));
                value["key"] = json!(handoff_key(Some(ID), &"я".repeat(201)));
                value
            }, None),
            ("malformed message id", {
                let mut value = page("continue");
                value["messageId"] = json!("../etc");
                value["key"] = json!(handoff_key(Some("../etc"), "Продолжить разработку PR 1"));
                value
            }, None),
            ("null key", {
                let mut value = page("continue");
                value["key"] = Value::Null;
                value
            }, None),
            ("missing key", {
                let mut value = page("continue");
                value.as_object_mut().unwrap().remove("key");
                value
            }, None),
        ] {
            assert_eq!(handoff(&value), expected, "{name}");
        }
    }

    #[test]
    fn click_receipt_distinguishes_clicked_not_clicked_and_garbage() {
        use ChatGptReadError::InvalidResponse;
        use HandoffClick::*;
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
