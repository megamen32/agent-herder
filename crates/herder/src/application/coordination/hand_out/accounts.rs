use super::{Place, WorkerModels};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Default)]
pub(in crate::application::coordination) struct Slots {
    limits: Value,
    left: BTreeMap<String, usize>,
}

// A retry can leave several dispatches for the same item, even across models.
fn current<'a>(
    runs: impl Iterator<Item = &'a Value>,
) -> BTreeMap<(&'a str, &'a str), (u64, Option<&'a str>)> {
    let mut items = BTreeMap::new();
    for run in runs {
        for row in run["dispatch"]
            .as_object()
            .into_iter()
            .flat_map(|rows| rows.values())
        {
            let item = &row["hand_out_item"];
            let (Some(topic), Some(id)) = (item[0].as_str(), item[1].as_str()) else {
                continue;
            };
            let at = row["dispatched_at"]
                .as_u64()
                .or_else(|| row["started_at"].as_u64())
                .unwrap_or_default();
            let entry = items.entry((topic, id)).or_insert((0, None));
            if at >= entry.0 {
                *entry = (at, row["model"].as_str());
            }
        }
    }
    items
}

fn keys<'a>(limits: &'a Value, model: Option<&str>) -> impl Iterator<Item = &'a String> {
    model
        .and_then(|m| limits[m]["accounts"].as_object())
        .into_iter()
        .flat_map(|a| a.keys())
}

impl Slots {
    fn new(models: &WorkerModels, limits: Value) -> Self {
        let left = models
            .account_parallel
            .iter()
            .map(|(id, n)| (id.clone(), n.get()))
            .collect();
        Self { limits, left }
    }

    #[cfg(unix)]
    pub(in crate::application::coordination) fn read(
        models: &WorkerModels,
        limits: Value,
        store: &super::super::channel_store::ChannelStore,
        jobs: Option<&crate::application::automation_jobs::JobRegistry>,
        now: i64,
    ) -> std::io::Result<Self> {
        let mut slots = Self::new(models, limits);
        let Some(jobs) = jobs.filter(|_| !slots.left.is_empty()) else {
            return Ok(slots);
        };
        let live = jobs.live()?;
        let runs = live
            .iter()
            .filter(|job| job.kind == "workflow" && !job.state.terminal())
            .filter_map(|job| job.result.as_ref());
        let mut channels = BTreeMap::new();
        for ((topic, id), (_, model)) in current(runs) {
            let Some(path) = store.topic_path(topic) else {
                continue;
            };
            let channel = match channels.entry(topic) {
                std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(store.read(&path)?)
                }
            };
            if let Some(task) = channel.tasks.get(&id.trim().to_lowercase())
                && task.assignee.as_deref().is_some_and(super::is_hands)
                && matches!(
                    super::standing(channel, task, now),
                    super::Standing::Held | super::Standing::Asked
                )
            {
                slots.charge(model);
            }
        }
        Ok(slots)
    }

    pub(in crate::application::coordination) fn first(&self, route: &[Place]) -> Option<usize> {
        route.iter().position(|place| {
            !place.members.is_empty()
                || keys(&self.limits, place.model.as_deref())
                    .all(|id| self.left.get(id) != Some(&0))
        })
    }

    pub(super) fn charge(&mut self, model: Option<&str>) {
        for id in keys(&self.limits, model) {
            if let Some(n) = self.left.get_mut(id) {
                *n = n.saturating_sub(1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_the_current_model_counts_once() {
        let run = json!({"dispatch":{
            "new":{"hand_out_item":["a","one"],"model":"p/b","dispatched_at":9},
            "old":{"hand_out_item":["a","one"],"model":"q/c","dispatched_at":2}
        }});
        let models =
            serde_json::from_value(json!({"accountParallel":{"shared":1,"second":1}})).unwrap();
        let mut slots = Slots::new(
            &models,
            json!({"p/a":{"accounts":{"shared":{}}},
            "p/b":{"accounts":{"shared":{}}},"p-herder-side/a":{"accounts":{"second":{}}},
            "q/c":{"accounts":{"second":{}}}}),
        );
        for (_, model) in current(std::iter::once(&run)).into_values() {
            slots.charge(model);
        }
        for (models, first) in [
            (vec!["p/a", "p/b"], None),
            (vec!["p/a", "q/c"], Some(1)),
            (vec!["p-herder-side/a"], Some(0)),
            (vec!["unknown"], Some(0)),
        ] {
            let route: Vec<_> = models
                .into_iter()
                .map(|m| Place {
                    instance: "fixture".into(),
                    model: Some(m.into()),
                    members: vec![],
                })
                .collect();
            assert_eq!(slots.first(&route), first);
        }
    }
}
