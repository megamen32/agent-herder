//! Disk review is metadata only. Use the existing workflow-state receipts and agent MCP.
use super::{
    decisions::{self, Action, Batch},
    local_path,
};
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
    receipt: Option<String>,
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

fn legacy_keep_key(address: &Address) -> String {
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
    format!("keep:{fingerprint}")
}

#[derive(Serialize)]
struct Review {
    proposals: Vec<Proposal>,
    batches: Vec<Batch>,
    receipt: Option<Batch>,
}

fn project(data: &Value, host: &str, receipt_id: Option<&str>) -> Result<Review, Error> {
    let rows = data["state"].as_array().ok_or_else(store_unavailable)?;
    let mut kept = BTreeSet::new();
    let mut proposals = Vec::new();
    let mut batches = Vec::new();
    let mut receipt = None;
    for row in rows {
        let Some(key) = row["key"].as_str() else {
            continue;
        };
        if row["secret"] == true {
            continue;
        }
        if key.starts_with("batch:") {
            if let Some(batch) = decisions::from_row(row, host) {
                for decision in &batch.decisions {
                    if decision.action == Action::Keep {
                        kept.insert(decision.path.clone());
                    }
                }
                if receipt_id == Some(batch.id.as_str()) {
                    receipt = Some(batch.clone());
                }
                batches.push((row["last_writer_at_ms"].as_u64().unwrap_or_default(), batch));
            }
        } else if key.starts_with("keep:") {
            if let Ok(address) = serde_json::from_value::<Address>(row["value"].clone())
                && address.host == host
                && legacy_keep_key(&address) == key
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
    batches.sort_unstable_by(|(a, x), (b, y)| b.cmp(a).then_with(|| y.id.cmp(&x.id)));
    let batches = batches
        .into_iter()
        .take(5)
        .map(|(_, batch)| batch)
        .collect();
    Ok(Review {
        proposals,
        batches,
        receipt,
    })
}

fn store_unavailable() -> Error {
    error(StatusCode::SERVICE_UNAVAILABLE, "disk_review_unavailable")
}

async fn read(
    State(panel): State<Panel>,
    Query(query): Query<MachineQuery>,
) -> Result<impl IntoResponse, Error> {
    if !decisions::valid_host(&query.host)
        || query
            .receipt
            .as_deref()
            .is_some_and(|id| !decisions::valid_id(id))
    {
        return Err(error(StatusCode::BAD_REQUEST, "disk_address_invalid"));
    }
    let rows = read_rows(&panel).await?;
    let review = project(&rows, &query.host, query.receipt.as_deref())?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(review)))
}

async fn read_rows(panel: &Panel) -> Result<Value, Error> {
    panel
        .call("workflow_state_list", json!({"name":NAMESPACE}))
        .await
        .map_err(|_| store_unavailable())
}

async fn save(
    State(panel): State<Panel>,
    Json(batch): Json<Batch>,
) -> Result<impl IntoResponse, Error> {
    if !decisions::valid(&batch) {
        return Err(error(StatusCode::BAD_REQUEST, "disk_decisions_invalid"));
    }
    let args = decisions::write_args(NAMESPACE, &batch);
    let response = panel.call("workflow_state_set", args).await;
    if response.as_ref().is_ok_and(|response| {
        decisions::from_row(&response["state"], &batch.host).as_ref() == Some(&batch)
    }) {
        return Ok((
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({"receipt":batch})),
        ));
    }
    // A reply may be lost after the store wrote; a repeat may hit revision 0.
    // Read the exact batch back in either case. Proposal absence is not a receipt.
    let rows = read_rows(&panel).await?;
    let review = project(&rows, &batch.host, Some(&batch.id))?;
    if review.receipt.as_ref() == Some(&batch) {
        return Ok((
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({"receipt":batch})),
        ));
    }
    Err(error(StatusCode::CONFLICT, "disk_decisions_not_saved"))
}

pub(super) fn routes(panel: Panel) -> Router {
    Router::new()
        .route(PATH, get(read).put(save))
        .with_state(panel)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel::disks::{decisions::Decision, MAC, SERVER};

    #[test]
    fn proposals_are_advice_and_keep_suppresses_later_proposals_for_exact_path_and_host() {
        let address = Address {
            host: SERVER.into(),
            path: "/fixture/cache".into(),
        };
        let batch = Batch {
            host: SERVER.into(),
            id: "01234567-89ab-4cde-8f01-23456789abcd".into(),
            decisions: vec![
                Decision {
                    path: address.path.clone(),
                    action: Action::Keep,
                },
                Decision {
                    path: "/fixture/cache2".into(),
                    action: Action::Move,
                },
            ],
        };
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
            row("proposal:legacy",SERVER,"/fixture/legacy"),
            {"key":legacy_keep_key(&Address { host: SERVER.into(), path: "/fixture/legacy".into() }),
             "value":{"host":SERVER,"path":"/fixture/legacy"}},
            {"key":decisions::key(&batch.host,&batch.id),"value":batch,"last_writer_at_ms":10}
        ]});
        let visible = project(&data, SERVER, Some(&batch.id)).unwrap();
        assert_eq!(visible.proposals.len(), 1);
        assert_eq!(visible.proposals[0].path, "/fixture/cache2");
        assert_eq!(visible.proposals[0].reason, "Старая сборка");
        assert_eq!(visible.receipt.as_ref(), Some(&batch));
        assert_eq!(visible.batches, vec![batch.clone()]);
        let mac = project(&data, MAC, Some(&batch.id)).unwrap();
        assert_eq!(mac.proposals[0].path, address.path);
        assert!(mac.receipt.is_none());
        assert!(mac.batches.is_empty());
        assert!(project(&Value::Null, SERVER, None).is_err());
    }
}
