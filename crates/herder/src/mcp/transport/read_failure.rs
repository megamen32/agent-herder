use super::{CallToolResult, Duration, json};

pub(super) fn reply(owner: Option<&str>, code: &str, delay: Duration) -> CallToolResult {
    let (stage, error, message) = match code {
        "owner_queue_full" => ("queue", "full", "Owner queue is full"),
        "owner_queue_timeout" => ("queue", "timeout", "Timed out waiting for an owner slot"),
        "owner_read_cooling_down" => ("owner", "cooling_down", "Owner reads are cooling down"),
        _ => (
            "owner",
            "timeout",
            "Owner read exceeded its response deadline",
        ),
    };
    CallToolResult::structured_error(json!({
        "code":code, "owner":owner, "stage":stage, "error":error, "effect":"none",
        "retry_after_ms":delay.as_nanos().div_ceil(1_000_000), "message":message,
    }))
}
