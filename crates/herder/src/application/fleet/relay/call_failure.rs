use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RelayCallFailure {
    BeforeAdmission(&'static str),
    OutcomeUnknown(&'static str),
}

impl RelayCallFailure {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::BeforeAdmission(code) | Self::OutcomeUnknown(code) => code,
        }
    }
}

pub(super) fn relay_call_failure(
    submitted: bool,
    exec_rejected: bool,
    code: &'static str,
) -> RelayCallFailure {
    if submitted && !exec_rejected {
        RelayCallFailure::OutcomeUnknown(code)
    } else {
        RelayCallFailure::BeforeAdmission(code)
    }
}

pub(super) fn confirms_exec_rejection(request: &Value, response: &Value) -> bool {
    request["jsonrpc"] == "2.0"
        && request["method"] == "tools/call"
        && request.pointer("/params/name").and_then(Value::as_str) == Some("exec")
        && request["id"].as_u64().is_some()
        && response["jsonrpc"] == "2.0"
        && response["id"] == request["id"]
        && response.get("result").is_none()
        && response.pointer("/error/code").and_then(Value::as_i64) == Some(-32601)
        && response
            .pointer("/error/message")
            .and_then(Value::as_str)
            .is_some()
}
