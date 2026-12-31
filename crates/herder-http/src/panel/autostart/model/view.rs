use super::*;

/// The global settings as the UI reads them.
pub fn global_view(file: &File, persisted: bool) -> Value {
    let mut view = serde_json::to_value(file).unwrap_or_default();
    if let Some(fields) = view.as_object_mut() {
        fields.insert("source".into(), json!(source_label(persisted)));
        fields.insert("waitForQuotaSource".into(), json!(global_source(persisted)));
    }
    view
}
pub fn harness_view(file: &File, persisted: bool, harness: &str) -> Value {
    let quota = quota_json(&quota_view(file, harness, None, persisted), harness);
    let base = match file.harnesses.iter().find(|r| r.harness == harness) {
        Some(row) => json!({
            "harness": harness,
            "enabled": row.enabled,
            "source": "harness",
            "updatedAt": row.updated_at,
        }),
        None => json!({
            "harness": harness,
            "enabled": file.enabled,
            "source": global_source(persisted),
        }),
    };
    merged(base, quota)
}
pub fn session_view(file: &File, persisted: bool, target: &Target) -> Value {
    let session = Some((target.session_id.as_str(), target.cwd.as_str()));
    let quota = quota_json(
        &quota_view(file, &target.harness, session, persisted),
        &target.harness,
    );
    let aliases: Vec<&SessionRow> = file
        .sessions
        .iter()
        .filter(|r| r.harness == target.harness && r.session_id == target.session_id)
        .collect();
    let base = match resolve_session_override(&aliases, &target.cwd) {
        Some(row) => json!({
            "enabled": row.enabled,
            "source": "session",
            "cwd": row.cwd,
            "updatedAt": row.updated_at,
        }),
        None => match file.harnesses.iter().find(|r| r.harness == target.harness) {
            Some(row) => json!({
                "enabled": row.enabled,
                "source": "harness",
                "cwd": target.cwd,
                "updatedAt": row.updated_at,
            }),
            None => json!({
                "enabled": file.enabled,
                "source": global_source(persisted),
                "cwd": target.cwd,
            }),
        },
    };
    let mut view = merged(base, quota);
    view["harness"] = json!(target.harness);
    view["sessionId"] = json!(target.session_id);
    view
}
struct QuotaView {
    wait: bool,
    fallback: bool,
    source: &'static str,
    override_value: Option<bool>,
}
/// The newest session override wins. At an exact timestamp tie, an opt-out wins,
/// then the row recorded under the canonical cwd, then the first row.
fn resolve_session_override<'a>(rows: &[&'a SessionRow], cwd: &str) -> Option<&'a SessionRow> {
    let newest = rows.iter().map(|row| stamp(&row.updated_at)).max()?;
    let tied: Vec<&'a SessionRow> = rows
        .iter()
        .copied()
        .filter(|row| stamp(&row.updated_at) == newest)
        .collect();
    tied.iter()
        .copied()
        .find(|row| !row.enabled)
        .or_else(|| tied.iter().copied().find(|row| same_cwd(&row.cwd, cwd)))
        .or_else(|| tied.first().copied())
}
/// The quota setting that applies: session, then harness, then global.
fn quota_view(
    file: &File,
    harness: &str,
    session: Option<(&str, &str)>,
    persisted: bool,
) -> QuotaView {
    let session_row = session.and_then(|(id, cwd)| {
        file.wait_for_quota_sessions
            .iter()
            .find(|r| r.harness == harness && r.session_id == id && same_cwd(&r.cwd, cwd))
    });
    if let Some(row) = session_row {
        return QuotaView {
            wait: row.wait_for_quota,
            fallback: row.fallback_for_quota,
            source: "session",
            override_value: Some(row.wait_for_quota),
        };
    }
    if let Some(row) = file
        .wait_for_quota_harnesses
        .iter()
        .find(|r| r.harness == harness)
    {
        return QuotaView {
            wait: row.wait_for_quota,
            fallback: row.fallback_for_quota,
            source: "harness",
            override_value: Some(row.wait_for_quota),
        };
    }
    QuotaView {
        wait: file.wait_for_quota,
        fallback: file.fallback_for_quota,
        source: global_source(persisted),
        override_value: None,
    }
}
fn quota_json(view: &QuotaView, harness: &str) -> Value {
    let mut quota = json!({
        "waitForQuota": view.wait,
        "fallbackForQuota": fallback_for(harness, view.fallback),
        "waitForQuotaSource": view.source,
    });
    if let Some(value) = view.override_value {
        quota["waitForQuotaOverride"] = json!(value);
    }
    quota
}
/// Codex waits for the original model only, so it never reports a fallback.
fn fallback_for(harness: &str, fallback: bool) -> bool {
    !herder::adapters::profiles::profile(harness).thread_binding && fallback
}
fn source_label(persisted: bool) -> &'static str {
    if persisted { "persisted" } else { "default" }
}
fn global_source(persisted: bool) -> &'static str {
    if persisted { "global" } else { "default" }
}
fn stamp(value: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(value).map_or(i64::MIN, |at| at.timestamp_millis())
}
fn merged(base: Value, extra: Value) -> Value {
    let mut out = base;
    if let (Some(target), Value::Object(fields)) = (out.as_object_mut(), extra) {
        target.extend(fields);
    }
    out
}
