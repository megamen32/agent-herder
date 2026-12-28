use super::*;
pub(super) fn absent_or_null(object: &Value, field: &str) -> bool {
    object.get(field).is_none_or(Value::is_null)
}

pub(super) fn required_string<'a>(object: &'a Value, field: &str) -> Option<&'a str> {
    object[field].as_str().filter(|value| valid_id(value))
}

pub(super) fn valid_id(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 4096
}

pub(super) fn recovery_deadline(timeout: Duration) -> Result<Instant, ReadError> {
    Instant::now()
        .checked_add(timeout)
        .ok_or_else(|| ReadError("Codex recovery timeout is invalid".into()))
}

pub(super) fn remaining_time(deadline: Instant) -> Result<Duration, ReadError> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        Err(ReadError("Codex recovery deadline elapsed".into()))
    } else {
        Ok(remaining)
    }
}

pub(super) fn read_rpc(
    connection: &mut CodexConnection,
    method: &str,
    params: Value,
    deadline: Instant,
) -> Result<Value, ReadError> {
    connection
        .request(method, params, remaining_time(deadline)?)
        .map_err(|error| ReadError(error.to_string()))
}

pub(super) fn not_sent(reason: &str) -> SubmitError {
    SubmitError::DefinitelyNotSent {
        reason: reason.into(),
    }
}

pub(super) fn read_refusal(error: ReadError) -> SubmitError {
    SubmitError::DefinitelyNotSent { reason: error.0 }
}
