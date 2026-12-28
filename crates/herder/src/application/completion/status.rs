use super::*;

fn outcome(mut row: Value) -> Value {
    let state = match row["state"].as_str() {
        Some("acked") => "delivered",
        Some("failed" | "unknown") => "failed",
        Some("queued") if row["attempts"] != 0 => "retrying",
        _ => "waiting",
    };
    if state == "failed" && row["last_error"].is_null() {
        row["last_error"] = row["receipt"]["outcome"].as_str().unwrap_or("delivery_unconfirmed").into();
    }
    row["target"] = row["parent"].clone();
    row["next_try"] = row["retry_at"].clone();
    row["state"] = json!(state);
    row
}

/// The caller has authorized this child. Keep the raw outbox API unchanged.
pub fn session_callbacks(db: &rusqlite::Connection, child: &str) -> rusqlite::Result<Vec<Value>> {
    let mut rows: Vec<_> = outbox_for_child(db, child)?.into_iter().map(outcome).collect();
    let mut statement = db.prepare(
        "SELECT s.setting_key, json_extract(s.value_json,'$.sender.nativeSessionId'), i.intent_id
         FROM settings s LEFT JOIN intents i ON i.target=?1 AND i.state='confirmed'
           AND json_valid(i.native_receipt) AND json_extract(i.native_receipt,'$.native_id')=s.setting_key
         WHERE s.scope=?2 AND json_valid(s.value_json) ORDER BY s.updated_at DESC"
    )?;
    let scope = json!(["cloud-completion", child]).to_string();
    let mut pending = statement.query(rusqlite::params![child, scope])?;
    while let Some(entry) = pending.next()? {
        let turn: String = entry.get(0)?;
        let Some(session) = entry.get::<_,Option<String>>(1)? else { continue };
        let intent: Option<String> = entry.get(2)?;
        if rows.iter().any(|row| row["event_id"] == turn
            || intent.as_ref().is_some_and(|id| row["event_id"] == id.as_str())) {
            continue;
        }
        let target = format!("claude-web:{session}");
        rows.push(json!({"child":child,"event_id":turn,"target":target,"parent":target,
            "state":"waiting","attempts":0,"finished":false,"last_error":null,"next_try":null}));
    }
    Ok(rows)
}

#[test]
fn unresolved_cloud_send_has_a_reason_and_no_scheduled_resend() {
    let row = outcome(json!({"state":"unknown","parent":"p"}));
    assert_eq!(row["state"], "failed");
    assert_eq!(row["last_error"], "delivery_unconfirmed");
    assert!(row["next_try"].is_null());
}
