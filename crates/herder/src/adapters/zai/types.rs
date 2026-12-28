//! Z.ai public value types: roles, normalized messages and read/send error kinds.
use super::*;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedMessage {
    pub id: String,
    pub role: Role,
    pub text: String,
    pub attachments: Vec<BrowserFile>,
    /// Provider timestamp kept in its original numeric unit.
    pub timestamp: Option<u64>,
    pub model: Option<String>,
}

/// Stable address returned by Z.ai's first native chat-list page.
/// The adapter exposes only the provider chat ID because other list fields
/// have not been captured in the accepted provider evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZaiChatRef {
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NormalizeError {
    InvalidPayload,
    ChatMismatch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ZaiReadError {
    Cdp(CdpError),
    TargetCreate(CdpCreateError),
    WrongOrigin,
    AccountMismatch,
    ProviderStatus(u16),
    InvalidResponse,
    Normalize(NormalizeError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ZaiSendError {
    Cdp(CdpError),
    Read(ZaiReadError),
    Preflight,
    InputNotAccepted,
    SendNotReady,
    InvalidInput,
    ResponseNotObserved { chat_id: Option<String> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZaiSendReceipt {
    pub chat_id: String,
    pub expected_response_seen: bool,
}
