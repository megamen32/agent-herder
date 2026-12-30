//! Arena Agent strength at the effort nearest to the one our workers use.

use super::WorkerModels;
use crate::adapters::worker_usage::{entry, model_id};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;

const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Strength {
    pub rank: u64,
    pub of: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coding: Option<u32>,
    /// The effort Arena measured the chosen variant at, when it names one.
    pub effort: Option<String>,
    /// The effort our workers use, when it is known.
    pub ours: Option<String>,
}

fn level(effort: Option<&str>) -> Option<usize> {
    let effort = effort?.to_ascii_lowercase();
    EFFORTS.iter().position(|known| *known == effort)
}

fn last(id: &str) -> &str {
    id.rsplit('/').next().unwrap_or(id)
}

/// The rating of the model, found the way its price is, or under another
/// vendor that has the same model id.
fn rating<'a>(prices: &'a Value, model: &str) -> Option<&'a Value> {
    let found = |row: &'a Value| Some(&row["arena_agent"]).filter(|rating| rating.is_object());
    entry(prices, model).and_then(found).or_else(|| {
        let id = last(model_id(prices, model)?);
        // OpenCode offers the same model for nothing under an id with this ending.
        let id = id.strip_suffix("-free").unwrap_or(id);
        prices["models"].as_object()?.iter().filter(|(key, _)| last(key) == id).find_map(|(_, row)| found(row))
    })
}

fn variants(rating: &Value) -> &[Value] {
    rating["variants"].as_array().filter(|rows| !rows.is_empty())
        .map_or_else(|| std::slice::from_ref(rating), Vec::as_slice)
}

/// Normalize against the whole saved Agent board, not the current shortlist.
/// It contains Arena Agent's native scores, not the raw text leaderboard Elo.
fn index(prices: &Value, score: f64) -> Option<u32> {
    let (low, high) = prices["models"].as_object()?.values()
        .filter_map(|row| row.get("arena_agent"))
        .flat_map(variants).filter_map(|row| row["score"].as_f64())
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), score| (low.min(score), high.max(score)));
    let span = high - low;
    (span.is_finite() && span > 0.).then(|| (10_000. * ((score - low) / span).clamp(0., 1.)).round() as u32)
}

/// The variant whose effort is nearest to ours; a tie goes to the lower
/// effort, and without our effort the lowest measured one stands in.
pub fn strength(prices: &Value, model: &str, ours: Option<&str>) -> Option<Strength> {
    let rating = rating(prices, model)?;
    let of = rating["of"].as_u64()?;
    let ours = level(ours);
    let distance = |row: &&Value| match (level(row["effort"].as_str()), ours) {
        (Some(at), Some(ours)) => (0, at.abs_diff(ours), at),
        (Some(at), None) => (0, 0, at),
        (None, _) => (1, 0, 0),
    };
    let chosen = variants(rating).iter().filter(|row| row["rank"].is_u64()).min_by_key(distance)?;
    let name = |at: Option<usize>| at.map(|at| EFFORTS[at].to_owned());
    Some(Strength { rank: chosen["rank"].as_u64()?, of, coding: chosen["score"].as_f64().and_then(|score| index(prices, score)), effort: name(level(chosen["effort"].as_str())), ours: name(ours) })
}

/// Every place with a rating. `look` gives the real model id of a place's
/// model and the effort our workers start it with.
pub fn all(prices: &Value, models: &WorkerModels, look: impl Fn(&str) -> (String, Option<String>)) -> BTreeMap<String, Strength> {
    models.places.iter().filter_map(|(name, place)| {
        let (model, ours) = look(place.model.as_deref()?);
        Some((name.clone(), strength(prices, &model, ours.as_deref())?))
    }).collect()
}

/// The ratings from the price file on disk; its refresh runs elsewhere, so
/// the page never waits for the network here.
pub fn read(root: &std::path::Path, models: &WorkerModels) -> BTreeMap<String, Strength> {
    let prices = crate::adapters::worker_usage::load(&root.join("worker-prices.json"));
    let routes = crate::adapters::worker_usage::Routes::read();
    all(&prices, models, |model| (routes.resolve(model).1, routes.effort(model)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn prices() -> Value {
        json!({"models":{
            "openai/gpt-6.3-astra":{"arena_agent":{"rank":2,"of":81,"score":0.295,"effort":"Max","variants":[
                {"effort":"Max","rank":2,"score":0.295,"date":"2026-12-23"},
                {"effort":"Medium","rank":8,"score":0.211,"date":"2026-12-23"}]}},
            "anthropic/claude-opus-5-6":{"arena_agent":{"rank":4,"of":81,"score":0.265,"effort":"High","variants":[
                {"effort":"High","rank":4,"score":0.265,"date":"2026-12-23"}]}},
            "openai/gpt-6-luna":{"arena_agent":{"rank":61,"of":81,"score":-0.050,"effort":"Medium","variants":[
                {"effort":"Medium","rank":61,"score":-0.050},{"effort":"Low","rank":66,"score":-0.061}]}},
            "minimax/MiniMax-M4":{"arena_agent":{"rank":22,"of":81,"score":0.114,"effort":null,"variants":[
                {"effort":null,"rank":22,"score":0.114}]}},
            "zhipuai/glm-5.4":{"arena_agent":{"rank":34,"of":81,"score":0.032,"effort":"Max","variants":[]}},
            "deepseek/deepseek-v4.1-flash":{"arena_agent":{"rank":30,"of":82,"score":0.055,"effort":"Max","variants":[
                {"effort":"Max","rank":30,"score":0.055}]}},
            "openai/gpt-tie":{"arena_agent":{"rank":3,"of":81,"effort":"High","variants":[
                {"effort":"High","rank":3},{"effort":"Low","rank":9}]}},
            "openai/priced-only":{"models_dev":{"model":{"cost":{"input":1,"output":2}}}}
        }})
    }

    #[test]
    fn the_variant_nearest_to_our_effort_is_taken() {
        let prices = prices();
        let row = |rank, effort: Option<&str>, ours: Option<&str>| Some(Strength {
            rank, of: 81, coding: None, effort: effort.map(str::to_owned), ours: ours.map(str::to_owned),
        });
        for (model, ours, expected) in [
            ("opencodex/gpt-6.3-astra", Some("medium"), row(8, Some("medium"), Some("medium"))),
            ("opencodex/gpt-6.3-astra", Some("low"), row(8, Some("medium"), Some("low"))),
            ("opencodex/gpt-6.3-astra", Some("xhigh"), row(2, Some("max"), Some("xhigh"))),
            ("opencodex/gpt-6.3-astra", Some("High"), row(8, Some("medium"), Some("high"))),
            ("opencodex/gpt-6.3-astra", None, row(8, Some("medium"), None)),
            ("opencodex/gpt-6-luna", Some("medium"), row(61, Some("medium"), Some("medium"))),
            ("opencodex/gpt-6-luna", Some("low"), row(66, Some("low"), Some("low"))),
            ("opencodex/gpt-6-luna", Some("unheard"), row(66, Some("low"), None)),
            ("claude/claude-opus-5-6", Some("low"), row(4, Some("high"), Some("low"))),
            ("minimax-coding-plan/MiniMax-M4", Some("low"), row(22, None, Some("low"))),
            ("zai-coding-plan/glm-5.4", None, row(34, Some("max"), None)),
            ("omniroute/zhipuai/glm-5.4", Some("max"), row(34, Some("max"), Some("max"))),
            ("opencode/deepseek-v4.1-flash-free", None, Some(Strength { rank: 30, of: 82, coding: None, effort: Some("max".to_owned()), ours: None })),
            ("opencodex/gpt-tie", Some("medium"), row(9, Some("low"), Some("medium"))),
            ("opencodex/priced-only", Some("low"), None),
            ("opencodex/unknown", Some("low"), None),
        ] {
            assert_eq!(strength(&prices, model, ours).map(|row| Strength { coding: None, ..row }), expected, "{model} {ours:?}");
        }
    }

    #[test]
    fn coding_index_uses_the_full_board_and_the_selected_effort() {
        let prices = prices();
        let at = |effort| strength(&prices, "opencodex/gpt-6.3-astra", Some(effort)).unwrap().coding;
        assert_eq!(at("max"), Some(10_000));
        assert_eq!(at("medium"), Some(7640));
        assert_eq!(strength(&prices, "opencodex/gpt-tie", Some("low")).unwrap().coding, None);
        assert!(index(&json!({"models":{"single":{"arena_agent":{"score":1500}}}}), 1500.).is_none());
        let elo_like = json!({"models":{"low":{"arena_agent":{"score":1400}},
            "top":{"arena_agent":{"score":1793}},"seventh":{"arena_agent":{"score":1658}}}});
        assert_eq!(index(&elo_like, 1793.), Some(10_000));
        assert!(index(&elo_like, 1658.).unwrap() < 9000);
    }

    #[test]
    fn every_place_with_a_rating_is_named() {
        let models: WorkerModels = serde_json::from_value(json!({"places":{
            "GPT Astra":{"instance":"oc","model":"opencodex/night"},
            "No model":{"instance":"pro100"},
            "Unrated":{"instance":"oc","model":"opencodex/unknown"}}})).unwrap();
        let look = |model: &str| match model {
            "opencodex/night" => ("opencodex/gpt-6.3-astra".to_owned(), Some("low".to_owned())),
            other => (other.to_owned(), None),
        };
        let found = all(&prices(), &models, look);
        assert_eq!(json!(found), json!({"GPT Astra":{"rank":8,"of":81,"coding":7640,"effort":"medium","ours":"low"}}));
    }
}
