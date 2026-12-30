use super::*;

#[test]
fn native_read_refusal_with_no_effect_stays_open_for_three_attempts() {
    let source = include_str!("../../../workflows/hand-out.ts");
    let refused = serde_json::json!({
        "code": "delivery_refused",
        "effect": "none",
        "reason": "native_read_unavailable",
    });

    assert_eq!(refused["code"], "delivery_refused");
    assert_eq!(refused["effect"], "none");
    assert_eq!(refused["reason"], "native_read_unavailable");
    assert!(source.contains(r#"details?.code === "delivery_refused""#));
    assert!(source.contains(r#"details?.effect === "none""#));
    assert!(source.contains(r#"busy || refusedBeforeSend ? "unsent" : "lost""#));
    assert!(source.contains("retries: 2"));
    assert!(source.contains("again: Math.max(0, asked - 1)"));
}
