use super::{Place, Task, WorkerModels};
use crate::workflows::JournalValue;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub(in crate::application::coordination) struct Slots {
    limits: Value,
    left: BTreeMap<String, usize>,
    refused: Vec<Refused>,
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

/// How long a place whose provider refused the sign-in is passed over.
pub(in crate::application::coordination) const REFUSED_MS: u64 = 3_600_000;

/// Credential sharing is declared in worker-models' `accountPlaces`. With no
/// declaration the harness instance is the scope; old rows may only name a model.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::application::coordination) enum SignInScope {
    Account(String),
    Instance(String),
    LegacyModel(String),
}

impl SignInScope {
    fn of(models: &WorkerModels, instance: Option<&str>, model: Option<&str>) -> Option<Self> {
        match instance.filter(|id| !id.is_empty()) {
            Some(id) => Some(super::worker_models::allowed::account(models, id, model)
                .map_or_else(|| Self::Instance(id.into()), Self::Account)),
            None => model.map(|id| Self::LegacyModel(id.into())),
        }
    }

    pub(super) fn name(&self) -> &str {
        match self {
            Self::Account(name) | Self::Instance(name) | Self::LegacyModel(name) => name,
        }
    }
}

/// One sign-in fault episode; repeated refusals keep the first notice nonce.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::application::coordination) struct Refused {
    pub scope: SignInScope,
    pub topic: Option<String>,
    pub item: Option<String>,
    pub since_ms: u64,
    pub(super) last_ms: u64,
}

impl Refused {
    fn holds(&self, models: &WorkerModels, place: &Place) -> bool {
        if !place.members.is_empty() {
            return false;
        }
        match &self.scope {
            SignInScope::LegacyModel(model) => place.model.as_ref() == Some(model),
            scope => SignInScope::of(models, Some(&place.instance), place.model.as_deref())
                .as_ref() == Some(scope),
        }
    }
}

/// Fold terminal auth faults and authenticated answers in order. A successful
/// answer clears the pause only if it was dispatched after the refusal: a
/// late answer from an old turn is not proof of a new sign-in.
pub(in crate::application::coordination) fn refused<'a>(
    runs: impl Iterator<Item = &'a Value>, models: &WorkerModels, now_ms: u64,
) -> Vec<Refused> {
    let mut events = Vec::new();
    for run in runs {
        for (key, row) in run["dispatch"].as_object().into_iter().flatten() {
            let model = row["model"].as_str();
            let instance = row["instance"].as_str().or_else(|| row["child_instance"].as_str());
            let auth = row["failure_kind"].as_str().map_or_else(
                || row["last_error"].as_str().is_some_and(workflows_core::provider_error::sign_in_refused),
                |kind| kind == "sign_in",
            );
            if auth && let Some(at) = row["failed_at"].as_u64() {
                events.push((at, true, row["hand_out_item"][0].as_str(), row["hand_out_item"][1].as_str(),
                    instance, model));
            }
            if let Some(at) = row["dispatched_at"].as_u64()
                && serde_json::from_value::<JournalValue>(run["journal"][key].clone()).is_ok_and(|v| v.is_ok())
            {
                events.push((at, false, None, None, instance, model));
            }
        }
    }
    // A same-millisecond answer cannot establish that it started after a refusal.
    events.sort_unstable();
    let mut places: BTreeMap<SignInScope, Refused> = BTreeMap::new();
    for (at, auth, topic, item, instance, model) in events {
        if at > now_ms {
            continue;
        }
        let Some(scope) = SignInScope::of(models, instance, model) else { continue };
        if !auth {
            places.remove(&scope);
            // Old, unscoped rows can only be cleared by a success on an equally
            // unscoped row; don't clear faults of a different account.
            continue;
        }
        let episode = places.entry(scope.clone()).or_insert_with(|| Refused {
            scope: scope.clone(), topic: topic.map(str::to_owned), item: item.map(str::to_owned),
            since_ms: at, last_ms: at,
        });
        if at - episode.last_ms >= REFUSED_MS || (episode.topic.is_none() && topic.is_some()) {
            *episode = Refused {
                scope, topic: topic.map(str::to_owned), item: item.map(str::to_owned),
                since_ms: at, last_ms: at,
            };
        }
        episode.last_ms = at;
    }
    places.into_values().filter(|episode| now_ms - episode.last_ms < REFUSED_MS).collect()
}

#[cfg(any(unix, test))]
pub(super) fn sign_in_paused(
    run: &Value, models: &WorkerModels, instance: &str, model: Option<&str>, now_ms: u64,
) -> bool {
    let scope = SignInScope::of(models, Some(instance), model);
    refused(std::iter::once(run), models, now_ms).iter().any(|refusal| {
        Some(&refusal.scope) == scope.as_ref()
            || matches!(&refusal.scope, SignInScope::LegacyModel(id) if Some(id.as_str()) == model)
    })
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
        Self { limits, left, refused: Vec::new(), answered: BTreeSet::new(), now: 0 }
    }

    /// Reads which places refused the sign-in lately; `fitting` passes them over.
    #[cfg(unix)]
    pub(in crate::application::coordination) fn read_refused(
        &mut self,
        jobs: Option<&crate::application::automation_jobs::JobRegistry>,
        models: &WorkerModels,
        now: i64,
    ) -> std::io::Result<&[Refused]> {
        if let Some(jobs) = jobs {
            let live = jobs.live()?;
            let runs = live.iter().filter(|job| job.kind == "workflow").filter_map(|job| job.result.as_ref());
            self.refused = refused(runs, models, u64::try_from(now).unwrap_or_default());
        }
        Ok(&self.refused)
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

    /// The places whose account has room and whose sign-in was not refused lately, in their order.
    /// An account at its parallel limit or with a nearly used short window has no room. Members of
    /// the mail have no account, but may all be busy, so models alone hold the item back.
    pub(in crate::application::coordination) fn fitting(&self, route: Vec<Place>, models: &WorkerModels) -> Option<Vec<Place>> {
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
                keys(&self.limits, model).all(room) && !self.refused.iter().any(|refusal| refusal.holds(models, place))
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
            "p/b":{"accounts":{"shared":{}}},"p/side/a":{"accounts":{"second":{}}},
            "q/c":{"accounts":{"second":{}}}}),
        );
        for ask in current(std::iter::once(&run)).into_values() {
            slots.charge(ask.model);
        }
        for (route, wanted) in [
            (vec!["p/a", "p/b"], None),
            (vec!["p/a", "q/c"], Some(vec!["q/c"])),
            (vec!["q/c", "p/a", "unknown"], Some(vec!["q/c", "unknown"])),
            (vec!["p/side/a"], Some(vec!["p/side/a"])),
            (vec!["unknown"], Some(vec!["unknown"])),
            (vec!["@dot"], Some(vec!["@dot"])),
            (vec!["@dot", "p/a"], None),
            (vec!["@dot", "p/a", "q/c"], Some(vec!["@dot", "q/c"])),
        ] {
            assert_eq!(slots.fitting(places(&route), &WorkerModels::default()), wanted.map(|w| places(&w)), "{route:?}");
        }
        slots.take(&places(&["@dot", "q/c"]));
        assert_eq!(slots.fitting(places(&["@dot", "q/c"]), &WorkerModels::default()), None);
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
        let found = refused(std::iter::once(&run), &WorkerModels::default(), now);
        assert_eq!(found, vec![Refused {
            scope: SignInScope::Instance("fixture".into()), topic: Some("t".into()),
            item: Some("first".into()), since_ms: 2_000, last_ms: 5_000,
        }]);
        let slots = Slots { refused: found, ..Slots::default() };
        for (route, wanted) in [
            (vec!["p/a", "p/b"], None),
            (vec!["p/a"], None),
            (vec!["@dot", "p/a"], None),
            (vec!["p/c", "p/d"], None),
        ] {
            assert_eq!(slots.fitting(places(&route), &WorkerModels::default()), wanted.map(|w| places(&w)), "{route:?}");
        }
        let other = Place { instance: "elsewhere".into(), model: Some("p/a".into()), members: vec![] };
        assert_eq!(slots.fitting(vec![other.clone()], &WorkerModels::default()), Some(vec![other]));
        assert!(refused(std::iter::once(&run), &WorkerModels::default(), 2_000 + REFUSED_MS + 5_000).is_empty());
    }

    #[test]
    fn worker_start_401_pauses_the_instance_until_an_authenticated_answer_or_timeout() {
        let auth = r#"Error: {"kind":"auth","message":"sign-in refused: 401"}"#;
        let mut run = json!({"dispatch": {
            "refused": {"instance":"fixture","model":"p/a","last_error":auth,
                        "failed_at":200,"hand_out_item":["t","first"]},
            "other_failure": {"instance":"fixture","model":"p/b","dispatched_at":240,
                              "failed_at":250,"last_error":"quota"},
            "old_answer": {"instance":"fixture","model":"p/b","dispatched_at":100}
        }, "journal": {
            "old_answer":{"ok":true,"value":"done"},
            "other_failure":{"ok":false,"error":"quota"}
        }});
        let models = WorkerModels::default();
        let paused = |run: &Value, now| Slots { refused: refused(std::iter::once(run), &models, now), ..Slots::default() };
        let alternate = Place { instance: "alternate".into(), model: Some("p/a".into()), members: vec![] };
        let mut route = places(&["p/a", "p/b"]);
        route.push(alternate.clone());
        assert_eq!(paused(&run, 300).fitting(route.clone(), &models), Some(vec![alternate]));
        assert_eq!(paused(&run, 300).fitting(places(&["p/b"]), &models), None);
        assert_eq!(paused(&run, 200 + REFUSED_MS).fitting(route.clone(), &models), Some(route.clone()));

        run["dispatch"]["recovered"] = json!({"instance":"fixture","model":"p/b","dispatched_at":260});
        run["journal"]["recovered"] = json!({"ok":true,"value":"done"});
        assert_eq!(paused(&run, 300).fitting(route.clone(), &models), Some(route));
    }

    #[test]
    fn only_places_that_share_the_declared_account_are_paused() {
        let models = WorkerModels {
            account_places: BTreeMap::from([
                ("provider/work".into(), vec!["first/work".into(), "second/work".into()]),
                ("provider/other".into(), vec!["first/other".into()]),
            ]),
            ..WorkerModels::default()
        };
        let row = |model: &str, at: u64| json!({"instance":"first","model":model,
            "failure_kind":"sign_in","failed_at":at,"hand_out_item":["project","item"]});
        let run = json!({"dispatch": {
            "first":row("work/one", 200), "repeated":row("work/two", 250),
        }});
        let fault = refused(std::iter::once(&run), &models, 300);
        assert_eq!(fault.len(), 1);
        assert_eq!(fault[0].scope, SignInScope::Account("provider/work".into()));
        assert_eq!(fault[0].since_ms, 200);
        assert!(sign_in_paused(&run, &models, "second", Some("work/three"), 300));
        assert!(!sign_in_paused(&run, &models, "first", Some("other/three"), 300));
        assert!(!sign_in_paused(&run, &models, "second", Some("work/three"), 250 + REFUSED_MS));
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
            assert_eq!(slots.fitting(places(&route), &WorkerModels::default()), wanted.map(|w| places(&w)), "{name}");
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
