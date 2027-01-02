use regex::Regex;
use serde_json::{json, Map, Value};
use std::sync::LazyLock;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Family {
    Gpt,
    Telegram,
    NoticePlace,
}

fn family(project: &str) -> Family {
    match project {
        "noticeplace" => Family::NoticePlace,
        "tg-commentator"
        | "tgc-comments"
        | "auto-gram"
        | "autogram"
        | "telegramauto"
        | "comment-orchestrator"
        | "autotelegramviews"
        | "video-watching"
        | "account-broker" => Family::Telegram,
        _ => Family::Gpt,
    }
}

static GPT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\A(?:(?:openai|opencodex(?:/[a-z0-9_.-]+)?)/)?gpt-[a-z0-9_.-]+\z").unwrap()
});
static MINIMAX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\Aminimax-coding-plan/minimax-[a-z0-9_.-]+\z").unwrap());
static GLM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\Azai-coding-plan/glm-[a-z0-9_.-]+\z").unwrap());

fn valid_route(route: &Value, family: Family) -> bool {
    route.as_array().is_some_and(|steps| {
        !steps.is_empty()
            && steps.iter().all(|step| {
                let (Some(instance), Some(model)) =
                    (step["instance"].as_str(), step["model"].as_str())
                else {
                    return false;
                };
                if instance.trim().is_empty() {
                    return false;
                }
                match family {
                    Family::Gpt => GPT.is_match(model),
                    Family::Telegram | Family::NoticePlace => {
                        (instance == "opencode" || instance.starts_with("opencode-"))
                            && step.get("harness").is_none_or(|value| value == "opencode")
                            && (MINIMAX.is_match(model)
                                || (family == Family::Telegram && GLM.is_match(model)))
                    }
                }
            })
    })
}

/// Validate the entire configuration before any claim, and resolve each project's route and cwd.
fn configure(raw: &Value) -> Result<Value, &'static str> {
    let invalid = "invalid config";
    let mut config = match raw.as_str() {
        Some(text) => serde_json::from_str::<Value>(text).map_err(|_| invalid)?,
        None => raw.clone(),
    };
    if config["enabled"] != true {
        return Err("off");
    }
    let https = |value: &Value| {
        value.as_str().is_some_and(|address| {
            address.strip_prefix("https://").is_some_and(|host| {
                host.chars()
                    .next()
                    .is_some_and(|ch| ch != '/' && !ch.is_whitespace())
            })
        })
    };
    // An isolated Notice Place can use a loopback listener without installing a CA.
    let loopback = config["npUrl"]
        .as_str()
        .and_then(|url| url.strip_prefix("http://127.0.0.1:"))
        .is_some_and(|suffix| {
            let port = suffix.strip_suffix('/').unwrap_or(suffix);
            !port.is_empty() && port.len() <= 5 && port.bytes().all(|b| b.is_ascii_digit())
        });
    let absolute = |value: &Value| value.as_str().is_some_and(|path| path.starts_with('/'));
    let projects = config["projects"].as_object().ok_or(invalid)?;
    let default = &config["route"];
    if !(https(&config["npUrl"]) || loopback)
        || !https(&config["herderUrl"])
        || !absolute(&config["tokenFile"])
        || projects.is_empty()
        || !valid_route(default, Family::Gpt)
    {
        return Err(invalid);
    }
    let overrides = config
        .get("projectRoutes")
        .map(|value| value.as_object().ok_or(invalid))
        .transpose()?;
    if overrides.is_some_and(|routes| routes.keys().any(|key| !projects.contains_key(key))) {
        return Err(invalid);
    }
    let mut routes = Map::new();
    for (project, folder) in projects {
        if project.is_empty() || !absolute(folder) {
            return Err(invalid);
        }
        let family = family(project);
        let route = match overrides.and_then(|overrides| overrides.get(project)) {
            Some(route) if valid_route(route, family) => route,
            None if family == Family::Gpt => default,
            _ => return Err(invalid),
        };
        let mut steps = route.clone();
        for step in steps.as_array_mut().ok_or(invalid)? {
            step["cwd"] = folder.clone();
        }
        routes.insert(project.clone(), steps);
    }
    config["routes"] = Value::Object(routes);
    Ok(config)
}

/// A snapshot must positively identify both the model and the instance of the same route step.
fn permits(snapshot: &Value, route: &Value) -> bool {
    let session = snapshot.get("session").unwrap_or(snapshot);
    let (Some(model), Some(instance)) =
        (session["model"].as_str(), session["instance_ref"].as_str())
    else {
        return false;
    };
    !model.is_empty()
        && !instance.is_empty()
        && route.as_array().is_some_and(|steps| {
            steps.iter().any(|step| {
                step["model"].as_str() == Some(model) && step["instance"].as_str() == Some(instance)
            })
        })
}

/// The workflow's journaled decisions operate only on their supplied snapshots.
pub(super) fn decision(call: &Value) -> Result<Value, &'static str> {
    let args = &call["args"];
    match call["name"].as_str() {
        Some("np_repair_routes") => {
            Ok(configure(&args["config"]).unwrap_or_else(|reason| json!(reason)))
        }
        Some("np_repair_permits") => Ok(json!(permits(&args["snapshot"], &args["route"]))),
        _ => Err("unknown decision"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GPT_ROUTE: &str = "opencodex/maha/gpt-6.2-sol-high";
    const GLM_ROUTE: &str = "zai-coding-plan/glm-5.4";
    const MINIMAX_ROUTE: &str = "minimax-coding-plan/MiniMax-M3-512k";

    fn config() -> Value {
        json!({
            "enabled": true, "npUrl": "https://np.example", "herderUrl": "https://ah.example",
            "tokenFile": "/run/np-token", "projects": {"fleet-health": "/srv/fleet"},
            "route": [{"instance": "codex-prod", "model": GPT_ROUTE, "cwd": "/ignored"}]
        })
    }

    #[test]
    fn workflow_decision_names_dispatch() {
        assert_eq!(
            decision(&json!({"name":"np_repair_routes","args":{"config":null}})),
            Ok(json!("off"))
        );
        assert_eq!(
            decision(&json!({"name":"np_repair_permits","args":{"snapshot":null,"route":[]}})),
            Ok(json!(false))
        );
        assert_eq!(
            decision(&json!({"name":"unknown_legacy_decision"})),
            Err("unknown decision")
        );
    }

    #[test]
    fn resolves_routes_for_production_projects_and_overrides_cwd() {
        let mut settings = config();
        let projects = [
            "tg-commentator",
            "tgc-comments",
            "auto-gram",
            "autogram",
            "telegramauto",
            "comment-orchestrator",
            "autotelegramviews",
            "video-watching",
            "account-broker",
        ];
        for name in projects.into_iter().chain(["noticeplace"]) {
            settings["projects"][name] = json!(format!("/srv/{name}"));
            let mut steps =
                vec![json!({"instance": "opencode-noticeplace-local", "model": MINIMAX_ROUTE})];
            if name != "noticeplace" {
                steps.push(json!({"instance": "opencode-noticeplace-local", "model": GLM_ROUTE}));
            }
            settings["projectRoutes"][name] = json!(steps);
        }
        // State can contain structured JSON or JSON text.
        let result = configure(&json!(settings.to_string())).unwrap();
        assert_eq!(result["routes"]["fleet-health"][0]["model"], GPT_ROUTE);
        assert_eq!(result["routes"]["fleet-health"][0]["cwd"], "/srv/fleet");
        assert_eq!(result["routes"]["noticeplace"][0]["model"], MINIMAX_ROUTE);
        for name in projects {
            assert_eq!(result["routes"][name][1]["model"], GLM_ROUTE, "{name}");
            assert_eq!(result["routes"][name][1]["cwd"], format!("/srv/{name}"));
        }
    }

    #[test]
    fn invalid_or_mixed_routes_cannot_claim() {
        let mut settings = config();
        for (project, route) in [
            (
                "tg-commentator",
                json!([{"instance": "codex-prod", "model": GPT_ROUTE}]),
            ),
            (
                "account-broker",
                json!([{"instance": "codex-prod", "model": GLM_ROUTE}]),
            ),
            (
                "auto-gram",
                json!([{"instance": "opencode-local", "model": "auto/minimax"}]),
            ),
            (
                "telegramauto",
                json!([{"instance": "opencode-local", "harness": "codex", "model": GLM_ROUTE}]),
            ),
            (
                "video-watching",
                json!([{"instance": "opencode-local", "model": GLM_ROUTE}, {"instance": "codex-prod", "model": GPT_ROUTE}]),
            ),
            (
                "noticeplace",
                json!([{"instance": "opencode-local", "model": GLM_ROUTE}]),
            ),
            (
                "fleet-health",
                json!([{"instance": "opencode-local", "model": MINIMAX_ROUTE}]),
            ),
            (
                "other",
                json!([{"instance": "opencode-local", "model": GLM_ROUTE}]),
            ),
        ] {
            let mut input = config();
            input["projects"][project] = json!("/srv/project");
            input["projectRoutes"][project] = route;
            assert_eq!(configure(&input), Err("invalid config"), "{project}");
        }
        settings["projects"]["tg-commentator"] = json!("/srv/tgc");
        assert_eq!(configure(&settings), Err("invalid config"));
        settings = config();
        settings["projectRoutes"]["absent"] = settings["route"].clone();
        assert_eq!(configure(&settings), Err("invalid config"));
        for route in [
            json!([]),
            json!([{"model": GPT_ROUTE}]),
            json!([{"instance": "codex-prod", "model": GLM_ROUTE}]),
        ] {
            settings = config();
            settings["route"] = route;
            assert_eq!(configure(&settings), Err("invalid config"));
        }
    }

    #[test]
    fn ordinary_settings_and_loopback() {
        assert_eq!(configure(&Value::Null), Err("off"));
        assert_eq!(configure(&json!({"enabled": false})), Err("off"));
        assert_eq!(configure(&json!("not JSON")), Err("invalid config"));
        for (key, value) in [
            ("npUrl", json!("http://np.example")),
            ("tokenFile", json!("token")),
            ("projects", json!({})),
            ("projects", json!({"demo": "relative"})),
            ("projectRoutes", Value::Null),
        ] {
            let mut settings = config();
            settings[key] = value;
            assert_eq!(configure(&settings), Err("invalid config"), "{key}");
        }
        let mut settings = config();
        settings["npUrl"] = json!("http://127.0.0.1:38091");
        assert!(configure(&settings).is_ok());
    }

    #[test]
    fn snapshot_must_match_model_and_instance_of_one_step() {
        let route = json!([
            {"instance": "opencode-a", "model": GLM_ROUTE},
            {"instance": "opencode-b", "model": MINIMAX_ROUTE}
        ]);
        for (snapshot, expected) in [
            (
                json!({"session":{"instance_ref":"opencode-a","model":GLM_ROUTE}}),
                true,
            ),
            (
                json!({"instance_ref":"opencode-b","model":MINIMAX_ROUTE}),
                true,
            ),
            (
                json!({"instance_ref":"opencode-a","model":MINIMAX_ROUTE}),
                false,
            ),
            (
                json!({"instance_ref":"opencode-c","model":GLM_ROUTE}),
                false,
            ),
            (
                json!({"instance_ref":"opencode-a","model":GPT_ROUTE}),
                false,
            ),
            (json!({"model":GLM_ROUTE}), false),
            (json!({"instance_ref":"opencode-a"}), false),
            (Value::Null, false),
        ] {
            assert_eq!(permits(&snapshot, &route), expected, "{snapshot}");
        }
    }
}
