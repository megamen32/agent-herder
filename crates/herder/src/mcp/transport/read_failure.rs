use super::{CallToolResult, Duration, json};

#[test]
fn reply_reports_stage_and_rounds_delays_up() {
    for (code, owner, nanos, stage, error, ms) in [
        ("owner_queue_full", None, 0, "queue", "full", 0),
        ("owner_queue_timeout", Some("a"), 1, "queue", "timeout", 1),
        (
            "owner_read_timeout",
            Some("b"),
            1_000_000,
            "owner",
            "timeout",
            1,
        ),
        (
            "owner_read_cooling_down",
            Some("c"),
            1_000_001,
            "owner",
            "cooling_down",
            2,
        ),
    ] {
        let d = reply(owner, code, Duration::from_nanos(nanos), "fixture_operation")
            .structured_content
            .unwrap();
        assert_eq!(d["code"], code);
        assert_eq!(d["owner"], json!(owner));
        assert_eq!(d["stage"], stage);
        assert_eq!(d["error"], error);
        assert_eq!(d["retry_after_ms"], ms);
        assert_eq!(d["effect"], "none");
    }
}

pub(super) fn reply(
    owner: Option<&str>,
    code: &str,
    delay: Duration,
    operation: &str,
) -> CallToolResult {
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
        "code":code, "owner":owner, "stage":stage, "error":error, "operation":operation, "effect":"none",
        "retry_after_ms":delay.as_nanos().div_ceil(1_000_000), "message":message,
    }))
}
