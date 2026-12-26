use super::*;
#[derive(Debug)]
pub enum CodexReadError {
    Open(OpenError),
    Rpc(RpcError),
    ProfilePath(std::io::Error),
    ProfileMismatch { expected: PathBuf, observed: String },
    InvalidThreadList(String),
    InvalidReceipt(&'static str),
    ReceiptDeadline,
}

impl std::fmt::Display for CodexReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Open(error) => write!(f, "could not open Codex profile: {error}"),
            Self::Rpc(error) => write!(f, "Codex app-server read failed: {error}"),
            Self::ProfilePath(error) => write!(f, "could not resolve Codex profile path: {error}"),
            Self::ProfileMismatch { expected, observed } => write!(
                f,
                "Codex app-server opened a different profile: expected {}, observed {observed}",
                expected.display()
            ),
            Self::InvalidThreadList(message) => {
                write!(f, "invalid Codex thread/list response: {message}")
            }
            Self::InvalidReceipt(message) => f.write_str(message),
            Self::ReceiptDeadline => f.write_str("Codex receipt deadline elapsed"),
        }
    }
}

impl std::error::Error for CodexReadError {}

impl From<OpenError> for CodexReadError {
    fn from(value: OpenError) -> Self {
        Self::Open(value)
    }
}

impl From<RpcError> for CodexReadError {
    fn from(value: RpcError) -> Self {
        Self::Rpc(value)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NativeThread {
    /// Codex's stable native thread/session address.
    pub id: String,
    pub cwd: Option<String>,
    pub status: Option<Value>,
    /// Native last-activity time in Unix seconds.
    #[serde(skip)]
    pub updated_at: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NativeThreadPage {
    pub data: Vec<NativeThread>,
    pub next_cursor: Option<String>,
    pub backwards_cursor: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum NativeMessageRole {
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NativeMessage {
    pub id: String,
    pub role: NativeMessageRole,
    pub text: Option<String>,
    /// Native turn containing this item, as returned by `thread/items/list`.
    pub turn_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NativeMessagePage {
    pub data: Vec<NativeMessage>,
    pub next_cursor: Option<String>,
    pub backwards_cursor: Option<String>,
    /// Last raw turn in one complete ascending native item page, before
    /// filtering out non-message items. Internal display evidence only.
    #[serde(skip)]
    pub(crate) complete_ascending_tail_turn: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, serde::Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ItemSortDirection {
    #[default]
    Asc,
    Desc,
}

// Only pagination progress survives a receipt deadline. The next attempt reads
// the native head and the exact receipt page again before observing any items.
pub(in crate::adapters::codex) struct ReceiptCursor {
    pub(in crate::adapters::codex) head_page: Value,
    pub(in crate::adapters::codex) next: String,
    pub(in crate::adapters::codex) seen_cursors: HashSet<String>,
    pub(in crate::adapters::codex) seen_turns: HashSet<String>,
}
