//! Only a due end notice asks the owning profile for fresh activity and
//! canonical waits. An ordinary idle look never does these reads.
use super::{views, Panel};
use serde_json::{json, Value};

#[derive(Debug, PartialEq, Eq)]
enum EndCheck {
    Blocked,
    Clear,
    Unverified,
}

fn end_check(status: &Value, waiting: &Value, listed_at: Option<i64>) -> EndCheck {
    let activity = status["status"].as_str();
    let fresh_at = views::seconds(&status["lastActivityAt"])
        .or_else(|| views::seconds(&status["lastActivity"]));
    let known_wait = waiting["complete"] == true
        && waiting["blocked"] == true
        && matches!(
            waiting["reason"].as_str(),
            Some("canonical_wait_active" | "human_stop_active")
        );
    if known_wait
        || matches!(
            activity,
            Some("running" | "needs_input" | "stopped" | "busy")
        )
        || listed_at
            .zip(fresh_at)
            .is_some_and(|(listed, fresh)| fresh > listed)
    {
        EndCheck::Blocked
    } else if matches!(activity, Some("idle" | "error" | "failed"))
        && waiting["complete"] == true
        && waiting["blocked"] == false
    {
        EndCheck::Clear
    } else {
        EndCheck::Unverified
    }
}

pub(super) async fn blocks(panel: &Panel, token: &str, listed_at: Option<i64>) -> bool {
    let read = async {
        let (host, harness, id) = views::session_target(token)?;
        let (owner, target) = panel
            .target(&harness, Some(host.as_str()), &id)
            .await
            .ok()?;
        let (status, wait) = tokio::join!(
            owner.call(
                "session_status",
                json!({"session_ref":target["session_ref"]})
            ),
            owner.call(
                "automation_wait_status",
                json!({"harness":harness,"native_session_id":id,"node_ref":host})
            ),
        );
        Some(end_check(
            &status.unwrap_or_default(),
            &wait.unwrap_or_default(),
            listed_at,
        ))
    };
    match tokio::time::timeout(std::time::Duration::from_secs(5), read)
        .await
        .ok()
        .flatten()
    {
        Some(EndCheck::Blocked) => true,
        Some(EndCheck::Clear) => false,
        _ => {
            eprintln!("owner notices: could not verify current activity or canonical waits for a due end; using the last session observation");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_proven_wait_or_new_activity_blocks_a_due_end() {
        let clear = json!({"complete":true,"blocked":false});
        let idle = json!({"status":"idle","lastActivityAt":100});
        for (status, wait, expected) in [
            (idle.clone(), clear.clone(), EndCheck::Clear),
            (
                idle.clone(),
                json!({"complete":true,"blocked":true,"reason":"canonical_wait_active"}),
                EndCheck::Blocked,
            ),
            (
                idle.clone(),
                json!({"complete":true,"blocked":true,"reason":"human_stop_active"}),
                EndCheck::Blocked,
            ),
            (
                idle.clone(),
                json!({"complete":false,"blocked":true,"reason":"canonical_wait_active"}),
                EndCheck::Unverified,
            ),
            (idle, Value::Null, EndCheck::Unverified),
            (
                json!({"status":"idle","lastActivityAt":101}),
                clear.clone(),
                EndCheck::Blocked,
            ),
            (
                json!({"status":"running"}),
                clear.clone(),
                EndCheck::Blocked,
            ),
            (
                json!({"status":"needs_input"}),
                clear.clone(),
                EndCheck::Blocked,
            ),
            (json!({"status":"stopped"}), Value::Null, EndCheck::Blocked),
            (Value::Null, clear, EndCheck::Unverified),
        ] {
            assert_eq!(end_check(&status, &wait, Some(100)), expected);
        }
    }
}
