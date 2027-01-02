//! Resolve OpenCode model aliases before pricing or selecting reachable accounts.
use super::{backend_id, model_plan, path};
use crate::adapters::{opencode_auth, quota_providers};
use crate::application::coordination::worker_models::{WorkerModels, pick};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Translate local provider namespaces to the vendor namespace used by public
/// model catalogs. This does not resolve or modify the model version.
pub(crate) fn catalog_provider(provider: &str) -> &str {
    match provider {
        "opencodex" | "codex" | "ocx" => "openai",
        "claude-code" | "claude" => "anthropic",
        "zai-coding-plan" | "zhipuai-coding-plan" | "zhipuai" | "zhipu" | "zai" | "glm" => "z-ai",
        "minimax-coding-plan" => "minimax",
        other => other,
    }
}

#[test]
fn catalog_provider_preserves_unrelated_namespaces() {
    for (provider, vendor) in [
        ("opencodex", "openai"),
        ("claude-code", "anthropic"),
        ("zhipuai-coding-plan", "z-ai"),
        ("minimax-coding-plan", "minimax"),
        ("another", "another"),
    ] {
        assert_eq!(catalog_provider(provider), vendor);
    }
}

#[test]
fn pins_and_prices_follow_model_id() {
    let config = json!({"providers":{"opencodex":{"models":{"night":{"modelID":"main/gpt-6.3-astra"},"side":{"modelID":"p4a08eb/gpt-6.3-astra"}}}}});
    let plans = json!({"provider":"codex","accounts":[{"plan_type":"Pro Lite","backend_id":"other"},{"plan_type":"Pro","backend_id":"primary"}]});
    let routes = Routes {
        config,
        ..Default::default()
    };
    let mut settings = WorkerModels::default();
    settings.accounts =
        serde_json::from_value(json!({"one":{"opencodex":"main"},"two":{"opencodex":"p4a08eb"}}))
            .unwrap();
    assert_eq!(
        routes.reachable(&plans, "opencodex/night", &BTreeMap::new(), &settings),
        plans
    );
    settings.account_plans = serde_json::from_value(json!({"one":"pro","two":"prolite"})).unwrap();
    let refused = json!({"provider":"codex","accounts":[
        {"plan_type":"Pro","backend_id":"primary","windows":[{"window":"weekly","used_percent":2}]},
        {"backend_id":"other","error_class":"auth","windows":[]}]});
    let plain = json!({"provider":"codex","plan_type":"Pro","windows":[{"window":"weekly","used_percent":2}]});
    for plans in [&refused, &plain] {
        for (id, alias, readable) in [("night", "one", true), ("side", "two", false)] {
            let selected = routes.reachable(plans, &format!("opencodex/{id}"), &BTreeMap::new(), &settings);
            assert_eq!(selected["accounts"].as_array().unwrap().len(), 1, "{selected}");
            assert_eq!(selected["accounts"][0]["backend_id"], alias, "{selected}");
            assert_eq!(selected["accounts"][0]["windows"].is_array(), readable, "{selected}");
        }
    }
    for (id, expected) in [("night", "one"), ("side", "two")] {
        let key = format!("opencodex/{id}");
        assert_eq!(routes.resolve(&key).1, "opencodex/gpt-6.3-astra");
        let selected = routes.reachable(&plans, &key, &BTreeMap::new(), &settings);
        assert_eq!(selected["accounts"].as_array().unwrap().len(), 1);
        assert_eq!(selected["accounts"][0]["backend_id"], expected);
    }
}

#[test]
fn a_distinct_provider_key_keeps_its_named_account_in_quota_reads() {
    let routes = Routes::with_config(json!({"providers": {
        "zhipuai-coding-plan": {"models": {
            "zhipu/glm-5.3-flash": {"modelID": "glm-5.3-flash"}
        }}
    }}));
    let plan = json!({"provider":"glm","accounts":[
        {"backend_id":"key-other","plan_type":"Pro","windows":[{"window":"weekly","used_percent":20}]},
        {"backend_id":"key-pinned","plan_type":"Pro","windows":[{"window":"weekly","used_percent":10}]}
    ]});
    let settings: WorkerModels = serde_json::from_value(json!({
        "accounts": {"zhipu": {"zai-coding-plan": "key-pinned"}},
        "accountProviders": {"zhipu": {"zai-coding-plan": "zhipuai-coding-plan"}},
        "accountPlans": {"zhipu": "pro"}
    })).unwrap();
    let selected = routes.reachable(&plan, "zhipuai-coding-plan/zhipu/glm-5.3-flash", &BTreeMap::new(), &settings);
    assert_eq!(selected["accounts"][0]["backend_id"], "zhipu");
    assert_eq!(selected["accounts"][0]["quota_target_id"], "key-pinned");
    assert_eq!(selected["accounts"][0]["windows"][0]["used_percent"], 10);
    let absent = routes.reachable(&json!({"provider":"glm"}), "zhipuai-coding-plan/zhipu/glm-5.3-flash", &BTreeMap::new(), &settings);
    assert_eq!(absent["accounts"][0]["backend_id"], "zhipu");
    assert!(absent["accounts"][0]["windows"].is_null());
    assert_eq!(selected["accounts"].as_array().unwrap().len(), 1);
}

#[test]
fn effort_follows_the_model_settings_and_its_variant() {
    let config = json!({"providers":{"opencodex":{"models":{
        "gpt-6-luna":{"modelID":"main/gpt-6-luna","settings":{"reasoningEffort":"medium"}},
        "listed":{"variants":[{"id":"max","settings":{"reasoningEffort":"max"}}]},
        "keyed":{"variants":{"high":{"reasoningEffort":"high"}}}}}},
        "provider":{"old":{"models":{"astra":{"options":{"reasoningEffort":"low"}}}}}});
    let routes = Routes { config, ..Default::default() };
    for (model, expected) in [
        ("opencodex/gpt-6-luna", Some("medium")),
        ("opencodex/listed#max", Some("max")),
        ("opencodex/keyed#high", Some("high")),
        ("opencodex/listed", None),
        ("old/astra", Some("low")),
        ("opencodex/missing", None),
        ("bare", None),
    ] {
        assert_eq!(routes.effort(model).as_deref(), expected, "{model}");
    }
}

#[test]
fn an_effort_in_the_name_keeps_the_account_and_the_price_of_the_model() {
    let config = json!({"providers":{"opencodex":{"models":{
        "maha/terra":{"modelID":"main/terra","settings":{"reasoningEffort":"low"}},
        "terra":{"modelID":"p4a08eb/terra"},
        "sol-high":{"modelID":"p4a08eb/sol","settings":{"reasoningEffort":"max"}},
        "sol":{"modelID":"main/sol"}}}}});
    let routes = Routes { config, ..Default::default() };
    for (model, prefix, real, effort) in [
        ("opencodex/maha/terra-high", "main", "opencodex/terra", Some("high")),
        ("opencodex/terra-medium", "p4a08eb", "opencodex/terra", Some("medium")),
        ("opencodex/terra", "p4a08eb", "opencodex/terra", None),
        ("opencodex/sol-high", "p4a08eb", "opencodex/sol", Some("max")),
        ("opencodex/terra-fast", "", "opencodex/terra-fast", None),
        ("opencodex/luna-high", "", "opencodex/luna-high", None),
    ] {
        assert_eq!(routes.resolve(model), (prefix.to_owned(), real.to_owned()), "{model}");
        assert_eq!(routes.effort(model).as_deref(), effort, "{model}");
    }
}

#[test]
fn reported_tiers_use_their_provider_scale() {
    for (provider, name, weight) in [
        ("codex", "Pro", 20.),
        ("codex", "Pro Lite", 5.),
        ("glm", "GLM Max", 14.),
        ("glm", "Pro", 6.),
        ("minimax", "MiniMax Explore", 3.),
    ] {
        let id = tier(provider, name).unwrap();
        assert_eq!(super::defaults(provider)[&id].as_f64(), Some(weight));
    }
}

pub(crate) fn tier(provider: &str, name: &str) -> Option<String> {
    let normalized: String = name
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_lowercase();
    super::defaults(provider)
        .as_object()?
        .keys()
        .filter(|k| normalized.ends_with(k.as_str()) || normalized.starts_with(k.as_str()))
        .max_by_key(|k| k.len())
        .cloned()
}

const EFFORTS: [&str; 6] = ["minimal", "low", "medium", "high", "xhigh", "max"];

#[derive(Default)]
pub(crate) struct Routes {
    config: Value,
    direct: BTreeMap<String, String>,
}

impl Routes {
    /// Routes from a given OpenCode settings value, without direct keys.
    pub(crate) fn from_config(config: Value) -> Self {
        Self { config, direct: BTreeMap::new() }
    }

    #[cfg(test)]
    pub(crate) fn with_config(config: Value) -> Self {
        Self { config, ..Default::default() }
    }

    pub(crate) fn read() -> Self {
        let config = ["opencode.jsonc", "opencode.json"]
            .into_iter()
            .find_map(|file| {
                let text =
                    std::fs::read_to_string(path("OPENCODE_CONFIG_DIR", ".config/opencode", file)?)
                        .ok()?;
                jsonc_parser::parse_to_ast(&text, &Default::default(), &Default::default())
                    .ok()?
                    .value
                    .map(Value::from)
            })
            .unwrap_or_default();
        let direct = ["glm", "minimax"]
            .into_iter()
            .filter_map(|provider| {
                let key = opencode_auth::read(provider, quota_providers::credential_file)?;
                Some((provider.to_owned(), backend_id("key", &key)))
            })
            .collect();
        Self { config, direct }
    }

    /// The settings of a model, the id they are listed under and the effort its name adds.
    /// FastAgent takes `gpt-6.1-terra-high` without an entry of its own: it is `gpt-6.1-terra`.
    fn entry<'a>(&'a self, provider: &str, id: &'a str) -> (&'a Value, &'a str, Option<&'a str>) {
        let find = |id: &str| {
            let own = |section: &str| self.config[section][provider]["models"].get(id);
            own("providers").or_else(|| own("provider"))
        };
        if let Some(entry) = find(id) {
            return (entry, id, None);
        }
        id.rsplit_once('-')
            .filter(|(_, effort)| EFFORTS.contains(effort))
            .and_then(|(base, effort)| Some((find(base)?, base, Some(effort))))
            .unwrap_or((&Value::Null, id, None))
    }

    pub(crate) fn resolve(&self, model: &str) -> (String, String) {
        let Some((provider, id)) = model.split_once('/') else {
            return (String::new(), model.to_owned());
        };
        let id = id.split('#').next().unwrap_or(id);
        let (entry, listed, _) = self.entry(provider, id);
        let resolved = entry["modelID"]
            .as_str()
            .or_else(|| entry["id"].as_str())
            .unwrap_or(listed);
        let (prefix, real) = resolved.rsplit_once('/').unwrap_or(("", resolved));
        let (family, account) = provider.split_once("-herder-").unwrap_or((provider, ""));
        let prefix = if !account.is_empty() && prefix.is_empty() { provider } else { prefix };
        (prefix.to_owned(), format!("{family}/{real}"))
    }

    /// The effort OpenCode starts this model with, from its own settings or
    /// those of the chosen variant.
    pub(crate) fn effort(&self, model: &str) -> Option<String> {
        let (provider, id) = model.split_once('/')?;
        let (id, variant) = id.split_once('#').map_or((id, None), |(id, v)| (id, Some(v)));
        let (entry, _, named) = self.entry(provider, id);
        if named.is_some() {
            return named.map(str::to_owned);
        }
        let own = |entry: &Value| {
            let settings = if entry["settings"].is_object() { &entry["settings"] } else { &entry["options"] };
            settings["reasoningEffort"].as_str().or_else(|| entry["reasoningEffort"].as_str()).map(str::to_owned)
        };
        let Some(variant) = variant else {
            return own(entry);
        };
        let chosen = entry["variants"].as_array().and_then(|rows| rows.iter().find(|row| row["id"] == variant));
        chosen.or_else(|| entry["variants"].get(variant)).and_then(own).or_else(|| own(entry))
    }

    pub(crate) fn reachable(
        &self,
        plan: &Value,
        model: &str,
        reported: &BTreeMap<String, String>,
        settings: &WorkerModels,
    ) -> Value {
        if let Some((alias, key)) = pick::quota_account(settings, model) {
            let is_key = |row: &&Value| row["backend_id"].as_str() == Some(key);
            let found = plan["accounts"].as_array().and_then(|rows| rows.iter().find(is_key))
                .or_else(|| Some(plan).filter(is_key));
            let mut row = found.cloned().unwrap_or_else(|| json!({}));
            if let Some(source) = found {
                row["quota_target_id"] = json!(source["backend_id"].as_str().unwrap_or_else(|| model_plan(model)));
            }
            row["backend_id"] = json!(alias);
            return json!({"provider":plan["provider"], "accounts":[row]});
        }
        let provider = model_plan(model);
        let (prefix, _) = self.resolve(model);
        let base = model
            .split('/')
            .next()
            .unwrap_or_default()
            .split("-herder-")
            .next()
            .unwrap_or_default();
        let pinned = settings
            .accounts
            .iter()
            .find(|(alias, map)| {
                !prefix.is_empty()
                    && (map.get(base) == Some(&prefix)
                        || settings.account_providers.get(*alias).is_some_and(|providers| {
                            providers.values().any(|target| target == &prefix)
                        }))
            })
            .and_then(|(alias, _)| Some((alias, settings.account_plans.get(alias)?.as_str())))
            .filter(|(_, plan)| !plan.is_empty());
        let mut result = plan.clone();
        if let Some((alias, target)) = pinned {
            let is_target = |row: &&Value| {
                let id = row["backend_id"].as_str().unwrap_or_default();
                row["plan_type"]
                    .as_str()
                    .and_then(|n| tier(provider, n))
                    .or_else(|| reported.get(id).cloned())
                    .as_deref()
                    == Some(target)
            };
            let accounts = plan["accounts"].as_array().filter(|rows| !rows.is_empty());
            let found = accounts.map_or(Some(plan).filter(is_target), |rows| rows.iter().find(is_target));
            // The owner's name of the account stays, whether its limits can be read or not.
            // Do not fall back to the primary account when a pinned read failed.
            let mut row = found.cloned().unwrap_or_else(|| json!({}));
            row["plan_type"] = json!(found.map(|_| target));
            if let Some(source) = found {
                row["quota_target_id"] = json!(source["backend_id"].as_str().unwrap_or_else(|| model_plan(model)));
            }
            row["backend_id"] = json!(alias);
            result["windows"] = Value::Null;
            result["pool"] = Value::Null;
            result["accounts"] = json!([row]);
            return result;
        }
        let Some(accounts) = plan["accounts"].as_array().filter(|rows| !rows.is_empty()) else {
            return result;
        };
        let selected = accounts.iter().find(|a| {
            let id = a["backend_id"].as_str().unwrap_or_default();
            self.direct.get(provider).is_some_and(|v| v == id)
        });
        if let Some(account) = selected {
            result["windows"] = Value::Null;
            result["pool"] = Value::Null;
            result["accounts"] = json!([account]);
        } else if self.direct.contains_key(provider)
            && plan["windows"].as_array().is_some_and(|a| !a.is_empty())
        {
            result["accounts"] = Value::Null;
        }
        result
    }
}
