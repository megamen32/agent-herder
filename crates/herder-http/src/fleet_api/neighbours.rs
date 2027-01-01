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

fn peers_from(all: &Arc<Neighbours>, discovered: Vec<Neighbour>) -> (Vec<Arc<Peer>>, bool) {
    let mut peers = Vec::new();
    let mut complete = true;
    for neighbour in discovered {
        // A configured mesh neighbour without a verified instance inventory
        // is missing coverage, not an empty graph. A previously discovered
        // instance can still answer the fresh scoped query independently.
        complete &= neighbour.error.is_none()
            && neighbour.instances_complete
            && neighbour.host.is_some()
            && !neighbour.instances.is_empty();
        let neighbour = Arc::new(neighbour);
        for row in &neighbour.instances {
            match peer(all, &neighbour, row) {
                Some(owner) => {
                    complete &= !owner.host.is_empty()
                        && !owner.instance.is_empty()
                        && !owner.harness.is_empty();
                    peers.push(owner);
                }
                None => complete = false,
            }
        }
    }
    (peers, complete)
}

pub(super) async fn peers() -> (Vec<Arc<Peer>>, bool) {
    let Some(all) = shared() else {
        return (vec![], true);
    };
    peers_from(all, all.everyone().await)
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

#[cfg(test)]
#[tokio::test]
async fn incomplete_discovery_keeps_available_graph_but_never_marks_it_complete() {
    use herder::application::fleet::meshd::neighbours::Call;
    let call: Call = Arc::new(|key, tool, _| {
        Box::pin(async move {
            if key == "silent" {
                return Err("meshd_send_failed");
            }
            if tool == "discover_instances" {
                return Ok(
                    json!({"instances":[{"node_ref":"remote","instance_ref":"one","harness":"codex"}],
                        "complete":key != "partial", "next_cursor":null}),
                );
            }
            if tool == "session_list" {
                return Ok(json!({"scope":"authorized_callback_waits","complete":true,
                "process_waits_complete":true,"next_cursor":null,"external_waits":[],
                "sessions":[{"session_ref":"child","callback_wait_graph":{
                    "scope":"authorized_child_instance","complete":true,
                    "edges":[{"target":"child","waiter":"parent","queued":1,"in_flight":0}]}}]}));
            }
            Err("unsupported")
        })
    });
    for (keys, expected_complete) in [
        (vec!["available".to_owned()], true),
        (vec!["available".to_owned(), "silent".to_owned()], false),
        (vec!["partial".to_owned()], false),
    ] {
        let neighbours = Neighbours::new("local", keys, call.clone());
        let (peers, coverage) = peers_from(&neighbours, neighbours.everyone().await);
        assert_eq!(peers.len(), 1);
        let graph = super::fleet::callback_waits_from_discovery(peers, coverage).await;
        assert_eq!(graph["complete"], expected_complete);
        assert_eq!(
            graph["sessions"][0]["callback_wait_graph"]["edges"][0]["waiter"],
            "parent"
        );
    }
}
