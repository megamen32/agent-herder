//! The per-session autopilot switches (`sessions.json`) and their read views:
//! one session's state, and the overview of switched-on sessions. Pure: the file
//! is passed in and the changed file comes back out.
use super::policy::{Effective, allows, enabled, harness_names, is_harness};
use serde_json::{Value, json};

pub(super) fn empty_file() -> Value {
    json!({"version": 1, "sessions": []})
}

pub(super) fn valid_file(file: &Value) -> bool {
    file["version"].as_u64() == Some(1) && file["sessions"].is_array()
}

fn same(row: &Value, harness: &str, id: &str) -> bool {
    row["harness"].as_str() == Some(harness) && row["sessionId"].as_str() == Some(id)
}

pub(super) fn find<'a>(file: &'a Value, harness: &str, id: &str) -> Option<&'a Value> {
    file["sessions"].as_array()?.iter().find(|row| same(row, harness, id))
}

/// A target the autopilot can switch: a known harness and a non-empty session ID.
pub(super) fn is_target(harness: &str, id: &str) -> bool {
    is_harness(harness) && !id.trim().is_empty()
}

/// The body of `PUT .../sessions/...`: the switch and the project path it applies to.
pub(super) fn parse_put(body: &Value) -> Result<(bool, String), &'static str> {
    let enabled = body["enabled"].as_bool().ok_or("enabled and cwd are required")?;
    let cwd = body["cwd"]
        .as_str()
        .filter(|cwd| !cwd.trim().is_empty())
        .ok_or("enabled and cwd are required")?;
    Ok((enabled, cwd.to_owned()))
}

/// The project path a session is reported under: the query, else the stored row, else `/`.
pub(super) fn effective_cwd(query: Option<String>, row: Option<&Value>) -> String {
    query
        .filter(|cwd| !cwd.is_empty())
        .or_else(|| row.and_then(|r| r["cwd"].as_str()).map(str::to_owned))
        .unwrap_or_else(|| "/".to_owned())
}

/// Set one session's switch, keeping any notice binding the row already carries.
pub(super) fn put(file: &Value, harness: &str, id: &str, cwd: &str, enabled: bool, updated_at: &str) -> Value {
    let mut row = find(file, harness, id).and_then(Value::as_object).cloned().unwrap_or_default();
    row.insert("harness".into(), json!(harness));
    row.insert("sessionId".into(), json!(id));
    row.insert("cwd".into(), json!(cwd));
    row.insert("enabled".into(), json!(enabled));
    row.insert("executor".into(), json!("rust"));
    row.insert("updatedAt".into(), json!(updated_at));
    let mut rows = file["sessions"].as_array().cloned().unwrap_or_default();
    match rows.iter().position(|r| same(r, harness, id)) {
        Some(index) => rows[index] = Value::Object(row),
        None => rows.push(Value::Object(row)),
    }
    with_rows(file, rows)
}

/// Drop one session's switch so it inherits again. A row that still carries a notice
/// binding stays, without its switch; any other row is removed.
pub(super) fn reset(file: &Value, harness: &str, id: &str) -> Value {
    let rows = file["sessions"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|row| {
            if !same(&row, harness, id) {
                return Some(row);
            }
            let bound = ["noticeIncident", "noticeAttempt"]
                .iter()
                .any(|key| row.get(*key).is_some_and(|v| !v.is_null()));
            if !bound {
                return None;
            }
            let mut kept = row.as_object().cloned().unwrap_or_default();
            kept.remove("enabled");
            Some(Value::Object(kept))
        })
        .collect();
    with_rows(file, rows)
}

fn with_rows(file: &Value, rows: Vec<Value>) -> Value {
    let mut next = file.clone();
    next["sessions"] = Value::Array(rows);
    next
}

/// The `GET`/`PUT`/`DELETE` body for one session. A stored switch is the session's own;
/// without one the session follows the policy, or the harness default.
pub(super) fn view(harness: &str, id: &str, row: Option<&Value>, effective: &Effective, cwd: &str) -> Value {
    let mut out = json!({"harness": harness, "sessionId": id});
    match row.and_then(|r| r["enabled"].as_bool()) {
        Some(on) => {
            out["enabled"] = json!(on);
            out["source"] = json!("session");
        }
        None => {
            out["enabled"] = json!(allows(effective, harness, id, cwd));
            out["source"] = json!(inherited_source(effective, harness));
        }
    }
    if let Some(row) = row {
        for key in ["cwd", "updatedAt"] {
            if let Some(value) = row.get(key).filter(|v| v.is_string()) {
                out[key] = value.clone();
            }
        }
    }
    out
}

fn inherited_source(effective: &Effective, harness: &str) -> &'static str {
    if effective.source == "persisted" || effective.source == "legacy" {
        "policy"
    } else if harness == effective.binding.harness {
        "plugin-default"
    } else {
        "default"
    }
}

/// The `GET /api/autopilot/overview` body: global switch, enabled harnesses, switched-on sessions.
pub(super) fn overview(effective: &Effective, file: &Value) -> Value {
    let sessions: Vec<Value> = file["sessions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["enabled"].as_bool() == Some(true))
        .map(|row| json!({"harness": row["harness"], "sessionId": row["sessionId"]}))
        .collect();
    json!({
        "global": enabled(&effective.policy),
        "harnesses": harness_names(&effective.policy),
        "sessions": sessions,
    })
}

#[cfg(test)]
mod tests {
    use super::super::policy::{self, Loaded, Persisted, ScopeBinding, default_policy};
    use super::*;

    fn resolve(loaded: Loaded, legacy: Option<policy::Legacy>) -> Effective {
        policy::resolve(loaded, legacy, ScopeBinding::from_settings(None, None))
    }

    fn effective(enabled: bool, harnesses: &[&str]) -> Effective {
        let mut policy = default_policy();
        policy["enabled"] = json!(enabled);
        policy["harnesses"] = json!(harnesses);
        resolve(Loaded::Valid(Persisted { revision: "r1-x".into(), policy }), None)
    }

    #[test]
    fn put_inserts_then_replaces_one_row_and_keeps_notice_binding() {
        let file = empty_file();
        let first = put(&file, "claude", "s1", "/w", true, "t1");
        assert_eq!(first["sessions"].as_array().unwrap().len(), 1);
        assert_eq!(first["sessions"][0]["executor"], "rust");
        let bound = json!({"version": 1, "sessions": [{"harness": "claude", "sessionId": "s1", "cwd": "/w",
            "enabled": true, "noticeIncident": {"incidentId": "i"}, "updatedAt": "t0"}], "launchPlans": {"k": "v"}});
        let second = put(&bound, "claude", "s1", "/w", false, "t2");
        let row = find(&second, "claude", "s1").unwrap();
        assert_eq!((row["enabled"].clone(), row["updatedAt"].clone()), (json!(false), json!("t2")));
        assert_eq!(row["noticeIncident"]["incidentId"], "i");
        assert_eq!(second["launchPlans"]["k"], "v", "unknown file sections survive");
        let other = put(&bound, "codex", "s2", "/w", true, "t3");
        assert_eq!(other["sessions"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn reset_removes_plain_rows_and_keeps_bound_ones_without_a_switch() {
        let file = json!({"version": 1, "sessions": [
            {"harness": "claude", "sessionId": "plain", "cwd": "/w", "enabled": true},
            {"harness": "claude", "sessionId": "bound", "cwd": "/w", "enabled": true, "noticeAttempt": {"attemptId": "a"}},
        ]});
        let plain = reset(&file, "claude", "plain");
        assert!(find(&plain, "claude", "plain").is_none());
        let bound = reset(&file, "claude", "bound");
        let row = find(&bound, "claude", "bound").unwrap();
        assert!(row.get("enabled").is_none());
        assert_eq!(row["noticeAttempt"]["attemptId"], "a");
    }

    #[test]
    fn view_reports_own_switch_or_inherited_state() {
        let policy_on = effective(true, &["claude"]);
        let row = json!({"harness": "claude", "sessionId": "s1", "cwd": "/w", "enabled": false, "updatedAt": "t"});
        let cases = [
            (&policy_on, Some(&row), "claude", "session", false),
            (&policy_on, None, "claude", "policy", true),
            (&policy_on, None, "opencode", "policy", false),
            (&effective(false, &["codex"]), None, "codex", "policy", false),
        ];
        for (eff, existing, harness, source, enabled) in cases {
            let view = view(harness, "s1", existing, eff, "/w");
            assert_eq!(view["source"], source, "{harness}");
            assert_eq!(view["enabled"], json!(enabled), "{harness}");
        }
        let default = resolve(Loaded::Absent, None);
        assert_eq!(view("codex", "s1", None, &default, "/w")["source"], "plugin-default");
        assert_eq!(view("claude", "s1", None, &default, "/w")["source"], "default");
        let with_cwd = view("claude", "s1", Some(&row), &policy_on, "/w");
        assert_eq!(with_cwd["cwd"], "/w");
        assert_eq!(with_cwd["updatedAt"], "t");
    }

    #[test]
    fn overview_lists_only_switched_on_sessions() {
        let file = json!({"version": 1, "sessions": [
            {"harness": "claude", "sessionId": "a", "enabled": true},
            {"harness": "codex", "sessionId": "b", "enabled": false},
            {"harness": "codex", "sessionId": "c"},
        ]});
        let body = overview(&effective(true, &["claude", "codex"]), &file);
        assert_eq!(body["global"], true);
        assert_eq!(body["harnesses"], json!(["claude", "codex"]));
        assert_eq!(body["sessions"], json!([{"harness": "claude", "sessionId": "a"}]));
        assert_eq!(overview(&resolve(Loaded::Absent, None), &empty_file())["global"], false);
    }

    #[test]
    fn request_parsing_rejects_missing_fields_and_malformed_harness_ids() {
        assert_eq!(parse_put(&json!({"enabled": true, "cwd": "/w"})), Ok((true, "/w".to_owned())));
        for body in [json!({"cwd": "/w"}), json!({"enabled": "yes", "cwd": "/w"}), json!({"enabled": true, "cwd": "  "})] {
            assert!(parse_put(&body).is_err(), "{body}");
        }
        assert!(is_target("claude", "s1"));
        assert!(!is_target("claude", " "));
        assert!(is_target("fixture-adapter", "s1"));
        assert!(!is_target("bad id", "s1"));
        assert_eq!(effective_cwd(Some("/q".into()), None), "/q");
        assert_eq!(effective_cwd(Some(String::new()), Some(&json!({"cwd": "/r"}))), "/r");
        assert_eq!(effective_cwd(None, None), "/");
    }
}
