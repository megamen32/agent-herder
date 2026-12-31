//! Write and state endpoints behind the chat view's buttons: stop, model,
//! Codex service tier, native permission answers, queue controls and labels.
//! Handlers only read, call a herder tool, and
//! shape the answer; the decisions live in `shape`.
mod shape;
pub(super) mod labels;
mod session_rename;
#[cfg(test)]
mod queue_resume_http_tests;
#[cfg(test)]
mod permission_state_http_tests;
#[cfg(test)]
mod label_http_tests;

use super::*;
use axum::routing::{get, post};
use shape::*;

type Answer = (StatusCode, Json<Value>);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HostQuery {
    host_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LabelQuery {
    session_id: Option<String>,
    harness: Option<String>,
    host_id: Option<String>,
}

pub(super) fn routes() -> Router<Panel> {
    Router::new()
        .route("/api/sessions/{harness}/{id}/stop", post(stop))
        .route("/api/sessions/{harness}/{id}/model", post(model))
        .route(
            "/api/sessions/{harness}/{id}/service-tier",
            get(service_tier_get).post(service_tier_set),
        )
        .route(
            "/api/sessions/{harness}/{id}/permissions",
            get(permissions_get),
        )
        .route(
            "/api/sessions/{harness}/{id}/permissions/{request_id}",
            get(permission_actionability).post(permission_respond),
        )
        .route("/api/sessions/{harness}/{id}/permissions-actionable", get(permission_discovery))
        .route("/api/sessions/{harness}/{id}/rename", get(session_rename::get).post(session_rename::post))
        .route("/api/sessions/label", get(label_get).post(label_set))
        .route(
            "/api/sessions/{harness}/{id}/queue-processing",
            get(queue_get).post(queue_resume),
        )
}

fn bad(message: &str) -> Error {
    error(StatusCode::BAD_REQUEST, message)
}

fn ok(body: Value) -> Answer {
    (StatusCode::OK, Json(body))
}

/// A failed write from the herder tool, shaped for the UI's receipt readers.
fn failed(e: Error) -> Answer {
    let (status, Json(body)) = e;
    let (status, answer) = write_failure(status, &body);
    (status, Json(answer))
}

/// The session row of a resolved target, read the way `details` reads it.
async fn session_row(panel: &Panel, target: &Value) -> Result<Value, Error> {
    let page = panel.call("session_list", json!({})).await?;
    let row = page["sessions"]
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["session_ref"] == target["session_ref"]))
        .ok_or_else(|| error(StatusCode::CONFLICT, "unverified session"))?;
    panel.row(row)
}

async fn stop(
    State(panel): State<Panel>,
    Path((harness, id)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> Result<Answer, Error> {
    let input = parse_stop(&body).map_err(|e| bad(&e))?;
    let (panel, target) = panel
        .target(&harness, input.host_id.as_deref(), &id)
        .await?;
    let args = stop_args(&target["session_ref"], &input.input_id);
    match panel.call("session_stop", args).await {
        Ok(receipt) => Ok(ok(stop_answer(&receipt, &input.input_id, &id))),
        Err(e) => Ok(failed(e)),
    }
}

async fn model(
    State(panel): State<Panel>,
    Path((harness, id)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> Result<Answer, Error> {
    let model = parse_model(&body).map_err(|e| bad(&e))?;
    let host = body["hostId"].as_str();
    let (panel, target) = panel.target(&harness, host, &id).await?;
    let args = settings_args(&target["session_ref"], json!({"model": model}));
    match panel.call("session_set_settings", args).await {
        Ok(receipt) => Ok(ok(model_answer(&receipt, &model))),
        Err(e) => Ok(failed(e)),
    }
}

fn control_declared(discovery: &Value, owner: &Value, key: &str) -> bool {
    let mut matching = discovery["instances"].as_array().into_iter().flatten().filter(|row| {
        !owner["instance_ref"].is_null() && row["instance_ref"] == owner["instance_ref"]
            && row["node_ref"] == owner["node_ref"] && row["harness"] == owner["harness"]
    });
    matching.next().is_some_and(|row| row["capabilities"]["controlCapabilities"][key] == true)
        && matching.next().is_none()
}

async fn tier_target(panel: Panel, harness: &str, host: &str, id: &str) -> Result<(Panel, Value), Error> {
    let (panel, target) = panel.target(harness, Some(host), id).await?;
    let discovery = panel.call("discover_instances", json!({"node_ref":host})).await?;
    if !control_declared(&discovery, &target["owner"], "serviceTier") {
        return Err(error(StatusCode::CONFLICT, "native_service_tier_unavailable"));
    }
    Ok((panel, target))
}

async fn service_tier_get(
    State(panel): State<Panel>,
    Path((harness, id)): Path<(String, String)>,
    Query(query): Query<HostQuery>,
) -> Result<Answer, Error> {
    let host = required("hostId", query.host_id.as_deref()).map_err(|e| bad(&e))?;
    let (panel, target) = tier_target(panel, &harness, &host, &id).await?;
    let row = session_row(&panel, &target).await?;
    Ok(ok(tier_state(&row, &id)))
}

async fn service_tier_set(
    State(panel): State<Panel>,
    Path((harness, id)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> Result<Answer, Error> {
    let tier = parse_tier(&body).map_err(|e| bad(&e))?;
    let host = required("hostId", body["hostId"].as_str()).map_err(|e| bad(&e))?;
    let (panel, target) = tier_target(panel, &harness, &host, &id).await?;
    let args = settings_args(&target["session_ref"], tier_settings(&tier));
    match panel.call("session_set_settings", args).await {
        Ok(receipt) => Ok(ok(tier_answer(&receipt, &tier))),
        Err(e) => Ok(failed(e)),
    }
}

#[test]
fn service_tier_follows_the_exact_owner_declaration() {
    let row = json!({"node_ref":"n","instance_ref":"i","harness":"fixture-adapter",
        "capabilities":{"controlCapabilities":{"serviceTier":true}}});
    let owner = |id| json!({"node_ref":"n","instance_ref":id,"harness":"fixture-adapter"});
    assert!(control_declared(&json!({"instances":[row.clone()]}), &owner("i"), "serviceTier"));
    assert!(!control_declared(&json!({"instances":[row.clone()]}), &owner("other"), "serviceTier"));
    assert!(!control_declared(&json!({"instances":[row.clone(),row]}), &owner("i"), "serviceTier"));
}

async fn permissions_get(
    State(panel): State<Panel>,
    Path((harness, id)): Path<(String, String)>,
    Query(query): Query<HostQuery>,
) -> Result<Answer, Error> {
    let host = required("hostId", query.host_id.as_deref()).map_err(|e| bad(&e))?;
    let (panel, mapping) = panel.target(&harness, Some(&host), &id).await?;
    let owner = &mapping["owner"];
    let (Some(session_ref), Some(instance_ref)) = (mapping["session_ref"].as_str(), owner["instance_ref"].as_str()) else {
        return Ok(ok(permission_state_unavailable(&host)));
    };
    let result = panel.server.now().panel_permission_state(
        session_ref.to_owned(), instance_ref.to_owned(), host.clone(), harness.clone(), id.clone(),
    ).await;
    Ok(ok(permission_state_answer(&host, &harness, &id, result)))
}

async fn permission_discovery(
    State(panel): State<Panel>,
    Path((harness,id)): Path<(String,String)>,
    Query(query): Query<HostQuery>,
) -> Result<Answer, Error> {
    let host=required("hostId",query.host_id.as_deref()).map_err(|e|bad(&e))?;
    permission_reply(panel,harness,id,String::new(),host,None,None).await
}

async fn permission_actionability(
    State(panel): State<Panel>,
    Path((harness,id,request_id)): Path<(String,String,String)>,
    Query(query): Query<HostQuery>,
) -> Result<Answer, Error> {
    let host=required("hostId",query.host_id.as_deref()).map_err(|e|bad(&e))?;
    permission_reply(panel,harness,id,request_id,host,None,None).await
}

async fn permission_respond(
    State(panel): State<Panel>,
    Path((harness,id,request_id)): Path<(String,String,String)>,
    Json(body): Json<Value>,
) -> Result<Answer, Error> {
    let respond=parse_respond(&body).map_err(|e|bad(&e))?;
    let detail_hash=body["detailHash"].as_str().filter(|h|herder::application::scoped_stop::permission_reply::valid_detail_hash(h)).map(str::to_owned);
    permission_reply(panel,harness,id,request_id,respond.host_id,Some(respond.decision.into()),detail_hash).await
}

async fn permission_reply(panel:Panel,harness:String,id:String,request_id:String,host:String,decision:Option<String>,detail_hash:Option<String>) -> Result<Answer,Error> {
    let discovery=request_id.is_empty()&&decision.is_none();
    if !discovery&&!herder::application::scoped_stop::permission_reply::valid_id(&request_id) { return Err(bad("invalid permission request id")); }
    let (panel,mapping)=panel.target(&harness,Some(&host),&id).await?;
    let target=json!({"hostId":host,"harness":harness,"sessionId":id});
    let unknown=||json!({"target":target,"permissionId":request_id,"state":"unknown","ok":false});
    let (Some(session_ref),Some(instance_ref))=(mapping["session_ref"].as_str(),mapping["owner"]["instance_ref"].as_str()) else{return Ok(ok(unknown()))};
    let result=panel.server.now().panel_permission_reply(session_ref.into(),instance_ref.into(),host,harness,id,request_id.clone(),decision.clone(),detail_hash.clone()).await;
    let value=result.filter(|r|r.is_error!=Some(true)).and_then(|r|r.structured_content).filter(|v|v["target"]==target && if discovery {
        if v["state"]=="actionable" {
            v["permissionId"].as_str().is_some_and(herder::application::scoped_stop::permission_reply::valid_id)
        } else {v["permissionId"]==""}
    } else {v["permissionId"]==request_id});
    let Some(value)=value else{return Ok(ok(unknown()))};
    let state=value["state"].as_str().unwrap_or("unknown");
    let mut projected=json!({"target":target,"permissionId":value["permissionId"],"state":state,"ok":false});
    // Read receipts may expose a verified count, not a list. Malformed count
    // is unknown; an actionable ordinal must belong to that exact total.
    if decision.is_none() {
        if let Some(raw)=value.get("pendingCount") {
            let Some(count)=raw.as_u64().filter(|n|*n<=u32::MAX as u64) else{return Ok(ok(unknown()))};
            projected["pendingCount"]=json!(count);
        }
    }

    match state {
        "actionable" if decision.is_none() => {
            use herder::adapters::ahap_contract::PermissionReplyDetail;
            let Some(detail)=serde_json::from_value::<PermissionReplyDetail>(value["detail"].clone()).ok().filter(|d|d.valid()) else{return Ok(ok(unknown()))};
            let Some(hash)=value["detailHash"].as_str().filter(|h|herder::application::scoped_stop::permission_reply::valid_detail_hash(h)) else{return Ok(ok(unknown()))};
            let Some(count)=projected["pendingCount"].as_u64() else{return Ok(ok(unknown()))};
            let Some(position)=value["position"].as_u64().filter(|n|*n>=1&&*n<=count) else{return Ok(ok(unknown()))};
            projected["position"]=json!(position);
            projected["detail"]=json!(detail);projected["detailHash"]=json!(hash);
        }
        "detail_changed" | "request_gone" if decision.as_ref().is_some_and(|d|value["response"]==*d)
            && detail_hash.as_ref().is_some_and(|h|value["detailHash"]==*h) => {
            projected["response"]=value["response"].clone();
            projected["detailHash"]=value["detailHash"].clone();
            if state=="request_gone" {projected["ok"]=json!(true);}
            else if value["nonRetryable"]==false {projected["nonRetryable"]=json!(false);}
            else {return Ok(ok(unknown()));}
        }
        "unknown" | "not_attempted" | "stale" | "unsupported" | "unavailable" => {}
        _=>return Ok(ok(unknown())),
    }
    Ok(ok(projected))
}

async fn label_get(
    State(panel): State<Panel>, Query(query): Query<LabelQuery>, dir: Option<axum::Extension<labels::LabelDirectory>>,
) -> Result<Answer, Error> {
    labels::handle(&panel, dir.map(|d|d.0.0), query.session_id.as_deref(), query.harness.as_deref(), query.host_id.as_deref(), None).await
}

async fn label_set(
    State(panel): State<Panel>, dir: Option<axum::Extension<labels::LabelDirectory>>, Json(body): Json<Value>,
) -> Result<Answer, Error> {
    let patch=labels::patch(&body).map_err(bad)?;
    labels::handle(&panel,dir.map(|d|d.0.0),body["sessionId"].as_str(),body["harness"].as_str(),body["hostId"].as_str(),Some(patch)).await
}

async fn queue_target(panel: Panel, harness: &str, host: &str, id: &str) -> Result<Panel, Error> {
    let (panel, target) = panel.target(harness, Some(host), id).await?;
    let discovery = panel.call("discover_instances", json!({"node_ref":host})).await?;
    if !control_declared(&discovery, &target["owner"], "queueProcessing") {
        return Err(error(StatusCode::CONFLICT, "native_queue_processing_unavailable"));
    }
    Ok(panel)
}

async fn queue_get(
    State(panel): State<Panel>,
    Path((harness, id)): Path<(String, String)>,
    Query(query): Query<HostQuery>,
) -> Result<Answer, Error> {
    let host = required("hostId", query.host_id.as_deref()).map_err(|e| bad(&e))?;
    let panel = queue_target(panel, &harness, &host, &id).await?;
    let value = panel.call("session_queue_get", queue_get_args(&host, &harness, &id)).await?;
    Ok(ok(value))
}

async fn queue_resume(
    State(panel): State<Panel>,
    Path((harness, id)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> Result<Answer, Error> {
    let request = parse_queue_resume(&body).map_err(|e| bad(&e))?;
    let panel = queue_target(panel, &harness, &request.host_id, &id).await?;
    match panel
        .call("session_queue_resume", queue_resume_args(&request, &harness, &id))
        .await
    {
        Ok(core) => {
            let (status, answer) = queue_resume_answer(&core, &request, &harness, &id);
            Ok((status, Json(answer)))
        }
        Err(e) => Ok(failed(e)),
    }
}
