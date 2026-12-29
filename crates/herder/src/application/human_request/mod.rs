//! Ordinary user and secret requests. Native permission decisions use their own dispatcher.
pub mod escalation;
pub mod choices;
pub use choices::{Choice, ChoiceInput, Choices};
mod resolution;
pub(crate) use resolution::{provider_reader, provider_endpoint};
mod store;
pub use resolution::{
    accept_input, continuation, delivery_key, elicit, is_interactive, notice_answer,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
pub use store::Store;

pub type Result<T> = std::result::Result<T, &'static str>;

impl Question {
    /// Filed by herder's own machinery (which chat a first message went to, a
    /// handover nobody confirmed), not asked by an agent: the chat it belongs to
    /// deals with it, so the owner's inbox does not list it.
    pub fn is_service_note(&self, creation_key: &str) -> bool {
        creation_key.starts_with("limit-handoff:")
            || self.incident_ref.as_deref().is_some_and(|s| s.starts_with("chatgpt-binding:"))
    }
}

pub fn binding_question(candidate: &Value, input: &str) -> Option<Question> {
    let route = candidate["route"].as_str();
    let text = candidate["text"].as_str()?;
    let text = if text.is_empty() {
        "[вложение без текста]"
    } else {
        text
    };
    let digest = candidate["digest"].as_str()?;
    let preview: String = text.chars().take(850).collect();
    let suffix = if preview == text { "" } else { "…" };
    Some(Question {
        kind: Kind::User,
        incident_ref: Some(format!("chatgpt-binding:{digest}:{input}")),
        choices: Choices::default(),
        question: match route {
            Some(route) => format!(
                "Привязать сообщение к https://chatgpt.com/c/{route}? Ответьте «Да» или «Нет». Текст сообщения: {preview}{suffix}"
            ),
            None => format!(
                "Не вижу адрес чата. Откройте нужный разговор в исходной вкладке. Проверить его ещё раз? Ответьте «Да» или «Нет». Текст сообщения: {preview}{suffix}"
            ),
        },
    })
}

/// An unverified destination needs permission when there is no candidate or
/// the transport cannot recover a receipt. Never grant access by guessing.
pub fn binding_needs_owner(candidate: &Value) -> bool {
    use escalation::{Decision, Risk, policy};
    if candidate["bound"] == true
        || candidate["recovery"] == true
        || !candidate["digest"].is_string()
    {
        return false;
    }
    let risk = if candidate["extension"] == true || !candidate["route"].is_string() {
        Risk::Permission
    } else {
        Risk::Routine
    };
    policy(risk) == Decision::Ask
}

#[test]
fn a_fresh_send_asks_only_about_an_unbound_visible_candidate() {
    use serde_json::json;
    assert!(!binding_needs_owner(
        &json!({"bound":true,"route":"r","message":"m"})
    ));
    assert!(!binding_needs_owner(
        &json!({"digest":"unseen","text":"t","recovery":true})
    ));
    assert!(binding_needs_owner(&json!({"digest":"unseen","text":"t"})));
    assert!(!binding_needs_owner(&json!({})));
    assert!(!binding_needs_owner(
        &json!({"route":"r","text":"t","digest":"abc"})
    ));
    assert!(binding_needs_owner(
        &json!({"route":"r","digest":"abc","extension":true})
    ));
}

pub fn binding_answer(answer: &str) -> Result<bool> {
    match answer.trim().to_lowercase().as_str() {
        "да" | "yes" => Ok(true),
        "нет" | "no" => Ok(false),
        _ => Err("explicit_confirmation_required"),
    }
}

#[test]
fn binding_requires_an_explicit_answer() {
    let missing = serde_json::json!({"text":"первое сообщение","digest":"unseen"});
    let q = binding_question(&missing, "input").unwrap();
    assert!(q.question.contains("первое сообщение") && !q.question.contains("https://"));
    assert_eq!(binding_answer(" Да "), Ok(true));
    assert_eq!(binding_answer("Нет"), Ok(false));
    assert!(binding_answer("да, но другой чат").is_err());
    let q = binding_question(
        &serde_json::json!({"route":"abc","text":"💡".repeat(2000),"digest":"hash"}),
        "key",
    )
    .unwrap();
    assert!(q.question.contains("/c/abc") && q.question.len() < 4096);
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Default,
)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    #[default]
    User,
    Secret,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scope {
    pub principal: String,
    pub generation: String,
    pub instance: String,
    pub session_ref: String,
    pub native_session_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    pub kind: Kind,
    pub question: String,
    pub incident_ref: Option<String>,
    /// Options the owner may press; empty for a plain question.
    #[serde(default, skip_serializing_if = "Choices::is_plain")]
    pub choices: Choices,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Record {
    pub request_id: String,
    pub question: Question,
    pub status: String,
    pub resolution_ref: Option<String>,
    /// The owner's own answer from the inbox, kept in a column only herder
    /// writes: an agent's resolution_ref can never read as the owner's word.
    #[serde(default)]
    pub owner_answer: Option<String>,
    pub receipt: Option<Value>,
}
