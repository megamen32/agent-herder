//! Pure decisions for Hermes AHAP methods (`src/adapters/hermes/adapter.ts`).
//! The shell (`mod.rs`, `job.rs`) reads state and environment, calls these, and applies the result.
use serde_json::{Value, json};

/// Environment lookup, injected so decisions stay free of process state.
pub(crate) type Env<'a> = &'a dyn Fn(&str) -> Option<String>;

const NO_BRIDGE_APPROVALS: &str = "Hermes MCP approval bridge is observation-only for this adapter";
const NO_BRIDGE_PERMISSIONS: &str = "Hermes permissions are not exposed by the public MCP bridge";
const NO_MODEL_SWITCH: &str = "Hermes public MCP surface does not expose model switching";
const BAD_MODEL: &str = "model must be a bounded non-empty string";
const MAX_MODEL_CHARS: usize = 128;
const NO_STOP: &str = "Hermes public MCP surface does not expose stop/cancel";

/// TS `errorResult` / success `{ok:true}` control reply.
pub(crate) fn control(error: Option<&str>) -> Value {
    match error {
        Some(e) => json!({"ok": false, "error": e}),
        None => json!({"ok": true}),
    }
}

/// Methods answered without job or gateway state. `gateway` is true when the Gateway route serves the call.
/// Returns `None` when the shell must dispatch the call itself.
pub(crate) fn stateless(method: &str, gateway: bool, env: Env) -> Option<Value> {
    match method {
        "respondPermission" => Some(control(Some(NO_BRIDGE_APPROVALS))),
        "setPermissions" => Some(control(Some(NO_BRIDGE_PERMISSIONS))),
        "recover" => Some(control(Some(
            "Hermes public MCP surface does not expose session recovery",
        ))),
        "forkSession" => Some(control(Some(
            "Hermes public MCP surface does not expose session fork",
        ))),
        "resumeSession" => Some(control(Some(
            "Hermes public MCP surface does not expose session resume",
        ))),
        // Events are pushed by the shell's job lifecycle; the subscription itself needs no reply.
        "subscribeEvents" => Some(Value::Null),
        "listModels" => Some(json!(models(env("HERMES_HEALTH_MODEL").as_deref()))),
        "getExecutionProfile" => Some(execution_profile(env)),
        "detach" if gateway => Some(detach(false)),
        // The CLI job route keeps no Hermes transcript archive: stdout/stderr are not retained.
        "getRawTranscript" if !gateway => Some(Value::Null),
        "stopSession" | "cancelTurn" if gateway => Some(control(Some(NO_STOP))),
        "terminate" if gateway => Some(control(Some(
            "Hermes public MCP surface does not expose session termination",
        ))),
        _ => None,
    }
}

/// TS `readModelCatalog` / `listModels`: the configured health model, trimmed, non-empty.
pub(crate) fn models(env_model: Option<&str>) -> Vec<String> {
    env_model
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_string)
        .into_iter()
        .collect()
}

/// TS `getExecutionProfile` with the env fallbacks; empty values fall back like JS `||`.
pub(crate) fn execution_profile(env: Env) -> Value {
    let pick = |key: &str, fallback: &str| {
        env(key)
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| fallback.to_string())
    };
    json!({
        "provider": pick("HERMES_HEALTH_PROVIDER", "openai-codex"),
        "reasoning": pick("HERMES_HEALTH_REASONING", "high"),
        "toolsets": pick("HERMES_HEALTH_TOOLSETS", "terminal"),
    })
}

/// TS `listSessions` local branch: an owned job row, filtered by a non-empty `cwd` option.
pub(crate) fn local_sessions(row: &Value, cwd: Option<&str>) -> Value {
    let wanted = cwd.filter(|c| !c.is_empty());
    if row.is_object() && wanted.is_none_or(|c| row["cwd"] == c) {
        json!([row])
    } else {
        json!([])
    }
}

/// TS `findNamedSessions` local branch: the row only when title and cwd match exactly.
pub(crate) fn named_local(row: &Value, name: &str, cwd: &str) -> Value {
    if row["title"] == name && row["cwd"] == cwd {
        json!([row])
    } else {
        json!([])
    }
}

/// TS `changeModel` for a CLI job: the stored model is the segment after the last `/`.
pub(crate) fn job_model(
    owned: bool,
    running: bool,
    requested: Option<&str>,
) -> Result<String, &'static str> {
    if !owned {
        return Err(NO_MODEL_SWITCH);
    }
    if running {
        return Err("Hermes job is already running");
    }
    let trimmed = requested.unwrap_or_default().trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_MODEL_CHARS {
        return Err(BAD_MODEL);
    }
    Ok(trimmed
        .rsplit_once('/')
        .map_or(trimmed, |(_, model)| model)
        .to_string())
}

/// TS `changeModel` for a Gateway session: the request must equal the selected model exactly.
pub(crate) fn gateway_model(selected: Option<&str>, requested: &str) -> Value {
    if selected == Some(requested) {
        control(None)
    } else {
        control(Some(
            "Hermes home session keeps its selected Gateway model; select it explicitly before dispatch",
        ))
    }
}

/// TS `detach`: an owned CLI job cannot be detached; anything else detaches (stopping a running job).
pub(crate) fn detach(owned: bool) -> Value {
    if owned {
        control(Some(
            "Hermes CLI jobs cannot be detached while preserving their process",
        ))
    } else {
        control(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subscribe_is_acknowledged_by_both_routes() {
        let none = env_of(&[]);
        assert_eq!(
            stateless("subscribeEvents", false, &none),
            Some(Value::Null)
        );
        assert_eq!(stateless("subscribeEvents", true, &none), Some(Value::Null));
    }

    #[test]
    fn raw_transcript_is_gateway_only() {
        let none = env_of(&[]);
        assert_eq!(
            stateless("getRawTranscript", false, &none),
            Some(Value::Null)
        );
        assert_eq!(stateless("getRawTranscript", true, &none), None);
        assert_eq!(stateless("isReady", true, &none), None);
    }

    fn env_of(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |k: &str| {
            pairs
                .iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| v.to_string())
        }
    }

    #[test]
    fn control_table() {
        assert_eq!(control(None), json!({"ok": true}));
        assert_eq!(control(Some("nope")), json!({"ok": false, "error": "nope"}));
    }

    #[test]
    fn bridge_gaps_answer_like_ts() {
        let none = env_of(&[]);
        for (method, error) in [
            ("respondPermission", Some(NO_BRIDGE_APPROVALS)),
            ("setPermissions", Some(NO_BRIDGE_PERMISSIONS)),
            (
                "recover",
                Some("Hermes public MCP surface does not expose session recovery"),
            ),
            (
                "forkSession",
                Some("Hermes public MCP surface does not expose session fork"),
            ),
            (
                "resumeSession",
                Some("Hermes public MCP surface does not expose session resume"),
            ),
        ] {
            for gateway in [false, true] {
                assert_eq!(
                    stateless(method, gateway, &none),
                    Some(control(error)),
                    "{method} gateway={gateway}"
                );
            }
        }
    }

    #[test]
    fn gateway_only_answers_are_scoped_to_the_gateway() {
        let none = env_of(&[]);
        let cases: [(&str, Option<Value>); 4] = [
            ("detach", Some(json!({"ok": true}))),
            (
                "stopSession",
                Some(control(Some(
                    "Hermes public MCP surface does not expose stop/cancel",
                ))),
            ),
            (
                "cancelTurn",
                Some(control(Some(
                    "Hermes public MCP surface does not expose stop/cancel",
                ))),
            ),
            (
                "terminate",
                Some(control(Some(
                    "Hermes public MCP surface does not expose session termination",
                ))),
            ),
        ];
        for (method, expected) in cases {
            assert_eq!(stateless(method, true, &none), expected, "{method} gateway");
            assert_eq!(
                stateless(method, false, &none),
                None,
                "{method} job route must stay with the shell"
            );
        }
        for method in ["listSessions", "getSessionMessages", "getTranscript"] {
            assert_eq!(
                stateless(method, true, &none),
                None,
                "{method} is observed by the Gateway route"
            );
        }
        assert_eq!(stateless("sendMessage", true, &none), None);
        assert_eq!(stateless("getSession", true, &none), None);
    }

    #[test]
    fn listed_models_and_profile_follow_env_rules() {
        assert_eq!(models(Some("  gpt-x  ")), vec!["gpt-x".to_string()]);
        for raw in [None, Some(""), Some("   ")] {
            assert!(models(raw).is_empty(), "{raw:?}");
        }
        let defaults = env_of(&[]);
        assert_eq!(
            execution_profile(&defaults),
            json!({"provider": "openai-codex", "reasoning": "high", "toolsets": "terminal"})
        );
        let set = env_of(&[
            ("HERMES_HEALTH_PROVIDER", "anthropic"),
            ("HERMES_HEALTH_REASONING", ""),
        ]);
        assert_eq!(
            execution_profile(&set),
            json!({"provider": "anthropic", "reasoning": "high", "toolsets": "terminal"})
        );
        assert_eq!(
            stateless(
                "listModels",
                false,
                &env_of(&[("HERMES_HEALTH_MODEL", "m1")])
            ),
            Some(json!(["m1"]))
        );
        assert_eq!(stateless("listModels", true, &defaults), Some(json!([])));
    }

    #[test]
    fn local_sessions_table() {
        let row = json!({"id": "hermes-job-1", "cwd": "/a", "title": "t", "status": "idle"});
        assert_eq!(local_sessions(&row, None), json!([row]));
        assert_eq!(local_sessions(&row, Some("/a")), json!([row]));
        assert_eq!(local_sessions(&row, Some("/b")), json!([]));
        assert_eq!(local_sessions(&Value::Null, None), json!([]));
    }

    #[test]
    fn named_local_matches_title_and_cwd_exactly() {
        let row = json!({"id": "hermes-job-1", "cwd": "/a", "title": "ops"});
        assert_eq!(named_local(&row, "ops", "/a"), json!([row]));
        assert_eq!(named_local(&row, "Ops", "/a"), json!([]));
        assert_eq!(named_local(&row, "ops", "/b"), json!([]));
        assert_eq!(named_local(&Value::Null, "ops", "/a"), json!([]));
    }

    #[test]
    fn job_model_table() {
        let long = "x".repeat(129);
        let bounded = "x".repeat(128);
        let cases: [(bool, bool, Option<&str>, Result<&str, &str>); 8] = [
            (
                false,
                false,
                Some("m"),
                Err("Hermes public MCP surface does not expose model switching"),
            ),
            (true, true, Some("m"), Err("Hermes job is already running")),
            (
                true,
                false,
                None,
                Err("model must be a bounded non-empty string"),
            ),
            (
                true,
                false,
                Some("   "),
                Err("model must be a bounded non-empty string"),
            ),
            (
                true,
                false,
                Some(long.as_str()),
                Err("model must be a bounded non-empty string"),
            ),
            (true, false, Some(bounded.as_str()), Ok(bounded.as_str())),
            (true, false, Some(" openai/gpt-5 "), Ok("gpt-5")),
            (true, false, Some("plain"), Ok("plain")),
        ];
        for (owned, running, requested, expected) in cases {
            let want = expected.map(str::to_string).map_err(|e| e);
            assert_eq!(job_model(owned, running, requested), want, "{requested:?}");
        }
    }

    #[test]
    fn gateway_model_requires_exact_selection() {
        assert_eq!(gateway_model(Some("gpt-x"), "gpt-x"), json!({"ok": true}));
        assert_eq!(
            gateway_model(Some("gpt-x"), "gpt-y"),
            control(Some(
                "Hermes home session keeps its selected Gateway model; select it explicitly before dispatch"
            ))
        );
        assert!(gateway_model(None, "gpt-x")["ok"] == false);
    }

    #[test]
    fn detach_table() {
        assert_eq!(detach(false), json!({"ok": true}));
        assert_eq!(
            detach(true),
            control(Some(
                "Hermes CLI jobs cannot be detached while preserving their process"
            ))
        );
    }
}
