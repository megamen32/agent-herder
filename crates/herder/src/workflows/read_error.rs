use super::*;

/// Read-only observation of a pending native question, not a delivery admission.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct NativeQuestion {
    pub form_id: String,
    pub field_key: String,
    pub message_id: String,
    pub tool_id: String,
    pub question: ChildQuestion,
}

/// Identity of a successful answer to the bound OpenCode prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct OpenCodeAnswerModel {
    pub model: String,
    pub completed_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AskObservation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opencode_answer_model: Option<OpenCodeAnswerModel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_question: Option<NativeQuestion>,
    pub activity: Option<String>,
    pub last_assistant: Option<String>,
    pub terminal_turn: bool,
    pub outcome: Result<Option<WorkflowCompletion>, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_error: Option<WorkflowReadError>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowReadError {
    ConnectionUnavailable,
    Timeout,
    RateLimited,
    ServiceUnavailable,
    Unauthorized,
    InvalidResponse,
    RequestRejected,
    SessionMissing,
}

impl WorkflowReadError {
    pub fn code(self) -> &'static str {
        match self {
            Self::ConnectionUnavailable => "source_unavailable",
            Self::Timeout => "owner_read_timeout",
            Self::RateLimited => "rate_limited",
            Self::ServiceUnavailable => "service_unavailable",
            Self::Unauthorized => "unauthorized",
            Self::InvalidResponse => "invalid_response",
            Self::RequestRejected => "request_rejected",
            Self::SessionMissing => "session_missing",
        }
    }

    pub fn summary(self) -> &'static str {
        match self {
            Self::ConnectionUnavailable => "Codex read connection unavailable",
            Self::Timeout => "Codex read timed out",
            Self::RateLimited => "Codex read rate limited (429)",
            Self::ServiceUnavailable => "Codex read service unavailable",
            Self::Unauthorized => "Codex read unauthorized",
            Self::InvalidResponse => "Codex read returned an invalid response",
            Self::RequestRejected => "Codex read request was rejected",
            Self::SessionMissing => "Codex thread not found",
        }
    }

    pub(crate) fn retryable(self) -> bool {
        matches!(
            self,
            Self::ConnectionUnavailable
                | Self::Timeout
                | Self::RateLimited
                | Self::ServiceUnavailable
        )
    }
}

pub(crate) fn workflow_read_error_code(code: Option<&str>) -> Option<WorkflowReadError> {
    match code {
        Some("owner_read_timeout" | "owner_read_cooling_down") => Some(WorkflowReadError::Timeout),
        Some("source_unavailable" | "owner_busy" | "owner_execution_unavailable" | "owner_adapter_unavailable") => {
            Some(WorkflowReadError::ConnectionUnavailable)
        }
        Some("rate_limited") => Some(WorkflowReadError::RateLimited),
        Some("service_unavailable") => Some(WorkflowReadError::ServiceUnavailable),
        Some("unauthorized") => Some(WorkflowReadError::Unauthorized),
        Some("invalid_response") => Some(WorkflowReadError::InvalidResponse),
        Some("request_rejected") => Some(WorkflowReadError::RequestRejected),
        Some("session_missing") => Some(WorkflowReadError::SessionMissing),
        _ => None,
    }
}

/// Pure: why a read of a child on another owner failed. The owner answers `source_unavailable` for every refused
/// read and names the real reason in `error`; a rate limit (its per-chat read gap or a 429 cooldown) is not a
/// lost connection.
pub(crate) fn remote_read_error(messages: &Value) -> Option<WorkflowReadError> {
    match messages["error"].as_str() {
        Some("rate_limited") => Some(WorkflowReadError::RateLimited),
        _ => workflow_read_error_code(messages["code"].as_str()),
    }
}

pub fn workflow_read_error(error: impl Into<WorkflowReadError>) -> WorkflowReadError {
    error.into()
}

impl From<crate::domain::adapter::ReadError> for WorkflowReadError {
    fn from(error: crate::domain::adapter::ReadError) -> Self {
        match error
            .0
            .strip_prefix("OpenCode message history returned HTTP ")
            .and_then(|code| code.parse::<u16>().ok())
        {
            Some(401 | 403) => Self::Unauthorized,
            Some(404 | 410) => Self::SessionMissing,
            Some(429) => Self::RateLimited,
            Some(500..=599) => Self::ServiceUnavailable,
            Some(_) => Self::RequestRejected,
            None if error.0.contains("rejected the configured identity") => Self::Unauthorized,
            None if error.0.contains("timed out") => Self::Timeout,
            None if error.0.contains("decoding response body") => Self::InvalidResponse,
            None => Self::ConnectionUnavailable,
        }
    }
}

impl From<crate::adapters::codex::read::CodexReadError> for WorkflowReadError {
    fn from(error: crate::adapters::codex::read::CodexReadError) -> Self {
        use crate::adapters::codex::{
            connection::{OpenError, RpcError},
            read::CodexReadError,
        };

        match error {
            CodexReadError::Rpc(RpcError::Timeout { .. }) | CodexReadError::ReceiptDeadline => {
                WorkflowReadError::Timeout
            }
            CodexReadError::Rpc(RpcError::Remote { code, message, .. }) => match code {
                Some(401 | 403) => WorkflowReadError::Unauthorized,
                Some(404 | 410) => WorkflowReadError::SessionMissing,
                Some(429) => WorkflowReadError::RateLimited,
                Some(500..=599) => WorkflowReadError::ServiceUnavailable,
                Some(-32600 | -32602)
                    if message.starts_with("thread not found:")
                        || message.starts_with("thread is archived:") =>
                {
                    WorkflowReadError::SessionMissing
                }
                _ => WorkflowReadError::RequestRejected,
            },
            CodexReadError::Rpc(
                RpcError::NotRunning
                | RpcError::Process(_)
                | RpcError::Disconnected { .. }
                | RpcError::Read { .. }
                | RpcError::Write { .. }
                | RpcError::NotificationWrite { .. },
            )
            | CodexReadError::Open(
                OpenError::Socket { .. }
                | OpenError::Proxy(_)
                | OpenError::Spawn(_)
                | OpenError::PipeUnavailable(_),
            ) => WorkflowReadError::ConnectionUnavailable,
            _ => WorkflowReadError::InvalidResponse,
        }
    }
}

impl Default for AskObservation {
    fn default() -> Self {
        Self {
            opencode_answer_model: None,
            native_question: None,
            activity: None,
            last_assistant: None,
            terminal_turn: false,
            outcome: Ok(None),
            read_error: None,
        }
    }
}

/// How long a run of failed reads of one ask is retried before the ask itself fails. A child on another owner is
/// read through that owner's serial runner, which refuses reads while it sends or inside its per-chat read gap (a
/// minute): a window of the ask's own 30 s ran out inside one gap and failed asks whose chat had answered
/// (`Codex read connection unavailable` for an autopilot ask to a maha role chat, 22.12).
pub(crate) fn read_retry_window_ms(timeout_ms: Option<u64>, remote: bool) -> u64 {
    const OWNER_RUNNER_MS: u64 = 300_000;
    let own = timeout_ms.unwrap_or(30_000);
    if remote { own.max(OWNER_RUNNER_MS) } else { own }
}

#[cfg(test)]
mod remote_read_error_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn table_a_refused_remote_read_is_named_by_its_reason() {
        for (messages, expected) in [
            (json!({"code": "source_unavailable", "error": "rate_limited"}), Some(WorkflowReadError::RateLimited)),
            (json!({"code": "source_unavailable"}), Some(WorkflowReadError::ConnectionUnavailable)),
            (json!({"code": "owner_adapter_unavailable"}), Some(WorkflowReadError::ConnectionUnavailable)),
            (json!({"code": "source_unavailable", "error": "other"}), Some(WorkflowReadError::ConnectionUnavailable)),
            (json!({"code": "owner_read_timeout"}), Some(WorkflowReadError::Timeout)),
            (json!({"page": {"messages": []}}), None),
        ] {
            assert_eq!(remote_read_error(&messages), expected, "{messages}");
        }
    }
}

#[cfg(test)]
mod retry_window_tests {
    use super::*;

    #[test]
    fn table_a_child_on_another_owner_is_read_for_five_minutes_before_the_ask_fails() {
        for (timeout, remote, expected) in [
            (None, false, 30_000),
            (Some(10_000), false, 10_000),
            (Some(600_000), false, 600_000),
            (None, true, 300_000),
            (Some(10_000), true, 300_000),
            (Some(900_000), true, 900_000),
        ] {
            assert_eq!(read_retry_window_ms(timeout, remote), expected, "{timeout:?} {remote}");
        }
    }
}
