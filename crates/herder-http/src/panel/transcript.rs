//! `GET /api/sessions/{harness}/{id}/transcript`: the paged chat history the
//! web UI reads for local sessions. The native page comes from
//! `session_messages`; `herder_http::history` shapes it.
use super::*;
use herder_http::history::{parse_cursor, parse_limit, transcript_body};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TranscriptQuery {
    #[serde(alias = "runtimeHostId")]
    host_id: Option<String>,
    limit: Option<String>,
    order: Option<String>,
    cursor: Option<String>,
}

pub(super) async fn transcript(
    State(panel): State<Panel>,
    Path((harness, id)): Path<(String, String)>,
    Query(query): Query<TranscriptQuery>,
) -> Result<Json<Value>, Error> {
    let bad = |code: &str| error(StatusCode::BAD_REQUEST, code);
    let latest = match query.order.as_deref() {
        None => false,
        Some("latest") => true,
        Some(_) => return Err(bad("Unsupported transcript order")),
    };
    let limit = parse_limit(query.limit.as_deref()).map_err(bad)?;
    let offset = parse_cursor(query.cursor.as_deref()).map_err(bad)?;
    let (panel, context) = panel
        .target(&harness, query.host_id.as_deref(), &id)
        .await?;
    let page = panel.call("session_list", json!({})).await?;
    let row = page["sessions"]
        .as_array()
        .and_then(|rows| {
            rows.iter()
                .find(|r| r["session_ref"] == context["session_ref"])
        })
        .ok_or_else(|| error(StatusCode::CONFLICT, "unverified session"))?;
    let session = panel.row(row)?;
    let result = panel
        .call(
            "session_messages",
            json!({"session_ref": context["session_ref"]}),
        )
        .await?;
    let messages = result
        .pointer("/page/messages")
        .or_else(|| result.get("messages"))
        .and_then(Value::as_array)
        .ok_or_else(|| error(StatusCode::BAD_GATEWAY, "invalid messages"))?;
    let complete = result.pointer("/page/complete") == Some(&Value::Bool(true));
    let mut body = transcript_body(&session, messages, complete, limit, offset, latest);
    // Display evidence comes only from the scoped owner read for this session,
    // never from generic account quota telemetry or an older transcript page.
    // The owner has already verified native end coverage; Codex keeps its
    // ordinary transcript completeness contract separate from this evidence.
    if latest && offset == 0 && result["session_ref"] == context["session_ref"]
        && result["quota_stop"]["state"] == "waiting_for_quota"
        && result["quota_stop"]["messageId"].is_string()
        && result["quota_stop"]["observedAtMs"].as_u64().is_some()
    {
        body["transcript"]["quotaStop"] = result["quota_stop"].clone();
    }
    Ok(Json(body))
}
