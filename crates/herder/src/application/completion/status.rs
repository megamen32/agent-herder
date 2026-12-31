use super::*;

// Add a user-facing projection without replacing the authoritative raw state.
fn outcome(mut row: Value) -> Value {
    let state = match row["state"].as_str() {
        Some("acked") => "delivered",
        Some(expiry::EXPIRED) => expiry::EXPIRED,
        Some("failed") => "failed",
        Some("unknown") => "unknown",
        Some("sent") => "in_flight",
        Some("queued") if row["attempts"] != 0 => "retrying",
        Some("queued") => "waiting",
        _ => "unknown",
    };
    if matches!(state, "failed" | "unknown") && row["last_error"].is_null() {
        row["last_error"] = if state == "failed" { "delivery_failed" } else { "delivery_unconfirmed" }.into();
    }
    row["target"] = row["parent"].clone();
    row["next_try"] = if row["state"] == "queued" { row["retry_at"].clone() } else { Value::Null };
    row["delivery_outcome"] = json!(state);
    row
}

/// The caller has authorized this child. This is read-only and retains the
/// raw outbox state; absent records are not inferred from registrations.
pub fn session_callbacks(db: &rusqlite::Connection, child: &str) -> rusqlite::Result<Vec<Value>> {
    Ok(outbox_for_child(db, child)?.into_iter().map(outcome).collect())
}

#[test]
fn unresolved_cloud_send_has_a_reason_and_no_scheduled_resend() {
    let row = outcome(json!({"state":"unknown","parent":"p"}));
    assert_eq!(row["state"], "unknown");
    assert_eq!(row["delivery_outcome"], "unknown");
    assert_eq!(row["last_error"], "delivery_unconfirmed");
    assert!(row["next_try"].is_null());
}
