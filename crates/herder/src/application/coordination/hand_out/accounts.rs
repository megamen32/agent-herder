use super::{Place, WorkerModels};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Default)]
pub(in crate::application::coordination) struct Slots {
    limits: Value,
    left: BTreeMap<String, usize>,
    refused: Vec<Refused>,
}

/// How long a place whose provider refused the sign-in is passed over.
pub(in crate::application::coordination) const REFUSED_MS: u64 = 3_600_000;

/// A place whose provider refused the sign-in within the last hour: the first refusal, its item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::application::coordination) struct Refused {
    pub instance: Option<String>,
    pub model: String,
    pub topic: Option<String>,
    pub item: Option<String>,
    pub since_ms: u64,
}

impl Refused {
    fn holds(&self, place: &Place) -> bool {
        place.model.as_deref() == Some(self.model.as_str())
            && self.instance.as_deref().is_none_or(|instance| instance == place.instance)
    }

    /// How the owner names the place: its instance and model.
    pub fn place(&self) -> String {
        self.instance.as_ref().map_or_else(|| self.model.clone(), |instance| format!("{instance}/{}", self.model))
    }
}

/// Pure: the places that refused the sign-in in the last `REFUSED_MS` before `now_ms`, each once,
/// with its first refusal. Asks record when they failed and why (workflows/app_ask_fail.rs).
pub(in crate::application::coordination) fn refused<'a>(runs: impl Iterator<Item = &'a Value>, now_ms: u64) -> Vec<Refused> {
    let mut places: BTreeMap<(Option<&str>, &str), Refused> = BTreeMap::new();
    let rows: Vec<&Value> = runs
        .flat_map(|run| run["dispatch"].as_object().into_iter().flat_map(|rows| rows.values()))
        .collect();
    let successful: BTreeMap<(Option<&str>, &str), u64> = rows
        .iter()
        .filter_map(|row| {
            let model = row["model"].as_str()?;
            if row["last_error"].is_string() {
                return None;
            }
            let at = row["dispatched_at"].as_u64().or_else(|| row["started_at"].as_u64())?;
            let instance = row["instance"].as_str().filter(|instance| !instance.is_empty());
            Some(((instance, model), at))
        })
        .fold(BTreeMap::new(), |mut latest, (key, at)| {
            latest.entry(key).and_modify(|current| *current = (*current).max(at)).or_insert(at);
            latest
        });
    for row in rows {
        let (Some(error), Some(model), Some(at)) = (row["last_error"].as_str(), row["model"].as_str(), row["failed_at"].as_u64()) else {
            continue;
        };
        let instance = row["instance"].as_str().filter(|instance| !instance.is_empty());
        if now_ms.saturating_sub(at) >= REFUSED_MS
            || !workflows_core::provider_error::sign_in_refused(error)
            || successful.get(&(instance, model)).is_some_and(|success_at| *success_at > at)
        {
            continue;
        }
        let instance = row["instance"].as_str().filter(|instance| !instance.is_empty());
        let refusal = Refused {
            instance: instance.map(str::to_owned),
            model: model.to_owned(),
            topic: row["hand_out_item"][0].as_str().map(str::to_owned),
            item: row["hand_out_item"][1].as_str().map(str::to_owned),
            since_ms: at,
        };
        let entry = places.entry((instance, model)).or_insert_with(|| refusal.clone());
        if at < entry.since_ms {
            *entry = refusal;
        }
    }
    places.into_values().collect()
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
        Self { limits, left, refused: Vec::new() }
    }

    /// Reads which places refused the sign-in lately; `fitting` passes them over.
    #[cfg(unix)]
    pub(in crate::application::coordination) fn read_refused(
        &mut self,
        jobs: Option<&crate::application::automation_jobs::JobRegistry>,
        now: i64,
    ) -> std::io::Result<&[Refused]> {
        if let Some(jobs) = jobs {
            let live = jobs.live()?;
            let runs = live.iter().filter(|job| job.kind == "workflow").filter_map(|job| job.result.as_ref());
            self.refused = refused(runs, u64::try_from(now).unwrap_or_default());
        }
        Ok(&self.refused)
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

    /// The places whose account has room and whose sign-in was not refused lately, in their order.
    /// Members of the mail have no account, but may all be busy, so models alone hold the item back.
    pub(in crate::application::coordination) fn fitting(&self, route: Vec<Place>) -> Option<Vec<Place>> {
        let modelled = |route: &[Place]| route.iter().any(|place| place.members.is_empty());
        let had = modelled(&route);
        let left: Vec<Place> = route
            .into_iter()
            .filter(|place| {
                keys(&self.limits, place.model.as_deref()).all(|id| self.left.get(id) != Some(&0))
                    && !self.refused.iter().any(|refusal| refusal.holds(place))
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
        for (_, model) in current(std::iter::once(&run)).into_values() {
            slots.charge(model);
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
    fn a_place_that_refused_the_sign_in_is_passed_over_for_an_hour() {
        let auth = r#"OpenCode turn reported an error: {"cause":"auth","httpStatus":401}"#;
        let row = |model: &str, instance: Value, error: &str, at: u64, item: &str| {
            json!({"model":model,"instance":instance,"last_error":error,"failed_at":at,"hand_out_item":["t",item]})
        };
        let run = json!({"dispatch":{
            "a":row("p/a", json!("fixture"), auth, 5_000, "late"),
            "b":row("p/a", json!("fixture"), auth, 2_000, "first"),
            "c":row("p/b", json!(null), "invalid_request 400", 4_000, "bad"),
            "d":row("p/c", json!(null), auth, 0, "old"),
            "e":{"model":"p/d","last_error":auth,"hand_out_item":["t","unstamped"]},
        }});
        let now = REFUSED_MS + 1_000;
        let found = refused(std::iter::once(&run), now);
        assert_eq!(found, vec![Refused {
            instance: Some("fixture".into()), model: "p/a".into(), topic: Some("t".into()),
            item: Some("first".into()), since_ms: 2_000,
        }]);
        assert_eq!(found[0].place(), "fixture/p/a");
        let slots = Slots { refused: found, ..Slots::default() };
        for (route, wanted) in [
            (vec!["p/a", "p/b"], Some(vec!["p/b"])),
            (vec!["p/a"], None),
            (vec!["@dot", "p/a"], None),
            (vec!["p/c", "p/d"], Some(vec!["p/c", "p/d"])),
        ] {
            assert_eq!(slots.fitting(places(&route)), wanted.map(|w| places(&w)), "{route:?}");
        }
        let other = Place { instance: "elsewhere".into(), model: Some("p/a".into()), members: vec![] };
        assert_eq!(slots.fitting(vec![other.clone()]), Some(vec![other]));
        assert!(refused(std::iter::once(&run), 2_000 + REFUSED_MS + 5_000).is_empty());
    }

    #[test]
    fn successful_later_dispatch_clears_prior_sign_in_refusal() {
        let auth = r#"OpenCode turn reported an error: {"cause":"auth","httpStatus":401}"#;
        let run = json!({"dispatch":{
            "failed":{"model":"p/a","instance":"fixture","last_error":auth,"failed_at":1_000,
                "dispatched_at":1_000,"hand_out_item":["t","one"]},
            "succeeded":{"model":"p/a","instance":"fixture","dispatched_at":2_000,
                "hand_out_item":["t","two"]}
        }});
        assert!(refused(std::iter::once(&run), 2_000 + 1_000).is_empty());
    }

    fn places(names: &[&str]) -> Vec<Place> {
        let place = |name: &&str| match name.strip_prefix('@') {
            Some(member) => Place { instance: String::new(), model: None, members: vec![member.into()] },
            None => Place { instance: "fixture".into(), model: Some((*name).into()), members: vec![] },
        };
        names.iter().map(place).collect()
    }
}
