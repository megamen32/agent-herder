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
) -> BTreeMap<(&'a str, &'a str), (u64, Option<&'a str>, bool)> {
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
            let entry = items.entry((topic, id)).or_insert((0, None, true));
            if at >= entry.0 {
                // A completed worker turn may leave the workflow alive while it
                // waits for PR checks. Such a queued check does not consume an
                // account slot; an in-flight delivery still does.
                let awaiting = row["awaiting_receipt"].as_bool().unwrap_or(true);
                *entry = (at, row["model"].as_str(), awaiting);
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
        for ((topic, id), (_, model, awaiting)) in current(runs) {
            if !awaiting {
                continue;
            }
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

    /// The places whose account has room, in their order. Members of the mail have
    /// no account, but may all be busy, so models of full accounts alone hold the item back.
    pub(in crate::application::coordination) fn fitting(&self, route: Vec<Place>) -> Option<Vec<Place>> {
        let modelled = |route: &[Place]| route.iter().any(|place| place.members.is_empty());
        let had = modelled(&route);
        let left: Vec<Place> = route
            .into_iter()
            .filter(|place| {
                keys(&self.limits, place.model.as_deref()).all(|id| self.left.get(id) != Some(&0))
            })
            .collect();
        (!left.is_empty() && (modelled(&left) || !had)).then_some(left)
    }

    /// A start takes a slot of the first model it can reach, also behind members of the mail.
    pub(super) fn take(&mut self, route: &[Place]) {
        let first = route.iter().find(|place| place.members.is_empty());
        self.charge(first.and_then(|place| place.model.as_deref()));
    }

    fn charge(&mut self, model: Option<&str>) {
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
        for (_, model, awaiting) in current(std::iter::once(&run)).into_values() {
            if awaiting {
                slots.charge(model);
            }
        }

        let waiting = json!({"dispatch":{
            "queued":{"hand_out_item":["a","waiting"],"model":"p/b","dispatched_at":10,"awaiting_receipt":false}
        }});
        let waiting_current = current(std::iter::once(&waiting));
        assert_eq!(waiting_current[&("a", "waiting")].2, false);
        for (route, wanted) in [
            (vec!["p/a", "p/b"], None),
            (vec!["p/a", "q/c"], Some(vec!["q/c"])),
            (vec!["q/c", "p/a", "unknown"], Some(vec!["q/c", "unknown"])),
            (vec!["p-herder-side/a"], Some(vec!["p-herder-side/a"])),
            (vec!["unknown"], Some(vec!["unknown"])),
            (vec!["@dot"], Some(vec!["@dot"])),
            (vec!["@dot", "p/a"], None),
            (vec!["@dot", "p/a", "q/c"], Some(vec!["@dot", "q/c"])),
        ] {
            assert_eq!(slots.fitting(places(&route)), wanted.map(|w| places(&w)), "{route:?}");
        }
        slots.take(&places(&["@dot", "q/c"]));
        assert_eq!(slots.fitting(places(&["@dot", "q/c"])), None);
    }

    fn places(names: &[&str]) -> Vec<Place> {
        let place = |name: &&str| match name.strip_prefix('@') {
            Some(member) => Place { instance: String::new(), model: None, members: vec![member.into()] },
            None => Place { instance: "fixture".into(), model: Some((*name).into()), members: vec![] },
        };
        names.iter().map(place).collect()
    }
}
