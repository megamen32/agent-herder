use super::{Place, Task, WorkerModels};
use crate::workflows::JournalValue;
use super::pace::Pace;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub(in crate::application::coordination) struct Slots {
    limits: Value,
    left: BTreeMap<String, usize>,
    refused: Vec<Refused>,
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

/// Credential sharing is declared in worker-models' `accountPlaces`. With no
/// declaration the harness instance is the scope; old rows may only name a model.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::application::coordination) enum SignInScope {
    Account(String),
    Instance(String),
    LegacyModel(String),
    Rate(Option<String>, String),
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
            Self::Account(name) | Self::Instance(name) | Self::LegacyModel(name) | Self::Rate(_, name) => name,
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
    pub(super) fn is_rate(&self) -> bool {
        matches!(self.scope, SignInScope::Rate(..))
    }

    fn holds(&self, models: &WorkerModels, place: &Place, limits: &Value) -> bool {
        if !place.members.is_empty() {
            return false;
        }
        match &self.scope {
            SignInScope::Rate(instance, model) => {
                keys(limits, place.model.as_deref()).any(|id| keys(limits, Some(model)).any(|full| full == id))
                    || (place.model.as_ref() == Some(model)
                        && instance.as_deref().is_none_or(|id| id == place.instance))
            }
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
    let mut rates = BTreeMap::new();
    for run in runs {
        for (key, row) in run["dispatch"].as_object().into_iter().flatten() {
            let model = row["model"].as_str();
            let instance = row["instance"].as_str().or_else(|| row["child_instance"].as_str());
            let auth = row["failure_kind"].as_str().map_or_else(
                || row["last_error"].as_str().is_some_and(workflows_core::provider_error::sign_in_refused),
                |kind| kind == "sign_in",
            );
            if let (Some(model), Some(at), Some(error)) = (model, row["failed_at"].as_u64(), row["last_error"].as_str())
                && at <= now_ms && now_ms - at < RATE_MS
                && workflows_core::provider_error::has_status(error, "429")
                && workflows_core::provider_error::classify(error) == workflows_core::provider_error::AskError::Transient
            {
                let scope = SignInScope::Rate(instance.map(str::to_owned), model.to_owned());
                rates.entry(scope.clone()).or_insert(Refused {
                    scope, topic: None, item: None, since_ms: at, last_ms: at,
                });
            }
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
    places.into_values().filter(|episode| now_ms - episode.last_ms < REFUSED_MS).chain(rates.into_values()).collect()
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
    fn new(models: &WorkerModels, limits: Value, now: i64) -> Self {
        let left = models
            .account_parallel
            .iter()
            .map(|(id, n)| (id.clone(), n.get()))
            .collect();
        let pace = models.by_mark.then(|| Pace::new(models, &limits, now));
        Self { limits, left, refused: Vec::new(), pace, answered: BTreeSet::new(), now, member_room: 0 }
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
        store: &super::super::channel_store::ChannelStore,
        jobs: Option<&crate::application::automation_jobs::JobRegistry>,
        now: i64,
    ) -> std::io::Result<Self> {
        let mut slots = Self::new(models, limits, now / 1000);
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
    pub(in crate::application::coordination) fn fitting(&self, route: Vec<Place>, models: &WorkerModels, urgent: bool) -> Option<Vec<Place>> {
        let open = self.open(route, models)?;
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
    fn open(&self, route: Vec<Place>, models: &WorkerModels) -> Option<Vec<Place>> {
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
                    && !self.refused.iter().any(|refusal| refusal.holds(models, place, &self.limits))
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
#[path = "accounts_tests.rs"]
mod tests;
