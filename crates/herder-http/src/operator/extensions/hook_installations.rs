use crate::fleet_api::{Fleet, Peer};
use axum::{extract::State, Json};
use herder::adapters::hook_profiles::inventory::{supported, Inventory};
use serde::Serialize;
use serde_json::{json, Value};
use std::sync::Arc;

#[derive(Serialize)]
struct Place<'a> {
    machine: &'a str,
    harness: &'a str,
    instance: &'a str,
    inventory: Option<Inventory>,
}

fn inventory(instance: &str, answer: Value) -> Option<Inventory> {
    if answer["instance_ref"] != instance {
        return None;
    }
    serde_json::from_value(answer.get("hookInventory")?.clone()).ok()
}

async fn read(peer: &Peer) -> Place<'_> {
    let answer = peer
        .read(
            "extension_list",
            json!({"instance_ref":peer.instance,"hook_inventory":true}),
        )
        .await;
    Place {
        machine: &peer.host,
        harness: &peer.harness,
        instance: &peer.instance,
        inventory: answer
            .ok()
            .and_then(|reply| inventory(&peer.instance, reply)),
    }
}

pub(super) async fn list(
    State(fleet): State<Arc<Fleet>>,
) -> ([(&'static str, &'static str); 1], Json<Value>) {
    let peers = fleet.everyone().await;
    let places = futures_util::future::join_all(
        peers
            .iter()
            .filter(|peer| supported(&peer.harness))
            .map(|peer| read(peer)),
    )
    .await;
    (
        [("cache-control", "no-store")],
        Json(json!({"places":places})),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use herder::adapters::hook_profiles::inventory::Installation;

    #[test]
    fn an_old_or_wrong_peer_cannot_supply_a_confirmation() {
        let reply = json!({"instance_ref":"right","hookInventory":{
            "installation":"confirmed","foreign":[],"incomplete":false
        }});
        assert!(inventory("wrong", reply.clone()).is_none());
        assert_eq!(
            inventory("right", reply).unwrap().installation,
            Installation::Confirmed
        );
        assert!(inventory("right", json!({"instance_ref":"right","extensions":[]})).is_none());
    }
}
