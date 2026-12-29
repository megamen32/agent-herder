use super::{Place, Task, WorkerModels};
use crate::workflows::JournalValue;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub(in crate::application::coordination) struct Slots {
    limits: Value,
    left: BTreeMap<String, usize>,
    /// Topic and key of the items whose worker has answered: only the checks of the PR are awaited.
    answered: BTreeSet<(String, String)>,
    /// Unix seconds of the decision.
    now: i64,
}

/// Over this share of its short (5 h) window an account takes no new item, so that the work
/// already running there and the owner's own chats get to the end of the window.
const SHORT_WINDOW_FULL: f64 = 90.;
/// A reading of the short window older than this says nothing any more.
const SHORT_WINDOW_FRESH_S: i64 = 900;

/// Whether an account has nearly used its short window. The week does not count: it may be used
/// up. An unknown, stale or already reset window counts as free.
fn nearly_used(account: &Value, now: i64) -> bool {
    let session = &account["session"];
    let fresh = session["seenAt"].as_i64().is_some_and(|seen| (0..=SHORT_WINDOW_FRESH_S).contains(&(now - seen)));
    let before_reset = session["resetAt"].as_i64().is_none_or(|reset| reset > now);
    fresh && before_reset && session["used"].as_f64().is_some_and(|used| used > SHORT_WINDOW_FULL)
}

/// The last ask of an item in the live runs.
#[derive(Debug, Default, PartialEq)]
struct Ask<'a> {
    at: u64,
    model: Option<&'a str>,
    answered: bool,
}

// A retry can leave several dispatches for the same item, even across models.
fn current<'a>(
    runs: impl Iterator<Item = &'a Value>,
) -> BTreeMap<(&'a str, &'a str), Ask<'a>> {
    let mut items = BTreeMap::new();
    for run in runs {
        for (key, row) in run["dispatch"].as_object().into_iter().flatten() {
            let item = &row["hand_out_item"];
            let (Some(topic), Some(id)) = (item[0].as_str(), item[1].as_str()) else {
                continue;
            };
            let at = row["dispatched_at"]
                .as_u64()
                .or_else(|| row["started_at"].as_u64())
                .unwrap_or_default();
            let entry = items.entry((topic, id)).or_insert_with(Ask::default);
            if at >= entry.at {
                // A failed ask is not an answer: the run still decides who goes on.
                let answered = serde_json::from_value::<JournalValue>(run["journal"][key].clone()).is_ok_and(|v| v.is_ok());
                *entry = Ask { at, model: row["model"].as_str(), answered };
            }
        }
    }
    items
}

fn key(id: &str) -> String {
    id.trim().to_lowercase()
}

fn answered(asks: &BTreeMap<(&str, &str), Ask>) -> BTreeSet<(String, String)> {
    let done = asks.iter().filter(|(_, ask)| ask.answered);
    done.map(|((topic, id), _)| ((*topic).to_owned(), key(id))).collect()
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
        Self { limits, left, answered: BTreeSet::new(), now: 0 }
    }

    /// Whether an item in work only waits for the checks of its PR and so takes no place.
    pub(super) fn only_waits(&self, topic: &str, task: &Task) -> bool {
        self.answered.contains(&(topic.to_owned(), key(&task.id)))
    }

    #[cfg(test)]
    pub(super) fn with_runs<'a>(runs: impl Iterator<Item = &'a Value>) -> Self {
        Self { answered: answered(&current(runs)), ..Self::default() }
    }

    #[cfg(unix)]
    pub(in crate::application::coordination) fn read(
        models: &WorkerModels,
        limits: Value,
        store: &super::super::channel_store::ChannelStore,
        jobs: Option<&crate::application::automation_jobs::JobRegistry>,
        now: i64,
    ) -> std::io::Result<Self> {
        let mut slots = Self { now: now / 1000, ..Self::new(models, limits) };
        let Some(jobs) = jobs else {
            return Ok(slots);
        };
        let live = match jobs.live() {
            Ok(live) => live,
            // Without a number per account an unread run only means that its items count as at work.
            Err(_) if slots.left.is_empty() => return Ok(slots),
            Err(error) => return Err(error),
        };
        let runs = live
            .iter()
            .filter(|job| job.kind == "workflow" && !job.state.terminal())
            .filter_map(|job| job.result.as_ref());
        let asks = current(runs);
        slots.answered = answered(&asks);
        if slots.left.is_empty() {
            return Ok(slots);
        }
        let mut channels = BTreeMap::new();
        for ((topic, id), ask) in asks.into_iter().filter(|(_, ask)| !ask.answered) {
            let Some(path) = store.topic_path(topic) else {
                continue;
            };
            let channel = match channels.entry(topic) {
                std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(store.read(&path)?)
                }
            };
            if let Some(task) = channel.tasks.get(&key(id))
                && task.assignee.as_deref().is_some_and(super::is_hands)
                && matches!(
                    super::standing(channel, task, now),
                    super::Standing::Held | super::Standing::Asked
                )
            {
                slots.charge(ask.model);
            }
        }
        Ok(slots)
    }

    /// The places whose account has room, in their order. An account at its parallel limit or
    /// with a nearly used short window has none. Members of the mail have
    /// no account, but may all be busy, so models of full accounts alone hold the item back.
    pub(in crate::application::coordination) fn fitting(&self, route: Vec<Place>) -> Option<Vec<Place>> {
        let modelled = |route: &[Place]| route.iter().any(|place| place.members.is_empty());
        let had = modelled(&route);
        let left: Vec<Place> = route
            .into_iter()
            .filter(|place| {
                let model = place.model.as_deref();
                let room = |id: &String| {
                    let account = &self.limits[model.unwrap_or_default()]["accounts"][id];
                    self.left.get(id) != Some(&0) && !nearly_used(account, self.now)
                };
                keys(&self.limits, model).all(room)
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
        for ask in current(std::iter::once(&run)).into_values() {
            slots.charge(ask.model);
        }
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

    #[test]
    fn an_answered_ask_is_told_from_one_still_at_work() {
        let ok = json!({"ok": true, "value": {"outcome": "done"}});
        let failed = json!({"ok": false, "error": "quota"});
        for (name, journal, second, wanted) in [
            ("just asked", json!({}), false, false),
            ("answered", json!({"one": ok}), false, true),
            ("the ask failed", json!({"one": failed}), false, false),
            ("a repair runs", json!({"one": ok}), true, false),
            ("the repair is answered", json!({"one": ok, "two": ok}), true, true),
        ] {
            let mut run = json!({"journal": journal, "dispatch": {
                "one": {"hand_out_item": ["a", "One"], "model": "p/a", "dispatched_at": 2, "awaiting_receipt": false}}});
            if second {
                run["dispatch"]["two"] = json!({"hand_out_item": ["a", "One"], "model": "p/a", "started_at": 5});
            }
            let asks = current(std::iter::once(&run));
            assert_eq!(asks[&("a", "One")].answered, wanted, "{name}");
            assert_eq!(answered(&asks).contains(&("a".into(), "one".into())), wanted, "{name}");
        }
    }

    #[test]
    fn a_nearly_used_short_window_gives_the_item_to_the_next_place() {
        let now = 1_000_000;
        let session = |used: f64, reset: Option<i64>, seen: Option<i64>| json!({"session": {"used": used, "resetAt": reset, "seenAt": seen}});
        let free = json!({});
        let at = |used| session(used, Some(now + 3600), Some(now - 60));
        let week_full = json!({"weekLeft": 0.0, "session": {"used": 10.0, "resetAt": now + 3600, "seenAt": now - 60}});
        let route = ["p/a", "q/b"];
        for (name, first, second, wanted) in [
            ("under", at(89.), free.clone(), Some(vec!["p/a", "q/b"])),
            ("over", at(91.), free.clone(), Some(vec!["q/b"])),
            ("reset already past", session(99., Some(now - 1), Some(now - 60)), free.clone(), Some(vec!["p/a", "q/b"])),
            ("reset unknown", session(91., None, Some(now - 60)), free.clone(), Some(vec!["q/b"])),
            ("unknown", free.clone(), free.clone(), Some(vec!["p/a", "q/b"])),
            ("never seen", session(99., Some(now + 3600), None), free.clone(), Some(vec!["p/a", "q/b"])),
            ("stale", session(99., Some(now + 3600), Some(now - SHORT_WINDOW_FRESH_S - 1)), free.clone(), Some(vec!["p/a", "q/b"])),
            ("only the week full", week_full, free.clone(), Some(vec!["p/a", "q/b"])),
            ("two accounts over", at(91.), at(95.), None),
            ("two accounts, the second over", at(50.), at(95.), Some(vec!["p/a"])),
        ] {
            let limits = json!({"p/a": {"accounts": {"one": first}}, "q/b": {"accounts": {"two": second}}});
            let slots = Slots { limits, now, ..Slots::default() };
            assert_eq!(slots.fitting(places(&route)), wanted.map(|w| places(&w)), "{name}");
        }
    }

    fn places(names: &[&str]) -> Vec<Place> {
        let place = |name: &&str| match name.strip_prefix('@') {
            Some(member) => Place { instance: String::new(), model: None, members: vec![member.into()] },
            None => Place { instance: "fixture".into(), model: Some((*name).into()), members: vec![] },
        };
        names.iter().map(place).collect()
    }
}
