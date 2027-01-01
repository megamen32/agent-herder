use super::{Place, Task, WorkerModels};
#[cfg(any(unix, test))]
use crate::application::automation_jobs::{JobRecord, JobState};
use crate::workflows::JournalValue;
use super::pace::Pace;
use crate::application::coordination::quota_targets::Targets;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[path = "accounts_signin.rs"]
mod signin;
pub(super) use signin::Scope;

#[derive(Default)]
pub(in crate::application::coordination) struct Slots {
    limits: Value,
    left: BTreeMap<String, usize>,
    refused: Vec<Refused>,
    credential_models: Option<WorkerModels>,
    /// None: the number of items per project decides, not the mark.
    pace: Option<Pace>,
    /// Topic and key of the items whose worker has answered: only the checks of the PR are awaited.
    answered: BTreeSet<(String, String)>,
    /// Unix seconds of the decision.
    now: i64,
    /// Items the members of the mail still take. They cost no account and no number.
    member_room: usize,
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
/// How long an account that takes no more requests a minute gets no further item.
const RATE_MS: u64 = 300_000;

/// A place whose provider refused the sign-in within the last hour, or takes no more requests
/// for the moment: the first refusal, its item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::application::coordination) struct Refused {
    pub instance: Option<String>,
    pub model: String,
    pub topic: Option<String>,
    pub item: Option<String>,
    pub since_ms: u64,
    /// Too many requests at once (429): the whole account, soon over and nobody's to repair.
    pub rate: bool,
    pub(super) auth_scope: Option<Scope>,
}

impl Refused {
    fn holds(&self, place: &Place, limits: &Value, models: Option<&WorkerModels>) -> bool {
        if !self.rate {
            return place.members.is_empty() && self.auth_scope.as_ref().is_some_and(|scope| {
                scope.holds(models, &place.instance, place.model.as_deref())
            });
        }
        if self.rate && keys(limits, place.model.as_deref()).any(|id| keys(limits, Some(&self.model)).any(|full| full == id)) {
            return true;
        }
        place.model.as_deref() == Some(self.model.as_str())
            && self.instance.as_deref().is_none_or(|instance| instance == place.instance)
    }

    /// How the owner names the place: its instance and model.
    pub fn place(&self) -> String {
        self.auth_scope.as_ref().map(|scope| scope.name().to_owned()).unwrap_or_else(|| self.instance.as_ref().map_or_else(|| self.model.clone(), |instance| format!("{instance}/{}", self.model)))
    }
}

/// Pure: whether the provider took no more requests a minute, with quota left.
fn rate_refused(error: &str) -> bool {
    use workflows_core::provider_error::{AskError, classify, has_status};
    has_status(error, "429") && classify(error) == AskError::Transient
}

/// Keep the existing request-rate pause separate: a 429 rate event does not
/// clear a credential refusal, and no new login policy changes its duration.
pub(in crate::application::coordination) fn refused<'a>(
    runs: impl Iterator<Item = &'a Value>, models: &WorkerModels, now_ms: u64,
) -> Vec<Refused> {
    let mut auth = Vec::new();
    let mut rate = Vec::new();
    for run in runs {
        signin::collect(&mut auth, run, models);
        for row in run["dispatch"].as_object().into_iter().flat_map(|rows| rows.values()) {
            let (Some(model), Some(error), Some(at)) = (row["model"].as_str(), row["last_error"].as_str(), row["failed_at"].as_u64()) else { continue };
            if !rate_refused(error) { continue; }
            let instance = row["instance"].as_str().filter(|s| !s.is_empty());
            rate.push((at, instance, model, Refused {
                instance: instance.map(str::to_owned), model: model.to_owned(),
                topic: row["hand_out_item"][0].as_str().map(str::to_owned),
                item: row["hand_out_item"][1].as_str().map(str::to_owned),
                since_ms: at, rate: true, auth_scope: None,
            }));
        }
    }
    rate.sort_by_key(|event| event.0);
    let mut latest = BTreeMap::new();
    for (at, instance, model, refusal) in rate {
        let episode = latest.entry((instance, model)).or_insert((refusal, at));
        episode.1 = at;
    }
    let mut result = signin::fold(auth, now_ms);
    result.extend(latest.into_values().filter(|(_, last)| now_ms.saturating_sub(*last) < RATE_MS).map(|(first, _)| first));
    result
}

#[cfg(any(unix, test))]
pub(crate) fn has_sign_in_fault(run: &Value) -> bool {
    run["dispatch"]
        .as_object()
        .into_iter()
        .flat_map(|rows| rows.values())
        .any(signin::fault)
}

/// Recheck the next step of a hand-out route before making a new session.
#[cfg(any(unix, test))]
pub(crate) fn sign_in_paused(
    run: &Value,
    models: &WorkerModels,
    instance: &str,
    model: Option<&str>,
    now_ms: u64,
) -> bool {
    let mut events = Vec::new();
    signin::collect(&mut events, run, models);
    signin::fold(events, now_ms).iter().any(|refusal| {
        refusal
            .auth_scope
            .as_ref()
            .is_some_and(|scope| scope.holds(Some(models), instance, model))
    })
}

/// Read engine evidence, not the arbitrary result returned by a completed workflow.
#[cfg(any(unix, test))]
fn refusal_snapshot(job: &JobRecord) -> Option<&Value> {
    if job.kind != "workflow" {
        return None;
    }
    let terminal_snapshot = || {
        job.metadata
            .as_ref()
            .filter(|saved| saved["dispatch"].is_object() && saved["journal"].is_object())
    };
    match job.state {
        JobState::Completed => terminal_snapshot(),
        _ if job.state.terminal() => terminal_snapshot().or(job.result.as_ref()),
        _ => job.result.as_ref(),
    }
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
    #[cfg(test)]
    fn new(models: &WorkerModels, limits: Value, now: i64) -> Self {
        Self::with_targets(models, limits, now, &Targets::default())
    }

    fn with_targets(models: &WorkerModels, limits: Value, now: i64, targets: &Targets) -> Self {
        let left = models
            .account_parallel
            .iter()
            .map(|(id, n)| (id.clone(), n.get()))
            .collect();
        let paced = Pace::with_targets(models, &limits, now, targets);
        let pace = (models.by_mark || paced.has_targets()).then_some(paced);
        Self { limits, left, refused: Vec::new(), credential_models: None, pace, answered: BTreeSet::new(), now, member_room: 0 }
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
            let runs = live.iter().filter_map(|job| refusal_snapshot(job));
            self.refused = refused(runs, models, u64::try_from(now).unwrap_or_default());
            self.credential_models = self.refused.iter().any(|r| r.auth_scope.is_some()).then(|| models.clone());
        }
        Ok(&self.refused)
    }

    pub(in crate::application::coordination) fn free_members(&mut self, room: usize) {
        self.member_room = room;
    }

    pub(super) fn members_free(&self) -> bool {
        self.member_room > 0
    }

    /// Whether this start goes to a member of the mail that has room for it.
    pub(super) fn by_member(&self, route: &[Place]) -> bool {
        self.member_room > 0 && route.first().is_some_and(|place| !place.members.is_empty())
    }

    /// Whether an item in work only waits for the merge of its PR and so takes no place.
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
        targets: &Targets,
        store: &super::super::channel_store::ChannelStore,
        jobs: Option<&crate::application::automation_jobs::JobRegistry>,
        now: i64,
    ) -> std::io::Result<Self> {
        let mut slots = Self::with_targets(models, limits, now / 1000, targets);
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
        if slots.left.is_empty() && slots.pace.is_none() {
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

    /// The places an item may begin at: those behind the mark of the time. With none the item
    /// waits, it never goes on to a place past its mark. An urgent item needs no mark.
    pub(in crate::application::coordination) fn fitting(&self, route: Vec<Place>, urgent: bool) -> Option<Vec<Place>> {
        let open = self.open(route)?;
        let Some(pace) = self.pace.as_ref().filter(|_| !urgent) else { return Some(open) };
        let only = |keep: &dyn Fn(&str) -> bool| -> Vec<Place> {
            open.iter().filter(|place| !place.members.is_empty() || keep(place.model.as_deref().unwrap_or(&place.instance))).cloned().collect()
        };
        let modelled = |route: &[Place]| route.iter().any(|place| place.members.is_empty());
        let behind = only(&|model| pace.begins(model, keys(&self.limits, Some(model))));
        if modelled(&behind) || !modelled(&open) { return Some(behind); }
        self.by_member(&behind).then_some(behind)
    }

    /// The places whose account has room and refused neither the sign-in nor a request too many
    /// lately, in their order.
    /// An account at its parallel limit or with a nearly used short window has no room. Members of
    /// the mail have no account, but may all be busy, so models alone hold the item back.
    fn open(&self, route: Vec<Place>) -> Option<Vec<Place>> {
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
                self.limits[model.unwrap_or_default()]["accountUnavailable"].is_null()
                    && keys(&self.limits, model).all(room)
                    && !self.refused.iter().any(|refusal| refusal.holds(place, &self.limits, self.credential_models.as_ref()))
            })
            .collect();
        (!left.is_empty() && (modelled(&left) || !had || self.by_member(&left))).then_some(left)
    }

    /// A start takes a slot of the first model it can reach, also behind members of the mail.
    pub(super) fn take(&mut self, route: &[Place]) {
        if self.by_member(route) { self.member_room -= 1; return; }
        let first = route.iter().find(|place| place.members.is_empty());
        self.charge(first.map(|place| place.model.as_deref().unwrap_or(&place.instance)));
    }

    fn charge(&mut self, model: Option<&str>) {
        if let (Some(pace), Some(model)) = (&mut self.pace, model) {
            pace.charge(model, keys(&self.limits, Some(model)));
        }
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
            serde_json::from_value(json!({"byMark":false,"accountParallel":{"shared":1,"second":1}})).unwrap();
        let mut slots = Slots::new(
            &models,
            json!({"p/a":{"accounts":{"shared":{}}},
            "p/b":{"accounts":{"shared":{}}},"p/side/a":{"accounts":{"second":{}}},
            "q/c":{"accounts":{"second":{}}}}),
            0,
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
            assert_eq!(slots.fitting(places(&route), false), wanted.map(|w| places(&w)), "{route:?}");
        }
        slots.take(&places(&["@dot", "q/c"]));
        assert_eq!(slots.fitting(places(&["@dot", "q/c"]), false), None);
    }

    #[test]
    fn dedicated_accounts_use_separate_slots_and_skip_a_denied_login() {
        let models = serde_json::from_value(json!({"accountParallel":{"one":1,"two":1}})).unwrap();
        let mut slots = Slots::new(&models, json!({
            "dedicated/old/g":{"accountUnavailable":"auth","accounts":{"old":{}}},
            "dedicated/one/g":{"accounts":{"one":{}}},
            "dedicated/two/g":{"accounts":{"two":{}}},
        }), 0);
        let route = || places(&["dedicated/old/g", "dedicated/one/g", "dedicated/two/g"]);
        let first = slots.fitting(route(), false).unwrap();
        assert_eq!(first, places(&["dedicated/one/g", "dedicated/two/g"]));
        slots.take(&first);
        assert_eq!(slots.fitting(route(), false), Some(places(&["dedicated/two/g"])));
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
            instance: Some("fixture".into()), model: "p/a".into(), topic: Some("t".into()),
            item: Some("first".into()), since_ms: 2_000, rate: false, auth_scope: Some(Scope::Instance("fixture".into())),
        }]);
        assert_eq!(found[0].place(), "fixture");
        let slots = Slots { refused: found, ..Slots::default() };
        for (route, wanted) in [
            (vec!["p/a", "p/b"], None::<Vec<&str>>),
            (vec!["p/a"], None),
            (vec!["@dot", "p/a"], None),
            (vec!["p/c", "p/d"], None),
        ] {
            assert_eq!(slots.fitting(places(&route), false), wanted.map(|w| places(&w)), "{route:?}");
        }
        let other = Place { instance: "elsewhere".into(), model: Some("p/a".into()), members: vec![] };
        assert_eq!(slots.fitting(vec![other.clone()], false), Some(vec![other]));
        assert!(refused(std::iter::once(&run), &WorkerModels::default(), 2_000 + REFUSED_MS + 5_000).is_empty());
    }

    #[test]
    fn an_account_with_too_many_requests_is_passed_over_for_five_minutes() {
        let full = r#"OpenCode turn reported an error: {"cause":"other","httpStatus":429,"message":"route_rate_limit_exceeded"}"#;
        let limits = json!({"p/a":{"accounts":{"side":{}}},"p/b":{"accounts":{"side":{}}},"p/main/a":{"accounts":{"main":{}}}});
        let route = || places(&["p/a", "p/b", "p/main/a"]);
        for (error, age, wanted) in [
            (full, 60_000, vec!["p/main/a"]),
            (full, RATE_MS, vec!["p/a", "p/b", "p/main/a"]),
            ("quota exhausted 429", 60_000, vec!["p/a", "p/b", "p/main/a"]),
            ("network timeout", 60_000, vec!["p/a", "p/b", "p/main/a"]),
        ] {
            let now = 10 * RATE_MS;
            let run = json!({"dispatch":{"one":{"model":"p/a","instance":"fixture","last_error":error,"failed_at":now - age}}});
            let slots = Slots { refused: refused(std::iter::once(&run), &WorkerModels::default(), now), limits: limits.clone(), ..Slots::default() };
            assert_eq!(slots.fitting(route(), false), Some(places(&wanted)), "{error} {age}");
        }
        // Without known accounts only the place itself is passed over.
        let run = json!({"dispatch":{"one":{"model":"p/a","last_error":full,"failed_at":9}}});
        let slots = Slots { refused: refused(std::iter::once(&run), &WorkerModels::default(), 10), ..Slots::default() };
        assert_eq!(slots.fitting(route(), false), Some(places(&["p/b", "p/main/a"])));
    }

    #[test]
    fn a_start_goes_to_the_account_behind_the_mark_and_past_it_the_item_waits() {
        use crate::domain::limit_period::WEEK_SECONDS;
        // Half of the week has passed; an item takes 4 percent.
        let model = |account: &str, used: f64| json!({"weekLeft": 100. - used, "weekSize": 1., "weekReset": WEEK_SECONDS / 2,
            "itemPercent": 4., "accounts": {account: {}}});
        let begun = |a: f64, b: f64, urgent: bool| {
            let mut slots = Slots::new(&WorkerModels::default(), json!({"p/a": model("x", a), "q/b": model("y", b)}), 0);
            let mut first = Vec::new();
            while let Some(route) = slots.fitting(places(&["p/a", "q/b"]), urgent).filter(|_| first.len() < 5) {
                slots.take(&route);
                first.push(route[0].model.clone().unwrap());
            }
            first
        };
        for (a, b, urgent, wanted) in [
            (45., 60., false, vec!["p/a", "p/a"]),
            (60., 45., false, vec!["q/b", "q/b"]),
            (60., 60., false, vec![]),
            (60., 60., true, vec!["p/a"; 5]),
        ] {
            assert_eq!(begun(a, b, urgent), wanted, "{a} {b} {urgent}");
        }
    }

    #[test]
    fn a_target_holds_ordinary_items_without_holding_forced_items() {
        use crate::application::coordination::quota_targets::Change;
        let model = "opencodex/luna";
        let weeks = json!([{"provider":"codex","backendId":"maha","usedPercent":70,"resetAt":345600}]);
        let targets = Targets::default().edited(Change::Set {
            provider: "codex".into(), account: Some("maha".into()),
            date: "1970-01-03T00:00:00Z".into(), left: 35.,
        }, &weeks, 0).unwrap();
        let limits = json!({model: {"weekLeft":30,"weekSize":1,"weekReset":345600,
            "accounts":{"maha":{"weekLeft":30,"weekReset":345600}}}});
        let slots = Slots::with_targets(&WorkerModels::default(), limits, 86400, &targets);
        assert!(slots.fitting(places(&[model]), false).is_none());
        assert_eq!(slots.fitting(places(&[model]), true), Some(places(&[model])));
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
    fn only_the_latest_dispatch_of_a_place_counts() {
        let auth = r#"OpenCode turn reported an error: {"cause":"auth","httpStatus":401}"#;
        let refusal = |at: u64, item: &str| json!({"model":"p/a","instance":"oc","last_error":auth,"failed_at":at,"hand_out_item":["t",item]});
        let answered = |at: u64| json!({"model":"p/a","instance":"oc","dispatched_at":at - 10,"last_activity_at":at,"hand_out_item":["t","ok"]});
        let other_error = |at: u64| json!({"model":"p/a","instance":"oc","last_error":"invalid_request 400","failed_at":at});
        let elsewhere = |at: u64| json!({"model":"p/a","instance":"other","dispatched_at":at,"last_activity_at":at});
        let first = |at: u64, item: &str| Some((at, item.to_owned()));
        // (dispatches of the place, now, the refusal still standing: its first time and item)
        for (rows, now, wanted) in [
            (vec![refusal(1_000, "a")], 2_000, first(1_000, "a")),
            (vec![refusal(1_000, "a"), answered(1_500)], 2_000, None),
            (vec![answered(500), refusal(1_000, "a")], 2_000, first(1_000, "a")),
            (vec![refusal(1_000, "a"), answered(1_500), refusal(1_800, "b")], 2_000, first(1_800, "b")),
            (vec![refusal(1_000, "a"), refusal(1_800, "b")], 2_000, first(1_000, "a")),
            (vec![refusal(1_000, "a"), other_error(1_500)], 2_000, first(1_000, "a")),
            (vec![refusal(1_000, "a"), elsewhere(1_500)], 2_000, first(1_000, "a")),
            (vec![refusal(1_000, "a"), refusal(1_800, "b")], 1_000 + REFUSED_MS + 1, first(1_000, "a")),
            (vec![refusal(1_000, "a"), refusal(1_800, "b")], 1_800 + REFUSED_MS, None),
        ] {
            let dispatch: serde_json::Map<String, Value> = rows.iter().enumerate().map(|(n, row)| (n.to_string(), row.clone())).collect();
            let journal: serde_json::Map<String, Value> = rows.iter().enumerate()
                .filter(|(_, row)| row["hand_out_item"][1] == "ok").map(|(n, _)| (n.to_string(), json!({"ok":true,"value":"done"}))).collect();
            let run = json!({ "dispatch": dispatch, "journal": journal });
            let found: Vec<_> = refused(std::iter::once(&run), &WorkerModels::default(), now)
                .into_iter()
                .filter(|refusal| refusal.instance.as_deref() == Some("oc"))
                .map(|refusal| (refusal.since_ms, refusal.item.unwrap_or_default()))
                .collect();
            assert_eq!(found, wanted.into_iter().collect::<Vec<_>>(), "{rows:?} at {now}");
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
            assert_eq!(slots.fitting(places(&route), false), wanted.map(|w| places(&w)), "{name}");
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

#[cfg(test)]
mod auth_lifecycle_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_a_confirmed_new_answer_ends_the_auth_pause() {
        let auth = r#"Error: {"kind":"auth","message":"sign-in refused: 401"}"#;
        let mut run = json!({"dispatch":{
            "fault":{"instance":"fixture","model":"p/a","last_error":auth,"failed_at":200,"hand_out_item":["t","first"]},
            "old":{"instance":"fixture","model":"p/b","dispatched_at":100,"last_activity_at":250},
            "unanswered":{"instance":"fixture","model":"p/b","dispatched_at":230,"last_activity_at":240},
            "other_error":{"instance":"fixture","model":"p/b","dispatched_at":260,"last_error":"quota","failed_at":270}
        },"journal":{"old":{"ok":true,"value":"done"},"other_error":{"ok":false,"error":"quota"}}});
        assert_eq!(refused(std::iter::once(&run), &WorkerModels::default(), 300).len(), 1);
        assert!(refused(std::iter::once(&run), &WorkerModels::default(), 200 + REFUSED_MS).is_empty());
        run["journal"]["unanswered"] = json!({"ok":true,"value":"done"});
        assert!(refused(std::iter::once(&run), &WorkerModels::default(), 300).is_empty());
    }

    #[test]
    fn a_completed_workflow_reopens_credentials_only_from_its_engine_journal() {
        let failed = json!({"dispatch":{
            "fault":{"instance":"worker","model":"p/a","failure_kind":"sign_in","failed_at":200}
        }});
        let mut job = JobRecord {
            id: "fixture".into(),
            kind: "workflow".into(),
            request_key: "fixture".into(),
            state: JobState::Completed,
            created_at_ms: 100,
            updated_at_ms: 300,
            owner_session_id: None,
            progress: 100,
            status_message: None,
            result: None,
            metadata: None,
            error: None,
        };
        let pauses = |job: &JobRecord| {
            let runs = std::iter::once(&failed).chain(refusal_snapshot(job));
            !refused(runs, &WorkerModels::default(), 300).is_empty()
        };
        for (dispatched_at, answer, expected_pause) in [
            (100, json!({"ok":true,"value":"old answer"}), true),
            (220, json!({"ok":false,"error":"still refused"}), true),
            (220, json!({"ok":true,"value":"recovered"}), false),
        ] {
            let snapshot = json!({"dispatch":{
                "ask":{"instance":"worker","model":"p/b","dispatched_at":dispatched_at}
            },"journal":{"ask":answer}});
            job.result = Some(snapshot.clone());
            job.metadata = None;
            assert!(pauses(&job), "guest output is not recovery evidence");
            job.result = Some(json!("workflow output"));
            job.metadata = Some(snapshot);
            assert_eq!(pauses(&job), expected_pause);
        }
    }
}

#[cfg(test)]
mod credential_scope_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn route_pause_uses_supplied_credential_settings() {
        let models: WorkerModels = serde_json::from_value(json!({"accountPlaces":{
            "provider/one":["fixture/p","alternate/q"]
        }})).unwrap();
        let mut run = json!({"dispatch":{
            "skip":{"instance":"fixture","model":"p/a","failure_kind":"sign_in_paused","failed_at":100}
        }});
        assert!(!has_sign_in_fault(&run));
        run["dispatch"]["fault"] = json!({
            "instance":"fixture","model":"p/a","failure_kind":"sign_in","failed_at":200
        });
        assert!(has_sign_in_fault(&run));
        for (settings, instance, model, now, paused) in [
            (&models, "alternate", "q/a", 300, true),
            (&models, "alternate", "q/a", 200 + REFUSED_MS, false),
            (&models, "alternate", "r/a", 300, false),
            (&WorkerModels::default(), "alternate", "q/a", 300, false),
        ] {
            assert_eq!(sign_in_paused(&run, settings, instance, Some(model), now), paused);
        }
    }

    #[test]
    fn one_account_pause_covers_its_other_places_but_not_another_credential() {
        let models: WorkerModels = serde_json::from_value(json!({"accountPlaces":{
            "provider/one":["fixture/p","alternate/q"],"provider/two":["fixture/r"]
        }})).unwrap();
        let mut run = json!({"dispatch":{
            "fault":{"instance":"fixture","model":"p/a","failure_kind":"sign_in","failed_at":200,"hand_out_item":["t","first"]},
            "second":{"instance":"alternate","model":"q/b","failure_kind":"sign_in","failed_at":210,"hand_out_item":["t","later"]},
            "other":{"instance":"fixture","model":"r/c","dispatched_at":230},
            "skip":{"instance":"alternate","model":"q/a","failure_kind":"sign_in_paused","failed_at":300}
        },"journal":{"other":{"ok":true,"value":"done"}}});
        let found = refused(std::iter::once(&run), &models, 400);
        assert_eq!(found.len(), 1);
        assert_eq!((found[0].place(),found[0].since_ms),("provider/one".into(),200));
        let slots = Slots { refused: found, credential_models:Some(models.clone()), ..Slots::default() };
        let route = vec![
            Place{instance:"fixture".into(),model:Some("p/b".into()),members:vec![]},
            Place{instance:"alternate".into(),model:Some("q/a".into()),members:vec![]},
            Place{instance:"fixture".into(),model:Some("r/c".into()),members:vec![]}
        ];
        assert_eq!(slots.fitting(route.clone(), false), Some(vec![route[2].clone()]));
        // A skip doesn't extend the episode, and successful use of the other account doesn't clear it.
        assert!(refused(std::iter::once(&run), &models, 210 + REFUSED_MS).is_empty());
        run["dispatch"]["fresh"] = json!({"instance":"alternate","model":"q/b","dispatched_at":220});
        run["journal"]["fresh"] = json!({"ok":true,"value":"done"});
        assert!(refused(std::iter::once(&run), &models, 400).is_empty());
    }
}
