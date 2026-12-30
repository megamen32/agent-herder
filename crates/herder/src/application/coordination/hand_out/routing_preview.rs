//! Shared inputs for a real hand-out and the read-only settings preview.

use super::{Slots, WorkerModels};
use crate::application::{
    automation_jobs::JobRegistry,
    coordination::{
        channel::Size,
        channel_store::ChannelStore,
        model_results_read, worker_limits,
        worker_models::{for_item, levels, strength},
    },
};
use serde_json::Value;
use std::{collections::BTreeMap, path::Path};

fn arena(strength: &BTreeMap<String, strength::Strength>) -> BTreeMap<String, u32> {
    strength
        .iter()
        .filter_map(|(name, rating)| Some((name.clone(), rating.coding?)))
        .collect()
}

pub(in crate::application::coordination) fn load_scores(
    store: &ChannelStore,
    models: &WorkerModels,
    refresh: Option<&JobRegistry>,
) -> levels::Scores {
    let arena = arena(&strength::read(store.root(), models));
    let bench = if arena.is_empty() {
        Vec::new()
    } else {
        model_results_read::quality(store, refresh)
    };
    levels::Scores::from_snapshot(arena, bench)
}

/// Decisions for each configured size/project before a particular item's kind
/// and live occupancy are known. This makes no changes to settings or limits.
pub fn previews(
    root: &Path,
    models: WorkerModels,
    limits: Value,
    now: i64,
    strength: &BTreeMap<String, strength::Strength>,
) -> BTreeMap<String, BTreeMap<Size, levels::Plan>> {
    let models = worker_limits::with_limits(models, &limits, now);
    let mut slots = Slots::new(&models, limits);
    slots.now = now;
    slots.scores =
        levels::Scores::from_snapshot(arena(strength), model_results_read::cached_quality(root));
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
                    (size, slots.plan(models, topic, size, &names, false))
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
    fn preview_groups_scores_and_explains_the_model_with_more_room() {
        let models = serde_json::from_value(json!({
            "sizes":{"L":["A","B"]}, "projects":{"strict":{"equalPercent":0}},
            "places":{"A":{"instance":"oc","model":"a"},"B":{"instance":"oc","model":"b"}}
        }))
        .unwrap();
        let quota = |left| json!({"remainingPercent":left,"resetAt":500,"periodSeconds":1000});
        let limits = json!({"a":quota(60), "b":quota(80)});
        let models = worker_limits::with_limits(models, &limits, 0);
        let mut slots = Slots::new(&models, limits);
        let ratings = |coding| strength::Strength {
            rank: 1,
            of: 80,
            coding,
            effort: None,
            ours: None,
        };
        let strength = [
            ("A".into(), ratings(Some(10_000))),
            ("B".into(), ratings(Some(9_000))),
        ]
        .into();
        slots.scores = levels::Scores::from_snapshot(arena(&strength), vec![]);
        let preview = json!(by_project(&models, &slots));
        assert_eq!(preview[""]["L"]["levels"].as_array().unwrap().len(), 1);
        assert_eq!(
            preview[""]["L"]["winner"],
            json!({"name":"B","model":"b","level":1,"status":{"reason":"ready","room":30000}})
        );
        assert_eq!(preview["strict"]["L"]["winner"]["name"], "A");
    }
}
