//! Ordinary user and secret requests. Native permission decisions use their own dispatcher.
mod resolution;
mod store;
pub use resolution::{
    accept_input, continuation, delivery_key, elicit, is_interactive, notice_answer,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
pub use store::Store;

pub type Result<T> = std::result::Result<T, &'static str>;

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
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Record {
    pub request_id: String,
    pub question: Question,
    pub status: String,
    pub resolution_ref: Option<String>,
    pub receipt: Option<Value>,
}
