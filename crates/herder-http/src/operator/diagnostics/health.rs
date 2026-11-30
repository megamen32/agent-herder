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
    let valid_harness = v.get("harness").is_none()
        || matches!(
            v["harness"].as_str(),
            Some("opencode" | "codex" | "hermes" | "zcode" | "fast-agent")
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
    let harness = v["harness"].as_str().unwrap_or("zcode");
    let (provider, model, reasoning) = match harness {
        "opencode" => ("minimax-coding-plan", "MiniMax-M3.1-Flash", "default"),
        "fast-agent" => ("minimax", "MiniMax-M3.1-Flash", "default"),
        "hermes" => ("openai-codex", "gpt-5.6-luna", "high"),
        "zcode" => (
            "account:zai-individual-coding-plan",
            "GLM-5.3-Flash",
            "high",
        ),
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error":"unsupported_health_execution_profile"})),
            );
        }
    };
    let execution = &v["execution"];
    if [
        ("runtime", harness),
        ("provider", provider),
        ("model", model),
        ("reasoning", reasoning),
        ("topic", "health"),
    ]
    .iter()
    .any(|(k, value)| execution[*k].as_str().map(str::trim) != Some(*value))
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
        matches!(
            v.as_str(),
            Some("codex" | "zcode" | "opencode" | "fast-agent")
        )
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
                            || (!host_ok && (harness == "opencode" || r.get("hostId").is_some()))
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
