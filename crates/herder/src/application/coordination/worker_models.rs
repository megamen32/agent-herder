//! Which models get an item of each size: one list for all projects, and what
//! a project changes in it. People edit it while herder runs, so it is read
//! again on every use. The names are for whoever hands out the work; nothing
//! here refuses an item.

use super::channel::{Size, topic_for_workspace};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub mod allowed;
#[cfg(unix)]
pub mod coding_rating;
#[cfg(unix)]
mod daily_rating;
#[cfg(unix)]
mod newer;
pub mod pick;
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
    /// Model prefix for shared providers; exact quota backend ID for dedicated providers.
    #[serde(default)]
    pub accounts: BTreeMap<String, BTreeMap<String, String>>,
    /// Optional OpenCode provider keys for an account. The outer account and
    /// inner logical provider match `accounts`; the value is the provider key
    /// in `opencode.jsonc`. Legacy accounts keep their model-id prefix in
    /// `accounts` and need no entry here.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty", rename = "accountProviders")]
    pub account_providers: BTreeMap<String, BTreeMap<String, String>>,
    /// The places of each account, written `service/name`: an instance, or an
    /// instance and the start of a model id, or a member of the mail.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty", rename = "accountPlaces")]
    pub account_places: BTreeMap<String, Vec<String>>,
    /// Inactive workflow-created chats to archive after this many minutes; zero disables it.
    #[serde(default, skip_serializing_if = "is_zero", rename = "archiveAfterMinutes")]
    pub archive_after_minutes: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub off: Vec<String>,
    /// How many items run at once follows the time mark of each account (`hand_out::pace`), and
    /// `parallel` counts only on models without a limit. False: `parallel` items in every project.
    #[serde(default = "yes", skip_serializing_if = "is_enabled", rename = "byMark")]
    pub by_mark: bool,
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
    /// Optional owner-declared capability, keyed by an exact configured place label.
    /// This is a ranking hint, never a quota or admission override.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty", rename = "modelCapabilities")]
    pub model_capabilities: BTreeMap<String, ModelCapabilities>,
    /// Working copy only: positive declarations not contradicted by observed model quota data.
    #[serde(skip)]
    pub(super) unlimited_rank: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty", rename = "accountPlans")]
    pub account_plans: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty", rename = "planSizes")]
    pub plan_sizes: BTreeMap<String, BTreeMap<String, serde_json::Number>>,
    /// What the owner says about a name without a place, shown on its row.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub notes: BTreeMap<String, String>,
    /// Owner corrections by exact model ID, never by a mutable place name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty", rename = "codingRatingOverrides")]
    pub coding_rating_overrides: BTreeMap<String, serde_json::Number>,
    /// Free models that classify an item before it is handed out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub router: Option<Router>,
    /// The order in which models and efforts are tried; without it the lists by size alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ladder: Option<Ladder>,
    /// What the models did so far, in the working copy of a start only.
    #[serde(skip)]
    pub tried: BTreeMap<(String, Size), (u32, u32)>,
    /// Where the subscription of each model id stands, in the working copy of
    /// `ranked` only.
    #[serde(skip)]
    pub standings: BTreeMap<String, pick::Standing>,
    /// Whether a letter of an agent in a project with bans to a member on a
    /// banned or unknown account or model waits for the owner's word
    /// (`mail_border`); a project may switch it off for itself.
    #[serde(default = "yes", skip_serializing_if = "is_enabled", rename = "mailAsksOwner")]
    pub mail_asks_owner: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelCapabilities {
    #[serde(default)]
    pub quota: QuotaCapability,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum QuotaCapability {
    #[default]
    Unknown,
    Limited,
    Unlimited,
}

/// See `hand_out::ladder`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ladder {
    /// True: look for the limit of every model. False: begin where the results say.
    #[serde(default)]
    pub measure: bool,
    /// Models from the simplest one, each as the names of its efforts from the lowest.
    #[serde(default)]
    pub models: Vec<Vec<String>>,
    /// Results from elsewhere, e.g. a bench: name, size, how often solved and not. They count
    /// together with our own.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub known: BTreeMap<String, BTreeMap<Size, (u32, u32)>>,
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
    /// Accounts this project never uses; one added later is allowed.
    #[serde(rename = "exceptAccounts", skip_serializing_if = "Vec::is_empty")]
    pub except_accounts: Vec<String>,
    /// Other folders and repositories that belong to it, by name: the rule of
    /// the accounts holds there as well.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<String>,
    /// The folder its workers start in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// Only `false` means anything: this project asks nothing at its mail border.
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "mailAsksOwner")]
    pub mail_asks_owner: Option<bool>,
}

impl Default for Project {
    fn default() -> Self {
        Self { planner: None, hand_out: true, parallel: None, sizes: Lists::default(), without: vec![], only_accounts: vec![], except_accounts: vec![], parts: vec![], folder: None, mail_asks_owner: None }
    }
}

fn yes() -> bool { true }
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
        Self { planner: None, accounts: BTreeMap::new(), account_providers: BTreeMap::new(), account_places: BTreeMap::new(), account_parallel: BTreeMap::new(), archive_after_minutes: 0, off: Vec::new(), by_mark: true, parallel: default_parallel(), sizes: sizes.into(), projects: BTreeMap::new(), places: BTreeMap::new(), model_capabilities: BTreeMap::new(), unlimited_rank: BTreeSet::new(), account_plans: BTreeMap::new(), plan_sizes: BTreeMap::new(), notes: BTreeMap::new(), coding_rating_overrides: BTreeMap::new(), router: None, ladder: None, tried: BTreeMap::new(), standings: BTreeMap::new(), mail_asks_owner: true }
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
        let project = Project { planner: project.planner, hand_out: project.hand_out, parallel: project.parallel.map(|n| n.max(1)), sizes: lists(project.sizes), without: names(project.without), only_accounts: names(project.only_accounts), except_accounts: names(project.except_accounts), parts: names(project.parts.iter().filter_map(|part| topic_for_workspace(part)).collect()), folder: filled(project.folder), mail_asks_owner: project.mail_asks_owner };
        (project != Project::default()).then_some((topic_for_workspace(&name)?, project))
    });
    let places: BTreeMap<_, _> = models.places.into_iter().filter_map(|(name, place)| {
        // Exactly one of the two: an instance, else members of the mail.
        let place = match filled(Some(place.instance)) {
            Some(instance) => Place { instance, model: filled(place.model), members: vec![] },
            None => Place { instance: String::new(), model: None, members: Some(names(place.members)).filter(|m| !m.is_empty())? },
        };
        Some((one_line(&name), place)).filter(|(name, _)| !name.is_empty())
    }).collect();
    let model_capabilities = models.model_capabilities.into_iter().filter_map(|(name, caps)| {
        let name = one_line(&name);
        places.contains_key(&name).then_some((name, caps))
    }).collect();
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
    let ladder = models.ladder.map(|ladder| Ladder {
        measure: ladder.measure,
        known: ladder.known,
        models: ladder.models.into_iter().map(names).filter(|efforts| !efforts.is_empty()).collect(),
    }).filter(|ladder| !ladder.models.is_empty());
    WorkerModels { planner: models.planner, accounts: models.accounts, account_providers: models.account_providers, account_places: models.account_places.into_iter().map(|(account, places)| (one_line(&account), names(places))).collect(), account_parallel: models.account_parallel, archive_after_minutes: models.archive_after_minutes, off: names(models.off), by_mark: models.by_mark, parallel: models.parallel.max(1), sizes, projects: projects.collect(), places, model_capabilities, unlimited_rank: BTreeSet::new(), account_plans: models.account_plans, plan_sizes: models.plan_sizes, notes: notes(models.notes), coding_rating_overrides: models.coding_rating_overrides, router, ladder, tried: BTreeMap::new(), standings: BTreeMap::new(), mail_asks_owner: models.mail_asks_owner }
}

/// Whether a place runs on a GPT account: one that a `gpt/...` account names,
/// or members of the mail (ChatGPT Dots) that no account names.
pub fn gpt(models: &WorkerModels, place: &Place) -> bool {
    let is_gpt = |account: Option<String>| account.map(|account| allowed::service(&account).eq_ignore_ascii_case("gpt"));
    if place.instance.is_empty() {
        return place.members.iter().any(|member| is_gpt(allowed::account(models, member, None)).unwrap_or(true));
    }
    is_gpt(allowed::account(models, &place.instance, place.model.as_deref())) == Some(true)
}

/// Where herder can start an item given to these models, in their order.
pub fn route<'a>(models: &'a WorkerModels, names: &[String]) -> Vec<&'a Place> {
    names.iter().filter_map(|name| models.places.get(name)).collect()
}

/// Every model id herder may start, under the name of its place; another
/// account of the model is `account/name`.
pub fn variants(models: &WorkerModels) -> impl Iterator<Item=(String, String)> + '_ {
    models.places.iter().filter_map(|(name,p)| Some((name,p.model.as_deref()?))).flat_map(move |(name, model)| {
        std::iter::once((name.clone(),model.to_owned()))
            .chain(pick::others(models, model).map(move |(alias, id)| (format!("{alias}/{name}"), id)))
    })
}

pub fn project_route(models: &WorkerModels, topic: &str, names: &[String]) -> Vec<Place> {
    route(models, names).into_iter().flat_map(|place| {
        if !place.instance.is_empty() { return pick::accounts(models, topic, place); }
        let mut place = place.clone();
        place.members.retain(|member| allowed::takes(models, topic, member, None));
        if place.members.is_empty() { vec![] } else { vec![place] }
    }).collect()
}

/// From this share of its 5-hour window used an account is kept for the owner's own chats.
const OWNERS_RESERVE: f64 = 70.;

/// How far use is behind the mark of the time, in points: of the week, else of the tightest window.
/// A held reset (`weekSpendAt`, `spendAt`) ends the period the mark runs along.
pub(super) fn lag(limit: &serde_json::Value, now: i64) -> Option<f64> {
    use crate::domain::limit_period::{behind, period};
    let used = |left: f64, size: &serde_json::Value| 100. - left / size.as_f64().unwrap_or(1.).max(f64::MIN_POSITIVE);
    match limit["weekLeft"].as_f64() {
        Some(week) => behind(
            used(week, &limit["weekSize"]),
            period(limit["weekReset"].as_i64(), super::limit_board::week_period(limit), limit["weekSpendAt"].as_i64(), now),
            now,
        ),
        None => behind(
            used(limit["remainingPercent"].as_f64()?, &limit["windowSize"]),
            period(limit["resetAt"].as_i64(), limit["periodSeconds"].as_u64(), limit["spendAt"].as_i64(), now),
            now,
        ),
    }
}

/// Where a subscription stands (`pick::Standing`) after an item that costs
/// `item` percent of a plan of size 1. Without the cost or the size: as it is now.
fn standing(limit: &serde_json::Value, item: Option<f64>, plan: Option<f64>, now: i64) -> pick::Standing {
    let thousandths = |value: f64| (value * 1000.).round() as i64;
    let size = ["weekSize", "windowSize"].iter().find_map(|field| limit[field].as_f64()).filter(|size| *size > 0.);
    let large = -thousandths(size.or(plan).unwrap_or(0.));
    let Some(left) = limit["remainingPercent"].as_f64() else { return (false, false, true, 0, large) };
    if left <= 0. { return (true, false, false, 0, large); }
    let kept = limit["sessionUsed"].as_f64().is_some_and(|used| used >= OWNERS_RESERVE)
        && limit["sessionReset"].as_i64().is_none_or(|reset| reset > now);
    let lag = lag(limit, now);
    let cost = item.zip(size).map_or(0., |(item, size)| item / size);
    (false, kept, lag.is_none(), thousandths(lag.map_or(0., |lag| cost - lag)), large)
}

/// Sort only a working copy. Saving settings must retain the owner's tie order.
/// `plan` is the size of an account's plan by its name and a model id.
pub fn ranked(mut models: WorkerModels, limits: &serde_json::Value, now: i64, plan: impl Fn(&str, &str) -> Option<f64>) -> WorkerModels {
    models.standings = models.places.values().filter_map(|place| place.model.as_deref()).flat_map(|model| {
        let ids = pick::every(&models, model);
        // One model costs the same on every account; a plan of another size only feels it differently.
        let item = ids.iter().find_map(|id| Some(limits[id]["itemPercent"].as_f64()? * limits[id]["weekSize"].as_f64()?));
        ids.into_iter().map(|id| {
            let alias = pick::named(&models, &id).or_else(|| pick::plain(&models, id.split('/').next()?));
            let at = standing(&limits[&id], item, alias.and_then(|alias| plan(alias, &id)), now);
            (id, at)
        }).collect::<Vec<_>>()
    }).collect();
    // Explicit owner declaration is required. Any reported model quota entry (including
    // unknown/finite accounts) defeats the ranking hint; no quota eligibility changes.
    models.unlimited_rank = models.model_capabilities.iter().filter_map(|(name, caps)| {
        if caps.quota != QuotaCapability::Unlimited { return None; }
        let place = models.places.get(name)?;
        if !place.members.is_empty() { return Some(name.clone()); }
        let ids = pick::every(&models, place.model.as_deref()?);
        (!ids.is_empty() && ids.iter().all(|id| limits.get(id).is_none_or(serde_json::Value::is_null)))
            .then_some(name.clone())
    }).collect();
    let sorted = |sizes: &Lists, topic: &str| {
        let mut sizes = sizes.clone();
        for level in sizes.values_mut().flatten() {
            if let Level::Together(group) = level {
                group.sort_by_cached_key(|name| pick::standing_of(&models, topic, name));
            }
        }
        sizes
    };
    let projects = models.projects.iter().map(|(topic, project)| {
        let ruled = !project.only_accounts.is_empty() || !project.except_accounts.is_empty();
        let mut sizes = if ruled { models.sizes.clone() } else { Lists::new() };
        sizes.extend(project.sizes.clone());
        (topic.clone(), Project { sizes: sorted(&sizes, topic), ..project.clone() })
    }).collect();
    let sizes = sorted(&models.sizes, "");
    WorkerModels { projects, sizes, ..models }
}

/// Stable order over only the fitting names returned by the existing router.
pub(super) fn prioritize_unlimited(models: &WorkerModels, names: &mut [String]) {
    names.sort_by_key(|name| !models.unlimited_rank.contains(name));
}

/// Who may do an item of this size in the project, the first choice first.
pub fn for_item(models: &WorkerModels, topic: &str, size: Size) -> Vec<String> {
    let project = models.projects.get(topic);
    let own = project.and_then(|project| project.sizes.get(&size));
    let list = own.or_else(|| models.sizes.get(&size)).cloned().unwrap_or_default();
    list.into_iter().flat_map(Level::names).filter(|name| takes_name(models, topic, name)).collect()
}

fn named_in(parts: &[String], name: &str) -> bool {
    let name = name.to_lowercase();
    parts.iter().any(|part| name.contains(&part.to_lowercase()))
}

fn takes_name(models: &WorkerModels, topic: &str, name: &str) -> bool {
    !models.off.iter().any(|off| off == name) && !models.projects.get(topic).is_some_and(|project| named_in(&project.without, name))
}

/// Whether the project and the kind of the item take a model of the ladder.
pub fn takes_kind(models: &WorkerModels, topic: &str, kind: Option<&str>, name: &str) -> bool {
    let rule = kind.and_then(|kind| models.router.as_ref()?.kinds.get(kind));
    takes_name(models, topic, name) && !rule.is_some_and(|rule| named_in(&rule.without, name))
}

/// The names left after the project and router kind rules. If a rule would leave
/// no worker at all, keep the usual route: a classification must never stop work.
pub fn for_item_kind(models: &WorkerModels, topic: &str, size: Size, kind: Option<&str>) -> Vec<String> {
    let usual = for_item(models, topic, size);
    let Some(rule) = kind.and_then(|kind| models.router.as_ref()?.kinds.get(kind)) else { return usual; };
    let filtered = usual.iter().filter(|name| {
        !named_in(&rule.without, name)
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
    fn inherited_ties_use_the_account_the_project_takes() {
        let set = models(json!({"accounts":{"side":{"p":"other"}},"accountPlaces":{"x/usual":["oc/p"]},"projects":{"app":{"onlyAccounts":["x/side"]}},
            "places":{"A":{"instance":"oc","model":"p/m"},"B":{"instance":"oc","model":"q/m"}},"sizes":{"S":[["A","B"]]}}));
        assert_eq!(variants(&set).count(), 3);
        let limits = json!({"p/m":{"remainingPercent":90,"resetAt":10},"q/m":{"remainingPercent":50,"resetAt":10},
            "p/side/m":{"remainingPercent":0,"resetAt":10}});
        let set = ranked(set, &limits, 0, |_, _| None);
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
            ("all past the mark", json!({"claude":week(0.1, 20., 1.),"gpt":week(0.1, 60., 1.),"other":week(0.1, 11., 1.)}), ["Astra","Opus","Other"]),
            // Both 10 points behind, with different speeds: the owner's order.
            ("tie", json!({"claude":week(0.5, 40., 1.),"gpt":week(0.25, 15., 1.)}), ["Astra","Opus","Other"]),
            // The tie, but a held reset ends Claude's week halfway through what is left: 2 of 3 days gone.
            ("a held reset cuts the week", json!({"claude":with(week(0.5, 40., 1.), "weekSpendAt", json!(NOW + 151_200)),
                "gpt":week(0.25, 15., 1.)}), ["Opus","Astra","Other"]),
        ] {
            let ordered = ranked(set.clone(), &limits, NOW, |_, _| None);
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
