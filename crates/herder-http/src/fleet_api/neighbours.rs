//! Peers found through meshd, answered from the shared snapshot where it already knows.

use super::*;
use herder::application::fleet::meshd::neighbours::{Neighbour, Neighbours, shared};

/// What the last background read already answers for one instance.
fn known(tool: &str, neighbour: &Neighbour, instance: &str) -> Option<Result<Value, &'static str>> {
    if !matches!(tool, "discover_instances" | "session_list") {
        return None;
    }
    if let Some(error) = neighbour.error {
        return Some(Err(error));
    }
    Some(Ok(if tool == "discover_instances" {
        json!({"instances":neighbour.instances})
    } else {
        let own = |row: &&Value| neighbour.instance(row).is_none_or(|id| id == instance);
        let rows: Vec<_> = neighbour.sessions.iter().filter(own).collect();
        json!({"sessions":rows,"complete":!neighbour.partial})
    }))
}

// Inventory snapshots do not contain the scoped receipt graph: this read must
// be answered by the actual registered owner, even when the cache is fresh.
fn snapshot_answers(tool: &str, args: &Value) -> bool {
    matches!(tool, "discover_instances" | "session_list")
        && !(tool == "session_list" && args["scope"] == "callback_waits")
}

fn peer(all: &Arc<Neighbours>, neighbour: &Arc<Neighbour>, row: &Value) -> Option<Arc<Peer>> {
    let (all, neighbour) = (all.clone(), neighbour.clone());
    let instance = row["instance_ref"].as_str()?.to_owned();
    Some(Arc::new(Peer {
        host: neighbour.host.clone()?,
        instance: instance.clone(),
        harness: row["harness"].as_str()?.to_owned(),
        call: Box::new(move |tool, args| match snapshot_answers(tool, &args).then(|| known(tool, &neighbour, &instance)).flatten() {
            Some(answer) => Box::pin(async move { answer }),
            None => all.call(&neighbour.key, tool, args),
        }),
    }))
}

pub(super) async fn peers() -> Vec<Arc<Peer>> {
    let Some(all) = shared() else { return vec![] };
    let mut peers = Vec::new();
    for neighbour in all.everyone().await {
        let neighbour = Arc::new(neighbour);
        peers.extend(neighbour.instances.iter().filter_map(|row| peer(all, &neighbour, row)));
    }
    peers
}

#[cfg(test)]
#[test]
fn the_snapshot_answers_listings_of_one_instance_and_nothing_else() {
    let row = |id: &str| json!({"address":{"instance":{"instance_id":id}}});
    let mut seen = Neighbour { sessions: vec![row("a"), row("b")], ..Default::default() };
    let list = known("session_list", &seen, "a").unwrap().unwrap();
    assert_eq!((&list["sessions"], &list["complete"]), (&json!([row("a")]), &json!(true)));
    seen.partial = true;
    assert_eq!(known("session_list", &seen, "a").unwrap().unwrap()["complete"], false);
    assert!(known("deliver_message", &seen, "a").is_none());
    seen.error = Some("meshd_send_failed");
    assert_eq!(known("discover_instances", &seen, "a"), Some(Err("meshd_send_failed")));
    assert!(known("session_messages", &seen, "a").is_none(), "a read still tries the machine itself");
    let scope = json!({"scope":"callback_waits","instance_ref":"a"});
    assert!(!snapshot_answers("session_list", &scope), "callback wait reads must go to the actual scoped owner, never the ordinary inventory cache");
}
