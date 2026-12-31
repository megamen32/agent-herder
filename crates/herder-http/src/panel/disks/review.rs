//! Disk review is metadata only. Use the existing workflow-state receipts and agent MCP.
use super::{local_path, MAC, SERVER};
use crate::panel::{error, Error, Panel};
use axum::{
    extract::{Query, State},
    http::{header, StatusCode},
    response::IntoResponse,
    routing::get,
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

const NAMESPACE: &str = "disk-review";
pub(super) const PATH: &str = "/api/disks/review";

#[derive(Deserialize)]
struct MachineQuery {
    host: String,
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(deny_unknown_fields)]
struct Address {
    host: String,
    path: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Proposal {
    host: String,
    path: String,
    reason: String,
    advice: String,
}

fn keep_arguments(address: &Address) -> Value {
    // Bound the state key even for long paths; this is just a store identity.
    let mut digest = Sha256::new();
    digest.update(address.host.as_bytes());
    digest.update([0]);
    digest.update(address.path.as_bytes());
    let fingerprint: String = digest
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    // The state store deduplicates an unchanged write with the same arguments.
    json!({"name":NAMESPACE,"key":format!("keep:{fingerprint}"),"value":address})
}

fn valid_host(host: &str) -> bool {
    matches!(host, SERVER | MAC)
}

fn project(data: &Value, host: &str) -> Result<Vec<Proposal>, Error> {
    let rows = data["state"].as_array().ok_or_else(store_unavailable)?;
    let mut kept = BTreeSet::new();
    let mut proposals = Vec::new();
    for row in rows {
        let Some(key) = row["key"].as_str() else {
            continue;
        };
        if row["secret"] == true {
            continue;
        }
        if key.starts_with("keep:") {
            if let Ok(address) = serde_json::from_value::<Address>(row["value"].clone())
                && address.host == host
                && keep_arguments(&address)["key"] == key
            {
                kept.insert(address.path);
            }
        } else if key.starts_with("proposal:")
            && let Ok(proposal) = serde_json::from_value::<Proposal>(row["value"].clone())
            && proposal.host == host
            && proposal.path != "/"
            && local_path(&proposal.path)
            && !proposal.reason.trim().is_empty()
            && !proposal.advice.trim().is_empty()
            && proposal.reason.len() <= 2000
            && proposal.advice.len() <= 2000
        {
            proposals.push(proposal);
        }
    }
    proposals.retain(|proposal| !kept.contains(&proposal.path));
    Ok(proposals)
}

fn store_unavailable() -> Error {
    error(StatusCode::SERVICE_UNAVAILABLE, "disk_review_unavailable")
}

async fn read(
    State(panel): State<Panel>,
    Query(query): Query<MachineQuery>,
) -> Result<impl IntoResponse, Error> {
    if !valid_host(&query.host) {
        return Err(error(StatusCode::BAD_REQUEST, "disk_address_invalid"));
    }
    let rows = panel
        .call("workflow_state_list", json!({"name":NAMESPACE}))
        .await
        .map_err(|_| store_unavailable())?;
    let proposals = project(&rows, &query.host)?;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"proposals":proposals})),
    ))
}

async fn keep(
    State(panel): State<Panel>,
    Json(address): Json<Address>,
) -> Result<impl IntoResponse, Error> {
    if !valid_host(&address.host) || address.path == "/" || !local_path(&address.path) {
        return Err(error(StatusCode::BAD_REQUEST, "disk_address_invalid"));
    }
    let args = keep_arguments(&address);
    let response = panel.call("workflow_state_set", args.clone()).await;
    if response.as_ref().is_ok_and(|response| {
        response["state"]["key"] == args["key"] && response["state"]["value"] == args["value"]
    }) {
        return Ok(Json(json!({"kept":address})));
    }
    // A reply may be lost after the store wrote. Read it back instead of resending.
    let rows = panel
        .call("workflow_state_list", json!({"name":NAMESPACE}))
        .await
        .map_err(|_| store_unavailable())?;
    if rows["state"].as_array().is_some_and(|rows| {
        rows.iter()
            .any(|row| row["key"] == args["key"] && row["value"] == args["value"])
    }) {
        return Ok(Json(json!({"kept":address})));
    }
    Err(error(StatusCode::CONFLICT, "disk_keep_not_saved"))
}

pub(super) fn routes(panel: Panel) -> Router {
    Router::new()
        .route(PATH, get(read).put(keep))
        .with_state(panel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proposals_are_advice_and_keep_suppresses_later_proposals_for_exact_path_and_host() {
        let address = Address {
            host: SERVER.into(),
            path: "/fixture/cache".into(),
        };
        let kept = keep_arguments(&address);
        let row = |key: &str, host: &str, path: &str| {
            json!({"key":key,"value":{
                "host":host,"path":path,"reason":"Старая сборка","advice":"Проверьте, нужна ли она"
            }})
        };
        let data = json!({"state":[
            row("proposal:a",SERVER,"/fixture/cache"),
            row("proposal:b",SERVER,"/fixture/cache"),
            row("proposal:c",MAC,"/fixture/cache"),
            row("proposal:d",SERVER,"/fixture/cache2"),
            row("proposal:e",SERVER,"/fixture/../elsewhere"),
            row("different",SERVER,"/fixture/unrelated"),
            {"key":kept["key"],"value":kept["value"]}
        ]});
        let visible = project(&data, SERVER).unwrap();
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].path, "/fixture/cache2");
        assert_eq!(visible[0].reason, "Старая сборка");
        assert_eq!(project(&data, MAC).unwrap()[0].path, address.path);
        assert_eq!(keep_arguments(&address), kept);
        assert_ne!(
            keep_arguments(&Address {
                host: MAC.into(),
                ..address
            })["key"],
            kept["key"]
        );
        assert!(project(&Value::Null, SERVER).is_err());
    }
}
