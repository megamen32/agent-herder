use super::native_exec::{ExecError, ExecJournal, options_hash};
use serde_json::json;

#[test]
fn receipt_hash_and_guest_responses_are_stable() {
    let args = json!({});
    assert_eq!(
        options_hash(&args),
        "44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a"
    );
    let receipt = ExecJournal::failed(options_hash(&args), ExecError::new("denied", "no"));
    assert_eq!(
        receipt.guest_response(&args),
        json!({"done":true,"ok":false,"error":{"code":"denied","message":"no"},"resolutionOrder":0})
    );
    assert_eq!(
        receipt.guest_response(&json!({"changed":true}))["error"]["code"],
        "exec_idempotency_conflict"
    );
}
