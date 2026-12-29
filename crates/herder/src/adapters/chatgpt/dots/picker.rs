//! A Dot's own question picker (`user_message.ask_question`): a question and ordered short options; the person
//! presses one (answered as a zero-based index) or types. Pure: decided over the room messages the page loaded.
//!
//! The wire shape is a stand-in until a live room shows one (no picker was in the reachable history on
//! 29.12.2026): the Dot's message carries `content.ask_question = {question, options}` (options: strings or
//! `{label}`), an answer is either `ask_question.selected_index` on that message or a later message of the
//! person with `content.ask_question_response = {message_id, selected_index}`. Typed text of the person closes
//! the newest open picker before it. Anything else leaves a picker open: never a guessed answer.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

const MAX_OPTIONS: usize = 6;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Picker {
    pub question: String,
    pub options: Vec<String>,
    /// No answer seen yet.
    pub open: bool,
    /// The pressed option, when the room names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chosen: Option<usize>,
}

fn bounded(text: &str, limit: usize) -> Option<&str> {
    let text = text.trim();
    (!text.is_empty() && text.len() <= limit && !text.chars().any(char::is_control)).then_some(text)
}

fn options(value: &Value) -> Option<Vec<String>> {
    let list = value.as_array().filter(|list| (1..=MAX_OPTIONS).contains(&list.len()))?;
    let labels = list.iter()
        .map(|o| o.as_str().or_else(|| o["label"].as_str()).and_then(|l| bounded(l, 256)).map(str::to_owned))
        .collect::<Option<Vec<_>>>()?;
    let unique: std::collections::BTreeSet<_> = labels.iter().collect();
    (unique.len() == labels.len()).then_some(labels)
}

fn index(value: &Value, picker: &Picker) -> Option<usize> {
    value.as_u64().map(|i| i as usize).filter(|i| *i < picker.options.len())
}

/// The picker a room message carries, as the Dot asked it.
pub fn picker_of(item: &Value) -> Option<Picker> {
    let ask = &item["content"]["ask_question"];
    let question = ask["question"].as_str().or_else(|| ask["text"].as_str()).and_then(|q| bounded(q, 4096))?;
    let mut picker = Picker { question: question.to_owned(), options: options(&ask["options"])?, open: true, chosen: None };
    picker.chosen = index(&ask["selected_index"], &picker);
    picker.open = picker.chosen.is_none();
    Some(picker)
}

/// Every picker of a room page (oldest first, as the endpoint answers) by message id, with what answered it.
/// `own` is the person's `account_user_id`: only the Dot asks, only the person answers.
pub fn pickers(items: &[Value], own: &str) -> BTreeMap<String, Picker> {
    let mut found: BTreeMap<String, Picker> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();
    for item in items.iter().filter(|item| item["deleted_at"].is_null()) {
        let Some(id) = item["id"].as_str().filter(|id| !id.is_empty()) else { continue };
        let mine = item["account_user_id"].as_str() == Some(own);
        if !mine {
            if let Some(picker) = picker_of(item) {
                order.push(id.to_owned());
                found.insert(id.to_owned(), picker);
            }
            continue;
        }
        let response = &item["content"]["ask_question_response"];
        if let Some(target) = response["message_id"].as_str() {
            if let Some(picker) = found.get_mut(target).filter(|p| p.open)
                && let Some(chosen) = index(&response["selected_index"], picker)
            {
                picker.open = false;
                picker.chosen = Some(chosen);
            }
        } else if item["content"]["text"].as_str().and_then(|t| bounded(t, usize::MAX)).is_some()
            && let Some(newest) = order.iter().rev().find(|id| found[*id].open)
        {
            found.get_mut(newest).expect("listed").open = false;
        }
    }
    found
}

#[cfg(test)]
#[path = "picker_tests.rs"]
mod tests;
