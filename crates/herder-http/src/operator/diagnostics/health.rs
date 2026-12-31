//! Notice Place launches require the project policy, incident binding and plan
//! receipt. Generic session creation cannot attest those steps.
use axum::{
    Json,
    http::{HeaderMap, StatusCode, header},
};
use serde_json::{Value, json};

pub(super) async fn remediate(
    headers: HeaderMap,
    Json(v): Json<Value>,
) -> (StatusCode, Json<Value>) {
    if std::env::var("NOTICEPLACE_HEALTH_REMEDIATION_REQUIRE_BEARER").as_deref() == Ok("1") {
        let token = std::env::var("NOTICEPLACE_HEALTH_LAUNCH_TOKEN")
            .ok()
            .filter(|s| !s.trim().is_empty());
        let presented = headers
            .get(header::AUTHORIZATION)
            .and_then(|h| h.to_str().ok())
            .and_then(|h| h.strip_prefix("Bearer "));
        if token.is_none() || token.as_deref() != presented {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error":"health_bearer_required"})),
            );
        }
    }
    let id = v["incident_id"].as_str().unwrap_or("");
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"invalid_incident_id"})),
        );
    }
    if !matches!(v["plan_id"].as_str(), Some("observe" | "repair" | "verify")) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"invalid_plan_id"})),
        );
    }
    let valid_harness = v.get("harness").is_none_or(|value|
        value.as_str().is_some_and(herder::domain::adapter::valid_harness_id)
    );
    let text_ok = |key: &str, n: usize| {
        v[key]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty() && s.chars().count() <= n)
    };
    if !valid_harness
        || !v["cwd"].as_str().is_some_and(|s| s.starts_with('/'))
        || !text_ok("name", 128)
        || !text_ok("message", 32_000)
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"invalid_health_launch_parameters"})),
        );
    }
    // A health execution profile is deployment data, not a harness preset.
    // These routes still do not launch anything without the incident authority.
    let settings = std::env::var("NOTICEPLACE_HEALTH_EXECUTION_PROFILE")
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok());
    if let Some(settings) = settings.as_ref()
        && !matches_execution(settings, &v)
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"invalid_health_execution_profile"})),
        );
    }
    let source_id = |v: &Value| {
        v.as_str().is_some_and(|id| {
            !id.trim().is_empty() && id.len() <= 512 && !id.chars().any(char::is_control)
        })
    };
    let source_harness = |v: &Value| {
        v.as_str().is_some_and(herder::domain::adapter::valid_harness_id)
    };
    if v.get("sourceSessionId").is_some_and(|id| !source_id(id))
        || v.get("sourceHarness").is_some_and(|h| !source_harness(h))
        || v.get("sourceSessions").is_some_and(|refs| {
            refs.as_array().is_none_or(|rows| {
                rows.len() > 32
                    || rows.iter().any(|r| {
                        let host_ok = r["hostId"].as_str().is_some_and(|h| {
                            h.len() <= 128
                                && h.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
                                && h.bytes()
                                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                        });
                        !source_id(&r["sessionId"])
                            || !source_harness(&r["harness"])
                            || (!host_ok && (settings.as_ref().is_some_and(|s| s["requireSourceHost"] == true) || r.get("hostId").is_some()))
                    })
            })
        })
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"invalid_health_source_sessions"})),
        );
    }
    // The TS dispatcher reserves (project, operationId, harness) and consults
    // the incident source-group binding before choosing an existing session
    // or admitting create. A create request_key alone cannot reconcile an
    // already accepted TS launch or a pending admission for the same source.
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(
            json!({"ok":false,"available":false,"applied":false,"error":"incident_launch_authority_unavailable","requiredOwner":"ProjectLaunchDispatcher","requiredOperations":["readIncidentBinding","reserveProjectAttempt","resolveIncidentSourceSession","rememberLaunchHealthPlan"],"admission":"not_attempted"}),
        ),
    )
}


fn matches_execution(settings: &Value, request: &Value) -> bool {
    let Some(runtime) = settings["runtime"].as_str().filter(|id|
        herder::domain::adapter::valid_harness_id(id)
    ) else {
        return false;
    };
    request.get("harness").is_none_or(|value| value == runtime)
        && request["execution"]["topic"] == "health"
        && ["runtime", "provider", "model", "reasoning"].into_iter().all(|key|
            settings[key].as_str().is_some_and(|expected| !expected.is_empty()
                && request["execution"][key].as_str().map(str::trim) == Some(expected))
        )
}

#[test]
fn health_profile_matches_runtime_configuration_not_adapter_names() {
    let settings = json!({"runtime":"fixture-runtime","provider":"test","model":"small","reasoning":"low"});
    let mut launch = json!({"harness":"fixture-runtime","execution":settings.clone()});
    launch["execution"]["topic"] = json!("health");
    assert!(matches_execution(&settings, &launch));
    launch["execution"]["model"] = json!("other");
    assert!(!matches_execution(&settings, &launch));
}
