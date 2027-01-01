//! Shared inputs for a real hand-out and the read-only settings preview.

use super::{RouteContext, Slots, WorkerModels};
use crate::adapters::worker_usage::hand_out_rating::{self, Ratings};
use crate::application::{
    automation_jobs::JobRegistry,
    coordination::{
        channel::Size,
        channel_store::ChannelStore,
        quota_targets::Targets,
        model_results_read, worker_limits,
        worker_models::{for_item, levels},
    },
};
use serde_json::Value;
use std::{collections::BTreeMap, path::Path};

fn read_ratings(root: &Path, models: &WorkerModels) -> Ratings {
    let places = models
        .places
        .iter()
        .filter_map(|(name, place)| Some((name.clone(), place.model.clone()?)));
    hand_out_rating::read(root, &models.coding_rating_overrides, places)
}

fn scores(ratings: Ratings, bench: Vec<levels::BenchRow>) -> levels::Scores {
    let efforts = ratings.iter().filter_map(|(name, (_, effort))| {
        Some((name.clone(), effort.clone()?))
    }).collect();
    let mut scores = levels::Scores::from_snapshot(
        ratings.into_iter().map(|(name, (score, _))| (name, score)).collect(),
        bench,
    );
    scores.efforts = efforts;
    scores
}

pub(in crate::application::coordination) fn load_scores(
    store: &ChannelStore,
    models: &WorkerModels,
    refresh: Option<&JobRegistry>,
) -> levels::Scores {
    let ratings = read_ratings(store.root(), models);
    let bench = if ratings.is_empty() {
        Vec::new()
    } else {
        model_results_read::quality(store, refresh)
    };
    scores(ratings, bench)
}

/// Decisions for each configured size/project before a particular item's kind
/// and live occupancy are known. This makes no changes to settings or limits.
pub fn previews(
    root: &Path,
    models: WorkerModels,
    limits: Value,
    now: i64,
) -> BTreeMap<String, BTreeMap<Size, levels::Plan>> {
    let models = worker_limits::with_limits(models, &limits, now);
    let targets = Targets::read(root).unwrap_or_default();
    let mut slots = Slots::with_targets(&models, limits, now, &targets);
    slots.scores = scores(
        read_ratings(root, &models),
        model_results_read::cached_quality(root),
    );
    by_project(&models, &slots)
}

fn by_project(
    models: &WorkerModels,
    slots: &Slots,
) -> BTreeMap<String, BTreeMap<Size, levels::Plan>> {
    std::iter::once("")
        .chain(models.projects.keys().map(String::as_str))
        .map(|topic| {
            let sizes = [Size::S, Size::M, Size::L]
                .into_iter()
                .map(|size| {
                    let names = for_item(models, topic, size);
                    (
                        size,
                        slots.plan(models, topic, size, &names, RouteContext {
                            folder: models.projects.get(topic).and_then(|project| project.folder.as_deref()),
                            ..RouteContext::default()
                        }),
                    )
                })
                .collect();
            (topic.to_owned(), sizes)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rating_snapshot_retains_the_local_effort() {
        let scores = scores([("known".into(), (9000, Some("high".into()))), ("unknown".into(), (7000, None))].into(), vec![]);
        assert_eq!(scores.base, BTreeMap::from([("known".into(), 9000), ("unknown".into(), 7000)]));
        assert_eq!(scores.efforts, BTreeMap::from([("known".into(), "high".into())]));
    }

    #[test]
    fn preview_groups_scores_and_explains_the_model_with_more_room() {
        let models = serde_json::from_value(json!({
            "sizes":{"L":["A","B"]}, "projects":{"strict":{"equalPercent":0}},
            "places":{"A":{"instance":"oc","model":"a"},"B":{"instance":"oc","model":"b"}}
        }))
        .unwrap();
        let quota = |left| json!({"remainingPercent":left,"resetAt":500,"periodSeconds":1000});
        let limits = json!({"a":quota(60), "b":quota(80)});
        let models = worker_limits::with_limits(models, &limits, 0);
        let mut slots = Slots::new(&models, limits, 0);
        slots.scores = levels::Scores::from_snapshot(
            [("A".into(), 10_000), ("B".into(), 9_000)].into(),
            vec![],
        );
        let preview = json!(by_project(&models, &slots));
        assert_eq!(preview[""]["L"]["levels"].as_array().unwrap().len(), 1);
        assert_eq!(
            preview[""]["L"]["winner"],
            json!({"name":"B","model":"b","level":1,"status":{"reason":"ready","room":30000}})
        );
        assert_eq!(preview["strict"]["L"]["winner"]["name"], "A");
    }

    #[test]
    fn account_metadata_without_quota_does_not_make_a_place_metered() {
        let models = serde_json::from_value(json!({
            "sizes":{"L":["A","B"]},
            "places":{"A":{"instance":"oc","model":"a"},"B":{"instance":"oc","model":"b"}}
        }))
        .unwrap();
        let limits = json!({"a":{"accounts":{"metadata-only":{}}},"b":{"remainingPercent":60}});
        let mut slots = Slots::new(&models, limits, 0);
        slots.scores = levels::Scores::from_snapshot(
            [("A".into(), 9_000), ("B".into(), 10_000)].into(),
            vec![],
        );
        let preview = json!(by_project(&models, &slots));
        assert_eq!(preview[""]["L"]["levels"].as_array().unwrap().len(), 2);
        assert!(preview[""]["L"]["levels"][0][0]["rating"].is_null());
        assert_eq!(preview[""]["L"]["winner"]["name"], "A");
    }

    #[test]
    fn equal_models_use_the_remaining_room_after_another_start() {
        let models: WorkerModels = serde_json::from_value(json!({
            "sizes":{"L":["A","B"]},
            "places":{"A":{"instance":"oc","model":"a"},"B":{"instance":"oc","model":"b"}}
        }))
        .unwrap();
        let quota = |account: &str, left| {
            json!({
                "remainingPercent":left, "weekLeft":left, "weekSize":1,
                "weekReset":crate::domain::limit_period::WEEK_SECONDS / 2,
                "itemPercent":4, "accounts":{(account):{}}
            })
        };
        let limits = json!({"a":quota("left",60), "b":quota("right",62)});
        for by_mark in [true, false] {
            let models = worker_limits::with_limits(WorkerModels { by_mark, ..models.clone() }, &limits, 0);
            let mut slots = Slots::new(&models, limits.clone(), 0);
            slots.scores = levels::Scores::from_snapshot(
                [("A".into(), 10_000), ("B".into(), 9_000)].into(),
                vec![],
            );
            let pick = |slots: &Slots| {
                slots.plan(
                    &models,
                    "",
                    Size::L,
                    &for_item(&models, "", Size::L),
                    RouteContext::default(),
                )
            };
            let first = pick(&slots);
            assert_eq!(first.route[0].model.as_deref(), Some("b"));
            slots.take(&first.route);
            assert_eq!(pick(&slots).route[0].model.as_deref(), Some("a"), "byMark={by_mark}");
        }
    }
}
