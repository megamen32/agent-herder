//! A finished candidate must not have a canonical wait or human stop. Read
//! the wait authority only for unpublished candidates, not for the session
//! inventory. The read is bounded and does not contact the harness itself.
use super::{super::Panel, views};
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::time::Duration;
use tokio::time::{Instant, timeout_at};

#[derive(Debug, PartialEq, Eq)]
enum WaitEvidence {
    Clear,
    Blocked,
    Unknown,
}

fn evidence(reply: &Value) -> WaitEvidence {
    if reply["version"] != 1 || reply["configured"] != true || reply["complete"] != true {
        return WaitEvidence::Unknown;
    }
    match reply["blocked"].as_bool() {
        Some(false) => WaitEvidence::Clear,
        Some(true) if reply["reason"] == "human_stop_active"
            || reply["ruleRefs"].as_array().is_some_and(|rules| !rules.is_empty()) =>
        {
            WaitEvidence::Blocked
        }
        _ => WaitEvidence::Unknown,
    }
}

async fn read(panel: &Panel, session: &str) -> Option<Value> {
    let (host, harness, id) = views::session_target(session)?;
    let (owner, _) = panel.target(&harness, Some(&host), &id).await.ok()?;
    owner.call("automation_wait_status", json!({
        "harness":harness,"native_session_id":id,"node_ref":host,
    })).await.ok()
}

pub(super) async fn blocked(panel: Panel, candidates: Vec<(String, String)>) -> BTreeSet<String> {
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut replies = stream::iter(candidates)
        .map(move |(id, session)| {
            let panel = panel.clone();
            async move {
                let reply = timeout_at(deadline, read(&panel, &session)).await.ok().flatten();
                (id, reply.as_ref().map_or(WaitEvidence::Unknown, evidence))
            }
        })
        .buffer_unordered(8);
    let mut blocked = BTreeSet::new();
    let mut missing = 0;
    while let Some((id, verdict)) = replies.next().await {
        match verdict {
            WaitEvidence::Blocked => { blocked.insert(id); }
            WaitEvidence::Unknown => missing += 1,
            WaitEvidence::Clear => {}
        }
    }
    if missing > 0 {
        eprintln!("owner notices: wait status unavailable for {missing} finished candidates; continuing");
    }
    blocked
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_verified_active_wait_or_stop_blocks() {
        for (blocked, reason, rules, complete, expected) in [
            (false, "no_canonical_wait", vec![], true, WaitEvidence::Clear),
            (true, "canonical_wait_active", vec!["wait-rule:b"], true, WaitEvidence::Blocked),
            (true, "human_stop_active", vec![], true, WaitEvidence::Blocked),
            (true, "ambiguous_native_session", vec![], true, WaitEvidence::Unknown),
            (true, "canonical_wait_active", vec!["wait-rule:b"], false, WaitEvidence::Unknown),
        ] {
            let reply = json!({"version":1,"configured":true,"complete":complete,
                "blocked":blocked,"reason":reason,"ruleRefs":rules});
            assert_eq!(evidence(&reply), expected, "{reply}");
        }
    }
}
