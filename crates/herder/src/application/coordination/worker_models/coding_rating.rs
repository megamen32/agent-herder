//! The original LLMBenchmark.ai Vibe Coding Index, not the Arena agent rank.
mod source;

use super::{WorkerModels, daily_rating::{self, Daily}};
use crate::adapters::worker_usage::Routes;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path};

const FILE: &str = "worker-coding-rating.json";
const SOURCE: &str = "LLMBenchmark.ai · CC BY 4.0";
const LINK: &str = "https://llmbenchmark.ai/rankings/vibe-coding";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Score {
    score: f64,
    effort: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Snapshot {
    date: String,
    scores: BTreeMap<String, Score>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Ratings {
    source: &'static str,
    url: &'static str,
    date: Option<String>,
    problem: Option<String>,
    places: BTreeMap<String, PlaceRating>,
}

#[derive(Serialize)]
struct PlaceRating {
    model: Option<String>,
    score: Option<f64>,
    effort: Option<String>,
    corrected: bool,
}

pub(super) fn valid_score(score: f64) -> bool {
    (0.0..=100.0).contains(&score)
}

/// Map only known harness namespaces, never match by a model-name substring
/// or by a shortened version. Claude Code uses dashes in its exact API IDs.
fn model_key(resolved: &str) -> String {
    let lower = resolved.to_ascii_lowercase();
    let (provider, id) = lower.split_once('/').unwrap_or(("", lower.as_str()));
    let vendor = match provider {
        "opencodex" | "codex" | "ocx" | "openai" => "openai",
        "zai-coding-plan" | "zhipuai-coding-plan" | "zhipuai" | "zhipu" | "zai" | "z-ai" | "glm" => "z-ai",
        "minimax-coding-plan" | "minimax" => "minimax",
        "claude-code" | "claude" | "anthropic" => "anthropic",
        "" if id.starts_with("claude-") => "anthropic",
        other => other,
    };
    if vendor == "anthropic" {
        for (_, key) in source::MODELS {
            if let Some(api_id) = key.strip_prefix("anthropic/")
                && api_id.replace('.', "-") == id
            {
                return key.to_owned();
            }
        }
    }
    if vendor.is_empty() { lower } else { format!("{vendor}/{id}") }
}

/// The effective numbers used by the page and available to hand-out policy.
/// `resolve` resolves a configured harness alias locally; it never queries the source.
fn project(cache: Daily<Snapshot>, models: &WorkerModels, resolve: impl Fn(&str) -> String) -> Ratings {
    let places = super::variants(models)
        .map(|(name, model)| (name, Some(model)))
        .chain(models.places.iter().filter(|(_, place)| place.model.is_none()).map(|(name, _)| (name.clone(), None)))
        .map(|(name, model)| {
            let model = model.map(|id| model_key(&resolve(&id)));
            let measured = model.as_ref().and_then(|id| cache.good.as_ref()?.scores.get(id));
            let correction = model.as_ref().and_then(|id| models.coding_rating_overrides.get(id))
                .and_then(serde_json::Number::as_f64).filter(|score| valid_score(*score));
            let rating = PlaceRating {
                model,
                score: correction.or(measured.map(|row| row.score)),
                effort: measured.and_then(|row| row.effort.clone()),
                corrected: correction.is_some(),
            };
            (name, rating)
        }).collect();
    Ratings {
        source: SOURCE,
        url: LINK,
        date: cache.good.map(|good| good.date),
        problem: cache.problem,
        places,
    }
}

/// Read the on-disk snapshot and combine it with local runtime settings.
pub fn read(root: &Path, models: &WorkerModels) -> Ratings {
    let cache = daily_rating::read(&root.join(FILE)).unwrap_or_else(|_| Daily {
        problem: Some("Сохранённая копия рейтинга не читается.".into()),
        ..Daily::default()
    });
    let routes = Routes::read();
    project(cache, models, |model| {
        if let Some(id) = model.strip_prefix("openrouter/").filter(|id| id.contains('/')) {
            id.split('#').next().unwrap_or(id).to_owned()
        } else {
            routes.resolve(model).1
        }
    })
}

impl Ratings {
    /// A 0–100 score for a named place (or account/place), with corrections.
    pub fn score(&self, place: &str) -> Option<f64> {
        self.places.get(place)?.score
    }
}

/// One timer per HTTP state directory; the adapter also fences overlapping processes.
pub async fn maintain(root: std::path::PathBuf) {
    loop {
        if let Err(error) = source::refresh(&root).await {
            eprintln!("worker coding rating cache: {error}");
        }
        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn recorded() -> Vec<(String, Value)> {
        include_str!("coding_rating/recorded.jsonl").lines().map(|line| {
            let row: Value = serde_json::from_str(line).unwrap();
            (row["slug"].as_str().unwrap().into(), row["response"].clone())
        }).collect()
    }

    #[test]
    fn recorded_versions_are_exact_and_corrections_do_not_follow_a_renamed_model() {
        let good = source::snapshot(None, recorded()).unwrap();
        let models = serde_json::from_value(json!({
            "places": {
                "early":{"instance":"oc","model":"deepseek/deepseek-v4.1-flash-1017"},
                "late":{"instance":"oc","model":"deepseek/deepseek-v4.1-flash-1214"},
                "unknown":{"instance":"oc","model":"deepseek/deepseek-v4.1-flash-1215"},
                "other vendor":{"instance":"oc","model":"another/gpt-6.3-astra"},
                "astra":{"instance":"oc","model":"opencodex/gpt-6.3-astra"},
                "default":{"instance":"oc"}
            },
            "codingRatingOverrides":{"openai/gpt-6.3-astra":89.1}
        })).unwrap();
        let ratings = project(Daily { good: Some(good), ..Daily::default() }, &models, str::to_owned);
        assert_eq!(ratings.date.as_deref().unwrap(), "2026-12-30");
        assert_eq!(ratings.score("early"), Some(59.5));
        assert_eq!(ratings.score("late"), Some(70.6));
        assert_eq!(ratings.score("unknown"), None);
        assert_eq!(ratings.score("other vendor"), None);
        assert_eq!(ratings.score("default"), None);
        assert_eq!(ratings.score("astra"), Some(89.1));
        assert!(ratings.places["astra"].corrected);
        assert_eq!(model_key("claude-code/claude-opus-5-6"), "anthropic/claude-opus-5.6");
        assert_eq!(model_key("claude-code/claude-opus-5-6-20261221"), "anthropic/claude-opus-5-6-20261221");
        assert!(!valid_score(100.1));
        assert!(valid_score(0.0));
    }

    #[test]\n    fn configured_places_with_explicit_models_receive_ratings() {\n        let good = source::snapshot(None, recorded()).unwrap();\n        let models = serde_json::from_value(json!({\n            "places": {\n                "custom": {"instance":"oc","model":"deepseek/deepseek-v4.1-flash-1017"}\n            }\n        })).unwrap();\n        let ratings = project(Daily { good: Some(good), ..Daily::default() }, &models, str::to_owned);\n        assert_eq!(ratings.score("custom"), Some(59.5));\n    }\n\n    #[test]
    fn broken_wrong_version_and_jump_keep_last_good_date_and_every_score() {
        let baseline = source::snapshot(None, recorded()).unwrap();
        let mut cache = Daily { good: Some(baseline.clone()), ..Daily::default() };
        for broken in [Value::Null, json!("partial response")] {
            let mut rows = recorded();
            rows[1].1 = broken;
            let result = source::snapshot(cache.good.as_ref(), rows);
            assert!(result.is_err());
            cache.finish(result);
            assert_eq!(cache.good.as_ref(), Some(&baseline));
            assert!(cache.problem.is_some());
        }
        let mut rows = recorded();
        rows[1].1 = rows[0].1.clone();
        let result = source::snapshot(cache.good.as_ref(), rows);
        assert!(result.is_err());
        cache.finish(result);
        assert_eq!(cache.good.as_ref(), Some(&baseline));

        let mut rows = recorded();
        rows[0].1["result"]["structuredContent"]["scores_by_category"]["coding"]["score"] = json!(69.51);
        let result = source::snapshot(cache.good.as_ref(), rows.clone());
        assert!(result.unwrap_err().contains("10"));
        rows[0].1["result"]["structuredContent"]["scores_by_category"]["coding"]["score"] = json!(69.5);
        assert!(source::snapshot(cache.good.as_ref(), rows).is_ok());
    }
}
