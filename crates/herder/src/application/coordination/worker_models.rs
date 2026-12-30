//! Which models get an item of each size: one list for all projects, and what
//! a project changes in it. People edit it while herder runs, so it is read
//! again on every use. The names are for whoever hands out the work; nothing
//! here refuses an item.

use super::channel::{Size, topic_for_workspace};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub mod allowed;
#[cfg(unix)]
mod newer;
#[cfg(unix)]
pub mod strength;

type Lists = BTreeMap<Size, Vec<Level>>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Level {
    One(String),
    Together(Vec<String>),
}

impl Level {
    fn names(self) -> Vec<String> {
        match self {
            Self::One(name) => vec![name],
            Self::Together(group) => group,
        }
    }
}

/// The first model of a list is asked first.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerModels {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub planner: Option<bool>,
    #[serde(default)]
    pub accounts: BTreeMap<String, BTreeMap<String, String>>,
    /// The places of each account, written `service/name`: an instance, or an
    /// instance and the start of a model id, or a member of the mail.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty", rename = "accountPlaces")]
    pub account_places: BTreeMap<String, Vec<String>>,
    /// Inactive workflow-created chats to archive after this many minutes; zero disables it.
    #[serde(default, skip_serializing_if = "is_zero", rename = "archiveAfterMinutes")]
    pub archive_after_minutes: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub off: Vec<String>,
    #[serde(default = "default_parallel", skip_serializing_if = "is_default_parallel")]
    pub parallel: usize,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty", rename = "accountParallel")]
    pub account_parallel: BTreeMap<String, std::num::NonZeroUsize>,
    #[serde(default)]
    pub sizes: Lists,
    #[serde(default)]
    pub projects: BTreeMap<String, Project>,
    /// Where each name of the lists runs. A name without a place is only
    /// advice: herder cannot start it.
    #[serde(default)]
    pub places: BTreeMap<String, Place>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty", rename = "accountPlans")]
    pub account_plans: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty", rename = "planSizes")]
    pub plan_sizes: BTreeMap<String, BTreeMap<String, serde_json::Number>>,
    /// What the owner says about a name without a place, shown on its row.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub notes: BTreeMap<String, String>,
    /// Free models that classify an item before it is handed out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub router: Option<Router>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Router {
    #[serde(default)]
    pub models: Vec<RouterModel>,
    #[serde(default)]
    pub kinds: BTreeMap<String, RouterKind>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RouterModel {
    Name(String),
    Place(Place),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouterKind {
    #[serde(default)]
    pub about: String,
    #[serde(default)]
    pub without: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Place {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub instance: String,
    /// A model id of that instance; without it the instance picks its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Members of the mail that take work by letter, instead of an instance;
    /// the first free one gets the item (`hand_out_member`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub members: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Project {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub planner: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(rename = "handOut", skip_serializing_if = "is_enabled")]
    pub hand_out: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parallel: Option<usize>,
    /// Lists that replace the common ones.
    #[serde(default)]
    pub sizes: Lists,
    /// Parts of model names this project does not use, e.g. `GPT`.
    #[serde(default)]
    pub without: Vec<String>,
    /// The only accounts of their services this project may use, in every
    /// harness (`allowed`). Empty: any.
    #[serde(rename = "onlyAccounts", skip_serializing_if = "Vec::is_empty")]
    pub only_accounts: Vec<String>,
    /// Other folders and repositories that belong to it, by name: `onlyAccounts`
    /// holds there as well.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<String>,
    /// The folder its workers start in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
}

impl Default for Project {
    fn default() -> Self {
        Self { planner: None, account: None, hand_out: true, parallel: None, sizes: Lists::default(), without: vec![], only_accounts: vec![], parts: vec![], folder: None }
    }
}

fn is_enabled(value: &bool) -> bool { *value }
fn is_zero(value: &u64) -> bool { *value == 0 }

fn default_parallel() -> usize {
    5
}

fn is_default_parallel(value: &usize) -> bool {
    *value == default_parallel()
}

/// The owner's lists of 28.12.2026: Luna has more limits than MiniMax and GLM.
impl Default for WorkerModels {
    fn default() -> Self {
        let list = |names: &[&str]| names.iter().map(|name| Level::One(name.to_string())).collect();
        let sizes = [
            (Size::S, list(&["ChatGPT Dot", "ChatGPT Instant", "GPT Luna", "MiniMax M3.1 Flash", "Claude Haiku", "GLM 5.3 Flash"])),
            (Size::M, list(&["ChatGPT Dot", "ChatGPT Instant", "GPT Astra", "GPT Luna", "GLM 5.4", "Claude Sonnet", "GPT Terra"])),
            (Size::L, list(&["GPT Astra", "MiniMax M4", "Claude Sonnet"])),
        ];
        Self { planner: None, accounts: BTreeMap::new(), account_places: BTreeMap::new(), account_parallel: BTreeMap::new(), archive_after_minutes: 0, off: Vec::new(), parallel: default_parallel(), sizes: sizes.into(), projects: BTreeMap::new(), places: BTreeMap::new(), account_plans: BTreeMap::new(), plan_sizes: BTreeMap::new(), notes: BTreeMap::new(), router: None }
    }
}

fn one_line(name: &str) -> String {
    name.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn filled(text: Option<String>) -> Option<String> {
    text.map(|text| text.trim().to_owned()).filter(|text| !text.is_empty())
}

const NOTE: usize = 200;

fn notes(notes: BTreeMap<String, String>) -> BTreeMap<String, String> {
    notes.into_iter().filter_map(|(name, text)| {
        let text = text.trim().chars().take(NOTE).collect::<String>().trim_end().to_owned();
        Some((one_line(&name), text)).filter(|(name, text)| !name.is_empty() && !text.is_empty())
    }).collect()
}

fn names(list: Vec<String>) -> Vec<String> {
    let mut kept: Vec<String> = Vec::new();
    for name in list {
        let name = one_line(&name);
        if !name.is_empty() && !kept.contains(&name) {
            kept.push(name);
        }
    }
    kept
}

fn lists(lists: Lists) -> Lists {
    let kept = lists.into_iter().map(|(size, list)| {
        let mut seen = std::collections::BTreeSet::new();
        let levels: Vec<_> = list.into_iter().filter_map(|level| {
            let mut group = names(level.names());
            group.retain(|name| seen.insert(name.clone()));
            match group.len() {
                0 => None,
                1 => group.pop().map(Level::One),
                _ => Some(Level::Together(group)),
            }
        }).collect();
        (size, levels)
    });
    kept.filter(|(_, list)| !list.is_empty()).collect()
}

/// The setting as it is kept: no blanks, no project that changes nothing, and
/// a project under the name of its topic. An empty list means the usual one.
pub fn tidy(models: WorkerModels) -> WorkerModels {
    let mut sizes = WorkerModels::default().sizes;
    sizes.extend(lists(models.sizes));
    let projects = models.projects.into_iter().filter_map(|(name, project)| {
        let project = Project { planner: project.planner, account: filled(project.account), hand_out: project.hand_out, parallel: project.parallel.map(|n| n.max(1)), sizes: lists(project.sizes), without: names(project.without), only_accounts: names(project.only_accounts), parts: names(project.parts.iter().filter_map(|part| topic_for_workspace(part)).collect()), folder: filled(project.folder) };
        (project != Project::default()).then_some((topic_for_workspace(&name)?, project))
    });
    let places = models.places.into_iter().filter_map(|(name, place)| {
        // Exactly one of the two: an instance, else members of the mail.
        let place = match filled(Some(place.instance)) {
            Some(instance) => Place { instance, model: filled(place.model), members: vec![] },
            None => Place { instance: String::new(), model: None, members: Some(names(place.members)).filter(|m| !m.is_empty())? },
        };
        Some((one_line(&name), place)).filter(|(name, _)| !name.is_empty())
    });
    let router = models.router.map(|router| Router {
        models: router.models.into_iter().map(|model| match model {
            RouterModel::Name(name) => RouterModel::Name(one_line(&name)),
            place => place,
        }).fold(Vec::new(), |mut kept, model| {
            if !matches!(&model, RouterModel::Name(name) if name.is_empty()) && !kept.contains(&model) { kept.push(model); }
            kept
        }),
        kinds: router.kinds.into_iter().filter_map(|(kind, rule)| {
            let kind = one_line(&kind);
            let about = one_line(&rule.about);
            let without = names(rule.without);
            (!kind.is_empty() && !about.is_empty()).then_some((kind, RouterKind { about, without }))
        }).collect(),
    });
    WorkerModels { planner: models.planner, accounts: models.accounts, account_places: models.account_places.into_iter().map(|(account, places)| (one_line(&account), names(places))).collect(), account_parallel: models.account_parallel, archive_after_minutes: models.archive_after_minutes, off: names(models.off), parallel: models.parallel.max(1), sizes, projects: projects.collect(), places: places.collect(), account_plans: models.account_plans, plan_sizes: models.plan_sizes, notes: notes(models.notes), router }
}

/// Whether a place runs on a GPT account: one that a `gpt/...` account names, also
/// under the provider a project's own account gets (`account_model`), or members
/// of the mail (ChatGPT Dots) that no account names.
pub fn gpt(models: &WorkerModels, place: &Place) -> bool {
    let is_gpt = |account: Option<&str>| account.map(|account| allowed::service(account).eq_ignore_ascii_case("gpt"));
    if place.instance.is_empty() {
        return place.members.iter().any(|member| is_gpt(allowed::account(models, member, None)).unwrap_or(true));
    }
    let model = place.model.as_deref();
    let common = model.and_then(|model| common_model(&models.accounts, model));
    [model, common.as_deref().or(model)].into_iter().any(|model| is_gpt(allowed::account(models, &place.instance, model)) == Some(true))
}

/// Where herder can start an item given to these models, in their order.
pub fn route<'a>(models: &'a WorkerModels, names: &[String]) -> Vec<&'a Place> {
    names.iter().filter_map(|name| models.places.get(name)).collect()
}

fn account_model(accounts: &BTreeMap<String, BTreeMap<String, String>>, alias: Option<&str>, model: &str) -> String {
    if let Some((provider, id)) = model.split_once('/')
        && let Some(alias) = alias
        && accounts.get(alias).is_some_and(|map| map.contains_key(provider)) {
        return format!("{provider}-herder-{alias}/{id}");
    }
    model.to_owned()
}

/// The model id before `account_model` gave it the provider of an account.
fn common_model(accounts: &BTreeMap<String, BTreeMap<String, String>>, model: &str) -> Option<String> {
    let (provider, id) = model.split_once('/')?;
    let (common, alias) = provider.rsplit_once("-herder-")?;
    accounts.get(alias)?.contains_key(common).then(|| format!("{common}/{id}"))
}

pub fn variants(models: &WorkerModels) -> impl Iterator<Item=(String, String)> + '_ {
    models.places.iter().filter_map(|(name,p)| Some((name,p.model.as_deref()?))).flat_map(move |(name, model)| {
        std::iter::once((name.clone(),model.to_owned())).chain(models.accounts.keys().filter_map(move |alias| {
            let pinned = account_model(&models.accounts, Some(alias), model);
            (pinned != model).then(|| (format!("{alias}/{name}"), pinned))
        }))
    })
}

pub fn project_route(models: &WorkerModels, topic: &str, names: &[String]) -> Vec<Place> {
    let alias = models.projects.get(topic).and_then(|p| p.account.as_deref());
    route(models, names).into_iter().cloned().map(|mut place| {
        place.model = place.model.map(|m| account_model(&models.accounts, alias, &m));
        place.members.retain(|member| allowed::takes(models, topic, member, None));
        place
    }).filter(|place| match place.instance.as_str() {
        "" => !place.members.is_empty(),
        instance => allowed::takes(models, topic, instance, place.model.as_deref()),
    }).collect()
}

/// From this share of its 5-hour window used an account is kept for the owner's own chats.
const OWNERS_RESERVE: f64 = 70.;

/// Where a model stands among equals, the smaller first: used up, a 5-hour
/// window kept for the owner, unknown figures, and how far use lags behind
/// the time of the period (`behind`, the larger first). Over the mark all are
/// equal, so that the owner's order decides.
fn standing(limit: &serde_json::Value, now: i64) -> (bool, bool, bool, f64) {
    use crate::domain::limit_period::behind;
    let Some(left) = limit["remainingPercent"].as_f64() else { return (false, false, true, 0.) };
    if left <= 0. { return (true, false, false, 0.); }
    let kept = limit["sessionUsed"].as_f64().is_some_and(|used| used >= OWNERS_RESERVE)
        && limit["sessionReset"].as_i64().is_none_or(|reset| reset > now);
    let used = |left: f64, size: &serde_json::Value| 100. - left / size.as_f64().unwrap_or(1.).max(f64::MIN_POSITIVE);
    let lag = match limit["weekLeft"].as_f64() {
        Some(week) => behind(used(week, &limit["weekSize"]), limit["weekReset"].as_i64(), super::limit_board::week_period(limit), now),
        None => behind(used(left, &limit["windowSize"]), limit["resetAt"].as_i64(), limit["periodSeconds"].as_u64(), now),
    };
    (false, kept, lag.is_none(), lag.unwrap_or(0.).max(0.))
}

/// Sort only a working copy. Saving settings must retain the owner's tie order.
pub fn ranked(mut models: WorkerModels, limits: &serde_json::Value, now: i64) -> WorkerModels {
    let sort = |sizes: &mut Lists, alias: Option<&str>| {
        let standing_of = |name: &String| {
            let model = models.places.get(name).and_then(|p| p.model.as_deref());
            standing(model.map_or(&serde_json::Value::Null, |model| &limits[account_model(&models.accounts, alias, model)]), now)
        };
        for level in sizes.values_mut().flatten() {
            if let Level::Together(group) = level {
                group.sort_by(|a, b| {
                    let (a, b) = (standing_of(a), standing_of(b));
                    (a.0, a.1, a.2).cmp(&(b.0, b.1, b.2)).then(b.3.partial_cmp(&a.3).unwrap_or(std::cmp::Ordering::Equal))
                });
            }
        }
    };
    for project in models.projects.values_mut() {
        if project.account.is_some() {
            for (size, levels) in &models.sizes {
                project.sizes.entry(*size).or_insert_with(|| levels.clone());
            }
        }
        sort(&mut project.sizes, project.account.as_deref());
    }
    sort(&mut models.sizes, None);
    models
}

/// Who may do an item of this size in the project, the first choice first.
pub fn for_item(models: &WorkerModels, topic: &str, size: Size) -> Vec<String> {
    let project = models.projects.get(topic);
    let own = project.and_then(|project| project.sizes.get(&size));
    let list = own.or_else(|| models.sizes.get(&size)).cloned().unwrap_or_default();
    let without = project.map_or(&[][..], |project| &project.without);
    let banned = |name: &String| {
        let name = name.to_lowercase();
        without.iter().any(|part| name.contains(&part.to_lowercase()))
    };
    list.into_iter().flat_map(Level::names).filter(|name| !models.off.contains(name) && !banned(name)).collect()
}

/// The names left after the project and router kind rules. If a rule would leave
/// no worker at all, keep the usual route: a classification must never stop work.
pub fn for_item_kind(models: &WorkerModels, topic: &str, size: Size, kind: Option<&str>) -> Vec<String> {
    let usual = for_item(models, topic, size);
    let Some(rule) = kind.and_then(|kind| models.router.as_ref()?.kinds.get(kind)) else { return usual; };
    let filtered = usual.iter().filter(|name| {
        let lower = name.to_lowercase();
        !rule.without.iter().any(|part| lower.contains(&part.to_lowercase()))
    }).cloned().collect::<Vec<_>>();
    if filtered.is_empty() { usual } else { filtered }
}

pub fn router_route(models: &WorkerModels, topic: &str) -> Vec<Place> {
    let Some(router) = &models.router else { return vec![]; };
    router.models.iter().flat_map(|model| match model {
        RouterModel::Name(name) => project_route(models, topic, std::slice::from_ref(name)),
        RouterModel::Place(place) => vec![place.clone()],
    }).collect()
}

pub fn router_name(model: &RouterModel) -> String {
    match model {
        RouterModel::Name(name) => name.clone(),
        RouterModel::Place(place) => format!("{}/{}", place.instance, place.model.as_deref().unwrap_or_default()),
    }
}

#[cfg(unix)]
pub mod file {
    use super::{WorkerModels, newer, tidy};
    use crate::application::coordination::channel_store::ChannelStore;
    use std::{
        fs::{self, DirBuilder, OpenOptions},
        io::{self, Write},
        os::unix::fs::{DirBuilderExt, OpenOptionsExt},
        path::PathBuf,
        sync::{
            Mutex,
            atomic::{AtomicU64, Ordering},
        },
    };

    fn path(store: &ChannelStore) -> PathBuf {
        store.root().join("worker-models.json")
    }

    fn parse(bytes: &[u8]) -> serde_json::Result<(WorkerModels, newer::Kept)> {
        let (readable, kept) = newer::split(serde_json::from_slice(bytes)?);
        Ok((tidy(serde_json::from_value(readable)?), kept))
    }

    /// One journal line for each new finding, not one for every reading.
    fn tell(kept: &newer::Kept) {
        static TOLD: Mutex<String> = Mutex::new(String::new());
        let places: Vec<_> = kept.iter().map(|(path, _)| path.join(".")).collect();
        let places = places.join(", ");
        let mut told = TOLD.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if *told != places {
            if !places.is_empty() {
                eprintln!("worker-models.json: this herder cannot read {places}; the usual setting stands in, the file keeps them");
            }
            *told = places;
        }
    }

    /// The setting, and what is wrong with the file when the usual lists had
    /// to stand in for all of it. Entries of a newer herder are no such fault.
    pub fn read(store: &ChannelStore) -> (WorkerModels, Option<String>) {
        let parsed = match fs::read(path(store)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Default::default(),
            Err(error) => Err(error.to_string()),
            Ok(bytes) => parse(&bytes).map_err(|error| error.to_string()),
        };
        match parsed {
            Ok((models, kept)) => {
                tell(&kept);
                (models, None)
            }
            Err(error) => (WorkerModels::default(), Some(error)),
        }
    }

    pub fn write(store: &ChannelStore, models: WorkerModels) -> io::Result<WorkerModels> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let models = tidy(models);
        DirBuilder::new().recursive(true).mode(0o700).create(store.root())?;
        let mut value = serde_json::to_value(&models).map_err(io::Error::other)?;
        if let Some((before, kept)) = fs::read(path(store)).ok().and_then(|bytes| parse(&bytes).ok()) {
            let before = serde_json::to_value(before).map_err(io::Error::other)?;
            value = newer::put_back(&before, value, kept);
        }
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let fresh = store.root().join(format!(".worker-models-{}-{n}.tmp", std::process::id()));
        let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&fresh)?;
        let text = serde_json::to_string_pretty(&value).map_err(io::Error::other)?;
        let done = writeln!(file, "{text}").and_then(|()| fs::rename(&fresh, path(store)));
        if done.is_err() {
            let _ = fs::remove_file(&fresh);
        }
        done.map(|()| models)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn models(value: Value) -> WorkerModels {
        tidy(serde_json::from_value(value).unwrap())
    }

    #[test]
    fn inherited_ties_use_the_project_account() {
        let set = models(json!({"accounts":{"side":{"p":"other"}},"projects":{"app":{"account":"side"}},
            "places":{"A":{"instance":"oc","model":"p/m"},"B":{"instance":"oc","model":"q/m"}},"sizes":{"S":[["A","B"]]}}));
        assert_eq!(variants(&set).count(), 3);
        let limits = json!({"p/m":{"remainingPercent":90,"resetAt":10},"q/m":{"remainingPercent":50,"resetAt":10},
            "p-herder-side/m":{"remainingPercent":0,"resetAt":10}});
        let set = ranked(set, &limits, 0);
        for (topic, expected) in [("app", ["B", "A"]), ("usual", ["A", "B"])] {
            assert_eq!(for_item(&set, topic, Size::S), expected);
        }
    }

    /// A week's reading as worker_limits builds it: `gone` of the week passed,
    /// `used` of it spent, over a pool of `accounts` equal accounts.
    fn week(gone: f64, used: f64, accounts: f64) -> Value {
        const NOW: i64 = 1_800_000_000;
        let length = crate::domain::limit_period::WEEK_SECONDS;
        let left = (100. - used) * accounts;
        json!({"remainingPercent":left,"windowSize":accounts,"weekLeft":left,"weekSize":accounts,
            "weekReset":NOW + ((1. - gone) * length as f64) as i64,"weekPeriodSeconds":length})
    }

    #[test]
    fn of_equals_the_subscription_furthest_behind_the_time_goes_first() {
        const NOW: i64 = 1_800_000_000;
        let set = models(json!({"sizes":{"L":["first",["Astra","Opus","Other"],"last"]},
            "places":{"Astra":{"instance":"i","model":"gpt"},"Opus":{"instance":"i","model":"claude"},
                "Other":{"instance":"i","model":"other"}}}));
        let with = |mut limit: Value, field: &str, value: Value| { limit[field] = value; limit };
        for (case, limits, order) in [
            // 29.12: Claude 90 % of the week gone, 51 % used; GPT, a pool of two, 4 % gone, 2 % used.
            ("29.12", json!({"claude":week(0.9, 51., 1.),"gpt":week(0.04, 2., 2.)}), ["Opus","Astra","Other"]),
            ("right after Claude's reset", json!({"claude":week(0., 0., 1.),"gpt":week(0.14, 8., 1.)}), ["Astra","Opus","Other"]),
            ("Claude's 5 hours at 75 %", json!({"claude":with(week(0.9, 51., 1.), "sessionUsed", json!(75.)),
                "gpt":week(0.04, 2., 1.)}), ["Astra","Other","Opus"]),
            ("a 5-hour window already reset", json!({"claude":with(with(week(0.9, 51., 1.), "sessionUsed", json!(75.)), "sessionReset", json!(NOW)),
                "gpt":week(0.04, 2., 1.)}), ["Opus","Astra","Other"]),
            ("5 hours at 69 %", json!({"claude":with(week(0.9, 51., 1.), "sessionUsed", json!(69.)),
                "gpt":week(0.04, 2., 1.)}), ["Opus","Astra","Other"]),
            ("unknown", json!({"other":week(0.9, 0., 1.),"gpt":{"remainingPercent":90}}), ["Other","Astra","Opus"]),
            ("stale", json!({"claude":with(week(0.5, 10., 1.), "weekReset", json!(NOW - 1)),"other":week(0.1, 50., 1.)}), ["Other","Astra","Opus"]),
            ("used up", json!({"gpt":with(week(0.9, 0., 1.), "remainingPercent", json!(0.)),"claude":week(0.1, 50., 1.)}), ["Opus","Other","Astra"]),
            // Owner, 30.12: when all are over the mark, the one they put first, not the one least over.
            ("all over the mark", json!({"gpt":week(0.1, 50., 1.),"claude":week(0.5, 55., 1.),"other":week(0.5, 51., 1.)}), ["Astra","Opus","Other"]),
            ("one still under it", json!({"gpt":week(0.1, 50., 1.),"claude":week(0.5, 55., 1.),"other":week(0.5, 49., 1.)}), ["Other","Astra","Opus"]),
            // Both 10 points behind, with different speeds: the owner's order.
            ("tie", json!({"claude":week(0.5, 40., 1.),"gpt":week(0.25, 15., 1.)}), ["Astra","Opus","Other"]),
        ] {
            let ordered = ranked(set.clone(), &limits, NOW);
            assert_eq!(for_item(&ordered, "p", Size::L), ["first",order[0],order[1],order[2],"last"], "{case}");
        }
    }

    #[test]
    fn hand_out_defaults_and_disabled_names_round_trip() {
        let old = models(json!({"projects":{"p":{"folder":"/p"}}}));
        assert_eq!(old.parallel, 5);
        let saved = serde_json::to_value(old).unwrap();
        assert!(saved.get("parallel").is_none() && saved.get("off").is_none());
        assert!(saved["projects"]["p"].get("handOut").is_none());
        let set = models(json!({"parallel":0,"off":[" Dot "],"projects":{"p":{"handOut":true,"parallel":0},"disabled":{"handOut":false},
            "q":{"sizes":{"S":["Dot","Dot Plus"]}}}}));
        assert_eq!(set.parallel, 1);
        assert!(set.projects["p"].hand_out);
        assert_eq!(set.projects["p"].parallel, Some(1));
        assert!(json!(set)["projects"]["p"].get("handOut").is_none());
        assert_eq!(json!(set)["projects"]["disabled"]["handOut"], false);
        assert_eq!(for_item(&set, "q", Size::S), ["Dot Plus"]);
        assert_eq!(json!(set.projects["q"].sizes[&Size::S]), json!(["Dot", "Dot Plus"]));
    }

    #[test]
    fn defaults_keep_the_owners_model_order() {
        let defaults = WorkerModels::default();
        assert_eq!(json!(defaults.sizes[&Size::S]), json!(["ChatGPT Dot", "ChatGPT Instant", "GPT Luna", "MiniMax M3.1 Flash", "Claude Haiku", "GLM 5.3 Flash"]));
        assert_eq!(json!(defaults.sizes[&Size::M]), json!(["ChatGPT Dot", "ChatGPT Instant", "GPT Astra", "GPT Luna", "GLM 5.4", "Claude Sonnet", "GPT Terra"]));
        assert_eq!(json!(defaults.sizes[&Size::L]), json!(["GPT Astra", "MiniMax M4", "Claude Sonnet"]));
    }

    #[test]
    fn router_kinds_filter_model_names_and_fail_open_when_all_are_left_out() {
        let set = models(json!({
            "sizes": {"S": ["GPT", "GLM"]},
            "router": {"models": ["Free"], "kinds": {
                "security": {"about": "access", "without": ["GPT"]}
            }}
        }));
        assert_eq!(for_item_kind(&set, "p", Size::S, Some("security")), ["GLM"]);
        assert_eq!(for_item_kind(&set, "p", Size::S, Some("unknown")), ["GPT", "GLM"]);
        let all = models(json!({"sizes": {"S": ["GPT"]}, "router": {"kinds": {"security": {"about": "access", "without": ["GPT"]}}}}));
        assert_eq!(for_item_kind(&all, "p", Size::S, Some("security")), ["GPT"]);
    }

    #[test]
    fn router_settings_round_trip_through_tidy() {
        let set = models(json!({"router": {"models": [" Free ", "Free"], "kinds": {
            " security ": {"about": " sign in and keys ", "without": [" GPT "]}
        }}}));
        assert_eq!(json!(set.router), json!({"models": ["Free"], "kinds": {"security": {"about": "sign in and keys", "without": ["GPT"]}}}));
    }

    #[test]
    fn a_project_changes_only_what_it_names() {
        let set = models(json!({
            "sizes": {"S": ["Dot", "GPT Mini"], "L": ["GPT Astra", "Claude Sonnet"]},
            "projects": {
                "no-gpt": {"without": ["gpt"]},
                "/home/x/Own": {"sizes": {"S": ["GLM"]}},
            }
        }));
        for (topic, size, expected) in [
            ("other", Size::S, &["Dot", "GPT Mini"][..]),
            ("no-gpt", Size::S, &["Dot"]),
            ("no-gpt", Size::L, &["Claude Sonnet"]),
            ("no-gpt", Size::M, &["GLM 5.4", "Claude Sonnet"]),
            ("own", Size::S, &["GLM"]),
            ("own", Size::L, &["GPT Astra", "Claude Sonnet"]),
        ] {
            assert_eq!(for_item(&set, topic, size), expected, "{topic} {size:?}");
        }
    }

    #[test]
    fn a_route_keeps_the_order_and_leaves_out_names_without_a_place() {
        let set = models(json!({
            "sizes": {"S": ["Dot", "Advice only", "GLM"]},
            "projects": {"p": {"folder": " /srv/p "}, "q": {"folder": " "}},
            "places": {" GLM ": {"instance": "oc", "model": "zai/glm"}, "Dot": {"instance": "pro100", "model": ""}, "X": {"instance": ""}}
        }));
        let route = route(&set, &for_item(&set, "p", Size::S));
        assert_eq!(json!(route), json!([{"instance": "pro100"}, {"instance": "oc", "model": "zai/glm"}]));
        assert_eq!(set.projects["p"].folder.as_deref(), Some("/srv/p"));
        assert!(!set.projects.contains_key("q") && !set.places.contains_key("X"));
    }

    #[test]
    fn a_place_names_an_instance_or_members_of_the_mail() {
        let set = models(json!({"places": {
            "Dot": {"members": [" pro100-dot ", "maha-dot", "pro100-dot"]},
            "Both": {"instance": "oc", "model": "m", "members": ["x"]},
            "Neither": {"members": [" "]},
        }}));
        assert_eq!(json!(set.places), json!({"Dot": {"members": ["pro100-dot", "maha-dot"]}, "Both": {"instance": "oc", "model": "m"}}));
        assert_eq!(variants(&set).count(), 1, "members have no model to measure");
    }

    #[test]
    fn notes_are_trimmed_cut_and_blank_ones_dropped() {
        let long = "й".repeat(250);
        let set = models(json!({"notes":{" Advice  only ":"  by hand  ","Blank":" ","Long":long}}));
        assert_eq!(set.notes["Advice only"], "by hand");
        assert_eq!(set.notes["Long"].chars().count(), 200);
        assert!(!set.notes.contains_key("Blank"));
        assert_eq!(json!(tidy(set.clone()))["notes"], json!(set.notes));
        assert!(json!(models(json!({}))).get("notes").is_none());
    }

    #[test]
    fn blanks_mean_the_usual_lists() {
        assert_eq!(models(json!({})), WorkerModels::default());
        let set = models(json!({"sizes": {"S": [" "], "M": [" a  b ", "a b"]}, "projects": {"p": {"without": [""]}}}));
        assert_eq!(set.sizes[&Size::S], WorkerModels::default().sizes[&Size::S]);
        assert_eq!(json!(set.sizes[&Size::M]), json!(["a b"]));
        assert!(set.projects.is_empty());
    }

    #[test]
    fn a_file_of_a_newer_herder_is_read_and_kept() {
        let root = tempfile::tempdir().unwrap();
        let store = crate::application::coordination::channel_store::ChannelStore::new(root.path());
        let path = root.path().join("worker-models.json");
        let file = json!({"parallel":7,"futureTop":{"x":1},
            "projects":{"p":{"futureProject":true,"without":["GPT"]},"q":{"futureProject":1}},
            "places":{"a":{"instance":"i","futurePlace":2}},
            "sizes":{"S":["kept"],"M":[[["b"]]],"L":[{"new":"form"}]}});
        std::fs::write(&path, file.to_string()).unwrap();

        let (mut set, problem) = file::read(&store);
        assert_eq!((set.parallel, problem), (7, None));
        assert_eq!(for_item(&set, "p", Size::S), ["kept"]);
        assert_eq!(set.sizes[&Size::M], WorkerModels::default().sizes[&Size::M]);
        assert_eq!(set.places["a"].instance, "i");

        set.parallel = 8;
        set.sizes.insert(Size::L, vec![Level::One("mine".into())]);
        file::write(&store, set).unwrap();
        let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        for (at, expected) in [
            ("/parallel", json!(8)),
            ("/futureTop", json!({"x":1})),
            ("/projects/p/futureProject", json!(true)),
            ("/projects/p/without", json!(["GPT"])),
            ("/projects/q/futureProject", json!(1)),
            ("/places/a/futurePlace", json!(2)),
            ("/sizes/S", json!(["kept"])),
            ("/sizes/M", json!([[["b"]]])),
            ("/sizes/L", json!(["mine"])),
        ] {
            assert_eq!(saved.pointer(at), Some(&expected), "{at}");
        }

        std::fs::write(&path, "[1]").unwrap();
        assert!(file::read(&store).1.is_some(), "a broken file is still named");
    }
}
