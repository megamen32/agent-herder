use super::{Connection, Result, now, storage};
use reqwest::{Client, RequestBuilder, StatusCode};
use serde_json::{Value, json};
use std::time::Duration;

// A failed or oversized JSON body still proves that the center answered.
async fn leg(request: RequestBuilder) -> (Option<StatusCode>, Value) {
    let Ok(mut response) = request.header("accept", "application/json").send().await else {
        return (None, Value::Null);
    };
    let status = Some(response.status());
    if !response.status().is_success() {
        return (status, Value::Null);
    }
    let mut bytes = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) if bytes.len() + chunk.len() <= 65536 => {
                bytes.extend_from_slice(&chunk)
            }
            Ok(None) => break,
            _ => return (status, Value::Null),
        }
    }
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}
pub(super) async fn check(
    record: &Connection,
    token: Option<&str>,
    project: &str,
) -> Result<Value> {
    let client = Client::builder()
        .timeout(Duration::from_secs(8))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| storage())?;
    let base = record.center_url.trim_end_matches('/');
    let scoped = |path: &str| {
        let request = client.get(format!("{base}{path}"));
        match token {
            Some(t) if !t.is_empty() => request.bearer_auth(t),
            _ => request,
        }
    };
    let (health, body) = leg(scoped("/health")).await;
    let mut authorized = health.is_some_and(|s| s.is_success()) && body.is_object();
    let mut status = health.filter(|_| authorized);
    let mut reachable = health.is_some();
    if !authorized && !project.is_empty() {
        let (mutes, _) = leg(scoped("/v1/mutes").query(&[("project", project)])).await;
        reachable |= mutes.is_some();
        authorized = mutes.is_some_and(|s| s.is_success());
        status = mutes;
    }
    let (instructions, contract) = leg(client.get(format!("{base}/v1/instructions"))).await;
    reachable |= instructions.is_some();
    // The remote service can echo its Authorization header. Keep it out of the report.
    let safe = |s: &&str| {
        token
            .filter(|t| !t.is_empty())
            .is_none_or(|t| !s.contains(t))
    };
    let schema = contract["schema"]
        .as_str()
        .or(body["schema"].as_str())
        .filter(safe);
    let purpose = record.purpose == "noticeplace.health-analysis";
    let compatible = purpose
        && matches!(
            schema,
            Some("noticeplace.instructions.v1" | "notify.health.v1")
        );
    let detail = if !reachable {
        "Центр не ответил"
    } else if !authorized {
        "Центр не подтвердил авторизацию"
    } else if !compatible {
        "Авторизация подтверждена. Совместимость не подтверждена"
    } else {
        "Центр подтвердил авторизацию и совместимость"
    };
    let mut result = json!({"reachable":reachable,"authorized":authorized,"compatible":compatible,"purposeAccepted":purpose,"checkedAt":now(),"detail":detail});
    if let Some(s) = status {
        result["status"] = json!(s.as_u16())
    }
    if let Some(s) = schema {
        result["centerSchema"] = json!(s)
    }
    if let Some(s) = body["status"].as_str().filter(safe) {
        result["centerStatus"] = json!(s)
    }
    if !project.is_empty() {
        result["project"] = json!(project)
    }
    Ok(result)
}
