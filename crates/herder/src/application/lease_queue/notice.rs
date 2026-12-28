//! What a lease answer means in words: the letter other agents get when a
//! resource is taken, and the advice for a caller who found it taken.
//! Occupancy is advisory: nothing here ever tells a caller to stop.

use serde_json::{Value, json};

/// The mailbox topic every agent reads.
pub const TOPIC: &str = "agents";
const MOSCOW: i64 = 3 * 3600;

/// `16:10 МСК 24.12`, the way agents name times in the mailbox.
fn moscow(unix: u64) -> String {
    i64::try_from(unix)
        .ok()
        .and_then(|at| chrono::DateTime::from_timestamp(at.saturating_add(MOSCOW), 0))
        .map_or_else(|| "?".into(), |at| at.format("%H:%M МСК %d.%m").to_string())
}

pub(super) fn until(view: &Value) -> String {
    view["expires_at"].as_u64().map_or_else(|| "?".into(), moscow)
}

/// The condition that ends it earlier, as an addition to the time.
fn sooner(view: &Value, words: &str) -> String {
    view["until"].as_str().map(|until| format!(", {words} {until}")).unwrap_or_default()
}

pub(super) fn purpose(view: &Value) -> Option<&str> {
    view["holder_info"]["purpose"].as_str().map(str::trim).filter(|p| !p.is_empty())
}

/// For a caller whose request was queued, or who asked for the status: who holds the resource, until when,
/// and that going ahead is allowed.
pub fn advice(resource: &str, answer: &Value) -> Option<String> {
    let holder = [&answer["held_by"], &answer["holder"]].into_iter().find(|h| h.is_object())?;
    let reason = purpose(holder).map(|p| format!(" ({p})")).unwrap_or_default();
    Some(format!(
        "{resource} is taken by {} until {}{}{reason}. This is a warning, not a lock: \
do other work meanwhile, or go ahead if yours cannot wait; no letter is needed.",
        holder["session_id"].as_str().unwrap_or("?"),
        until(holder),
        sooner(holder, "or as soon as this ends:"),
    ))
}

/// `mailbox_post` arguments for a resource that was just taken. The nonce is
/// the lease itself, so asking for the same lease again writes nothing new.
pub fn letter(resource: &str, answer: &Value) -> Option<Value> {
    if answer["status"] != "granted" {
        return None;
    }
    let holder = answer["session_id"].as_str()?;
    let queue_id = answer["queue_id"].as_str()?;
    let reason = purpose(answer).unwrap_or("причина не указана");
    Some(json!({
        "topic": TOPIC,
        "tag": "log",
        "me": super::turn::member(holder),
        "nonce": format!("lease:{queue_id}"),
        "text": format!("Занял {resource} до {}{}: {reason}. Это предупреждение, не запрет.",
            until(answer), sooner(answer, "или раньше, когда закончится")),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    // 2026-12-24T13:10:00Z
    const AT: u64 = 1_798_117_800;

    #[test]
    fn a_taken_resource_names_its_holder_and_never_forbids() {
        let held = |info: Value| json!({"status":"queued","held_by":{"session_id":"claude-autopilot","expires_at":AT,"holder_info":info}});
        let text = advice("chrome-maha", &held(json!({"purpose":"live run"}))).unwrap();
        assert!(text.contains("chrome-maha is taken by claude-autopilot until 16:10 МСК 24.12 (live run)"), "{text}");
        assert!(text.contains("not a lock") && text.contains("go ahead"));
        assert!(!advice("chrome-maha", &held(Value::Null)).unwrap().contains("()"));
        let status = json!({"holder": held(Value::Null)["held_by"], "queue": []});
        assert!(advice("chrome-maha", &status).unwrap().contains("claude-autopilot"));
        assert_eq!(advice("chrome-maha", &json!({"holder": null, "queue": []})), None);
        for free in [json!({"status":"granted"}), json!({"status":"queued","held_by":null}), json!({"lease":"unavailable_proceeding"})] {
            assert_eq!(advice("chrome-maha", &free), None);
        }
    }

    #[test]
    fn a_letter_goes_out_only_for_a_granted_lease() {
        let granted = json!({"status":"granted","session_id":"claude deploy","queue_id":"q-1","expires_at":AT,"holder_info":{"purpose":"выкат"}});
        let sent = letter("herder-restart", &granted).unwrap();
        assert_eq!(sent["me"], "claude-deploy");
        assert_eq!(sent["nonce"], "lease:q-1");
        assert!(sent["text"].as_str().unwrap().starts_with("Занял herder-restart до 16:10 МСК 24.12: выкат."));
        for other in [json!({"status":"queued","session_id":"a","queue_id":"q"}), json!({"error":"invalid_lease_request"}), json!({"lease":"unavailable_proceeding"})] {
            assert_eq!(letter("herder-restart", &other), None);
        }
    }

    #[test]
    fn an_unusable_time_does_not_break_the_message() {
        assert_eq!(moscow(u64::MAX), "?");
        assert_eq!(until(&json!({})), "?");
    }
}
