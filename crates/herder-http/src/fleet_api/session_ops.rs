//! Session detail, control and listing handlers.

use super::*;

pub(super) async fn session_details(
    State(fleet): State<Arc<Fleet>>,
    Query(q): Query<Params>,
) -> Result<Json<Value>, ApiError> {
    let host = q.get("hostId").cloned();
    let details = control(fleet, q, json!({"operation":"details"}), false).await?;
    Ok(Json(json!({"hostId":host,"details":details.0})))
}
pub(super) async fn read_control(
    State(fleet): State<Arc<Fleet>>,
    Query(q): Query<Params>,
) -> Result<Json<Value>, ApiError> {
    let mut value = json!(q);
    if let Some(raw) = q.get("limit") {
        value["limit"] = json!(
            raw.parse::<u64>()
                .map_err(|_| invalid("inventory_page_limit"))?
        );
    }
    control(fleet, q, value, false).await
}
pub(super) async fn write_control(
    State(fleet): State<Arc<Fleet>>,
    Query(q): Query<Params>,
    Json(value): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    control(fleet, q, value, true).await
}

pub(super) async fn sessions(
    state: State<Arc<Fleet>>,
    Query(mut q): Query<Params>,
) -> Result<Json<Value>, ApiError> {
    let limit = q
        .remove("limit")
        .map(|s| s.parse::<usize>())
        .transpose()
        .map_err(|_| invalid("fleet_limit_invalid"))?
        .unwrap_or(12);
    if !(1..=12).contains(&limit) {
        return Err(invalid("fleet_limit_invalid"));
    }
    let directory = directory(state, Query(q), true).await?.0;
    let mut groups = Vec::new();
    let mut complete = true;
    let mut total = 0;
    for page in directory["pages"].as_array().into_iter().flatten() {
        complete &= page["partial"] == false;
        total += page["total"].as_u64().unwrap_or_default() as usize;
        let mut group = page["sessions"].as_array().cloned().unwrap_or_default();
        group.sort_by(|a, b| b["lastActivity"].as_str().cmp(&a["lastActivity"].as_str()));
        groups.push(group);
    }
    let mut sessions = Vec::new();
    for i in 0..limit {
        for group in &groups {
            if sessions.len() >= limit {
                break;
            }
            if let Some(session) = group.get(i) {
                let mut row = session.clone();
                let a = &session["address"];
                row["key"] =
                    json!(json!([a["hostId"], a["harness"], a["nativeSessionId"]]).to_string());
                sessions.push(row);
            }
        }
    }
    let limited = total > sessions.len();
    Ok(Json(
        json!({"hosts":directory["hosts"],"sessions":sessions,"limited":limited,"complete":complete&&!limited}),
    ))
}
