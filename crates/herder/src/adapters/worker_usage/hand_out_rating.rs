//! Read the last good Vibe Coding Index written by coding-rating-source (#2050).
//! The hand-out does not fetch ratings or update the source cache.

use super::{load, Routes};
use serde_json::{Number, Value};
use std::{collections::BTreeMap, path::Path};

pub(crate) type Ratings = BTreeMap<String, (u32, Option<String>)>;

fn model_key(resolved: &str) -> String {
    let lower = resolved.to_ascii_lowercase();
    let (provider, id) = lower.split_once('/').unwrap_or(("", &lower));
    let vendor = match provider {
        "opencodex" | "codex" | "ocx" => "openai",
        "zai-coding-plan" | "zhipuai-coding-plan" | "zhipuai" | "zhipu" | "zai" | "glm" => "z-ai",
        "minimax-coding-plan" => "minimax",
        "claude-code" | "claude" => "anthropic",
        "" if id.starts_with("claude-") => "anthropic",
        other => other,
    };
    if vendor.is_empty() {
        lower
    } else {
        format!("{vendor}/{id}")
    }
}

/// Source and settings use precise versions. The only alternate spelling is
/// Claude's API spelling, with a dash instead of the version dot.
fn value_for<'a, T>(rows: &'a BTreeMap<String, T>, key: &str, suffix: &str) -> Option<&'a T> {
    rows.get(&format!("{key}{suffix}")).or_else(|| {
        key.starts_with("anthropic/claude-")
            .then(|| {
                rows.iter()
                    .find(|(candidate, _)| {
                        let Some(candidate) = candidate.strip_suffix(suffix) else {
                            return false;
                        };
                        candidate.starts_with("anthropic/claude-")
                            && candidate.replace('.', "-") == key
                    })
                    .map(|(_, row)| row)
            })
            .flatten()
    })
}

#[derive(serde::Deserialize)]
struct Measured {
    score: Number,
    effort: Option<String>,
}

fn score(
    overrides: &BTreeMap<String, Number>,
    published: &BTreeMap<String, Measured>,
    resolved: &str,
    effort: Option<&str>,
) -> Option<u32> {
    let key = model_key(resolved);
    let valid = |number: &Number| {
        number
            .as_f64()
            .filter(|value| (0.0..=100.0).contains(value))
            .map(|value| (value * 100.).round() as u32)
    };
    let from_source = || {
        let measured = value_for(published, &key, "")?;
        if let (Some(ours), Some(theirs)) = (effort, measured.effort.as_deref())
            && !ours.eq_ignore_ascii_case(theirs)
        {
            return None;
        }
        valid(&measured.score)
    };
    from_source()
        .or_else(|| {
            effort.and_then(|effort| {
                value_for(overrides, &key, &format!("#{}", effort.to_ascii_lowercase()))
                    .and_then(valid)
            })
        })
        .or_else(|| value_for(overrides, &key, "").and_then(valid))
}

fn project(
    root: &Value,
    overrides: &BTreeMap<String, Number>,
    places: impl Iterator<Item = (String, String)>,
    resolve: impl Fn(&str) -> (String, Option<String>),
) -> Ratings {
    let published = serde_json::from_value(root["good"]["scores"].clone()).unwrap_or_default();
    places
        .filter_map(|(place, model)| {
            let (resolved, effort) = resolve(&model);
            let points = score(overrides, &published, &resolved, effort.as_deref())?;
            Some((place, (points, effort.map(|effort| effort.to_ascii_lowercase()))))
        })
        .collect()
}

pub(crate) fn read(
    root: &Path,
    overrides: &BTreeMap<String, Number>,
    places: impl Iterator<Item = (String, String)>,
) -> Ratings {
    let ratings = load(&root.join("worker-coding-rating.json"));
    let routes = Routes::read();
    project(&ratings, overrides, places, |model| {
        let id = model
            .strip_prefix("openrouter/")
            .filter(|id| id.contains('/'))
            .map(|id| id.split('#').next().unwrap_or(id).to_owned())
            .unwrap_or_else(|| routes.resolve(model).1);
        (id, routes.effort(model))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn exact_version_and_effort_use_the_source_or_valid_settings_never_elo() {
        let cache = json!({"good":{"date":"2026-12-30","scores":{
            "deepseek/flash-1214":{"score":70.6,"effort":"High"},
            "anthropic/claude-sonnet-5.6":{"score":90.5}
        }}});
        let settings = serde_json::from_value(json!({
            "deepseek/flash-1017":59.5, "deepseek/flash-1214#max":73,
            "deepseek/flash-1214#high":72, "unknown":1793
        }))
        .unwrap();
        let models = [
            "deepseek/flash-1214#high",
            "deepseek/flash-1214#max",
            "deepseek/flash-1214#low",
            "deepseek/flash-1017",
            "claude-code/claude-sonnet-5-6",
            "claude-code/claude-sonnet-5-6-20261221",
            "unknown",
        ];
        let resolve = |model: &str| {
            model
                .split_once('#')
                .map_or((model.into(), None), |(id, effort)| {
                    (id.into(), Some(effort.into()))
                })
        };
        let names = || models.into_iter().map(|id| (id.into(), id.into()));
        assert_eq!(
            project(&cache, &settings, names(), resolve),
            BTreeMap::from([
                (models[0].into(), (7060, Some("high".into()))),
                (models[1].into(), (7300, Some("max".into()))),
                (models[3].into(), (5950, None)),
                (models[4].into(), (9050, None)),
            ])
        );
        assert_eq!(
            project(&Value::Null, &settings, names(), resolve),
            BTreeMap::from([
                (models[0].into(), (7200, Some("high".into()))),
                (models[1].into(), (7300, Some("max".into()))),
                (models[3].into(), (5950, None)),
            ])
        );
    }
}
