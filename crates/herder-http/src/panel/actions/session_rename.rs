//! Separate explicit rename; no label save route invokes native controls.
use super::*;
use herder::application::scoped_stop::session_rename::{valid_operation, valid_title};

pub(super) async fn get(
    State(panel): State<Panel>,
    Path((harness, id)): Path<(String, String)>,
    Query(query): Query<HostQuery>,
) -> Result<Answer, Error> {
    let host = query.host_id.ok_or_else(|| bad("hostId is required"))?;
    run(panel, harness, id, host, None).await
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Change {
    host_id: String,
    operation_id: String,
    expected_prior_title: String,
    title: String,
    #[serde(default)]
    prior_unknown_acknowledged: bool,
}
pub(super) async fn post(
    State(panel): State<Panel>,
    Path((harness, id)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> Result<Answer, Error> {
    let c: Change = serde_json::from_value(body).map_err(|_| bad("invalid rename request"))?;
    if !valid_operation(&c.operation_id)
        || !valid_title(&c.expected_prior_title)
        || !valid_title(&c.title)
        || c.title == c.expected_prior_title
    {
        return Err(bad("invalid rename request"));
    }
    let host = c.host_id.clone();
    run(panel, harness, id, host, Some(c)).await
}
async fn run(
    panel: Panel,
    harness: String,
    id: String,
    host: String,
    change: Option<Change>,
) -> Result<Answer, Error> {
    for (name, value, max) in [
        ("hostId", &host, MAX_HOST),
        ("harness", &harness, MAX_HOST),
        ("sessionId", &id, MAX_KEY),
    ] {
        if value.trim() != value {
            return Err(bad("invalid rename target"));
        }
        bounded(name, &json!(value), max).map_err(|e| bad(&e))?;
    }
    let (panel, mapping) = panel.target(&harness, Some(&host), &id).await?;
    if mapping["complete"] != true {
        return Err(error(StatusCode::CONFLICT, "unverified session"));
    }
    let target = json!({"hostId":host,"harness":harness,"sessionId":id});
    let unknown = || json!({"target":target,"state":"unknown"});
    let (Some(reference), Some(instance)) = (
        mapping["session_ref"].as_str(),
        mapping["owner"]["instance_ref"].as_str(),
    ) else {
        return Ok(ok(unknown()));
    };
    let result = panel
        .server
        .now()
        .panel_rename(
            reference.into(),
            instance.into(),
            host,
            harness,
            id,
            change.as_ref().map(|c| c.operation_id.clone()),
            change.as_ref().map(|c| c.expected_prior_title.clone()),
            change.as_ref().map(|c| c.title.clone()),
            change
                .as_ref()
                .is_some_and(|c| c.prior_unknown_acknowledged),
        )
        .await;
    let Some(value) = result
        .filter(|r| r.is_error != Some(true))
        .and_then(|r| r.structured_content)
        .filter(|v| v["target"] == target)
    else {
        return Ok(ok(unknown()));
    };
    let state = value["state"].as_str().unwrap_or("unknown");
    let mut projected = json!({"target":target,"state":state});
    match (change.as_ref(), state) {
        (None, "available") => {
            let Some(title) = value["title"].as_str().filter(|s| valid_title(s)) else {
                return Ok(ok(unknown()));
            };
            projected["title"] = json!(title);
            if let Some(prior) = value.get("priorUnknown") {
                let Some(known) = prior.as_bool() else {
                    return Ok(ok(unknown()));
                };
                if known {
                    projected["priorUnknown"] = json!(true);
                }
            }
        }
        (None, "unsupported" | "unavailable" | "unknown") => {}
        (Some(c), "confirmed")
            if value["operationId"] == c.operation_id
                && value["title"] == c.title
                && value["previousTitle"] == c.expected_prior_title =>
        {
            projected["operationId"] = json!(c.operation_id);
            projected["title"] = json!(c.title);
            projected["previousTitle"] = json!(c.expected_prior_title)
        }
        (Some(c), "not_attempted" | "unknown") if value["operationId"] == c.operation_id => {
            projected["operationId"] = json!(c.operation_id)
        }
        (Some(_), "unsupported") => {}
        _ => return Ok(ok(unknown())),
    }
    Ok(ok(projected))
}
