//! Which models get an item of each size: one list for all projects, and what
//! a project changes in it. People edit it while herder runs, so it is read
//! again on every use. The names are for whoever hands out the work; nothing
//! here refuses an item.

use super::channel::{topic_for_workspace, Size};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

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
pub struct WorkerModels {
    #[serde(default)]
    pub accounts: BTreeMap<String, BTreeMap<String, String>>,
    /// Inactive workflow-created chats to archive after this many minutes; zero disables it.
    #[serde(
        default,
        skip_serializing_if = "is_zero",
        rename = "archiveAfterMinutes"
    )]
    pub archive_after_minutes: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub off: Vec<String>,
    #[serde(
        default = "default_parallel",
        skip_serializing_if = "is_default_parallel"
    )]
    pub parallel: usize,
    #[serde(default, deserialize_with = "deserialize_sizes")]
    pub sizes: Lists,
    #[serde(default)]
    pub projects: BTreeMap<String, Project>,
    /// Where each name of the lists runs. A name without a place is only
    /// advice: herder cannot start it.
    #[serde(default)]
    pub places: BTreeMap<String, Place>,
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        rename = "accountPlans"
    )]
    pub account_plans: BTreeMap<String, String>,
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        rename = "planSizes"
    )]
    pub plan_sizes: BTreeMap<String, BTreeMap<String, serde_json::Number>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    pub instance: String,
    /// A model id of that instance; without it the instance picks its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Project {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(rename = "handOut", skip_serializing_if = "is_enabled")]
    pub hand_out: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parallel: Option<usize>,
    /// Lists that replace the common ones.
    #[serde(default, deserialize_with = "deserialize_sizes")]
    pub sizes: Lists,
    /// Parts of model names this project does not use, e.g. `GPT`.
    #[serde(default)]
    pub without: Vec<String>,
    /// The folder its workers start in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
}

impl Default for Project {
    fn default() -> Self {
        Self {
            account: None,
            hand_out: true,
            parallel: None,
            sizes: Lists::default(),
            without: vec![],
            folder: None,
        }
    }
}

fn is_enabled(value: &bool) -> bool {
    *value
}
fn is_zero(value: &u64) -> bool {
    *value == 0
}

fn deserialize_sizes<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Lists, D::Error> {
    let raw = BTreeMap::<String, serde_json::Value>::deserialize(deserializer)?;
    let defaults = WorkerModels::default().sizes;
    let mut sizes = BTreeMap::new();
    for (name, value) in raw {
        let Ok(size) = serde_json::from_value::<Size>(serde_json::Value::String(name)) else {
            continue;
        };
        let parsed =
            serde_json::from_value::<Vec<Level>>(value).unwrap_or_else(|_| defaults[&size].clone());
        sizes.insert(size, parsed);
    }
    Ok(sizes)
}

fn default_parallel() -> usize {
    5
}

fn is_default_parallel(value: &usize) -> bool {
    *value == default_parallel()
}

/// The owner's lists of 28.12.2026: Luna has more limits than MiniMax and GLM.
impl Default for WorkerModels {
    fn default() -> Self {
        let list = |names: &[&str]| {
            names
                .iter()
                .map(|name| Level::One(name.to_string()))
                .collect()
        };
        let sizes = [
            (
                Size::S,
                list(&[
                    "ChatGPT Dot",
                    "ChatGPT Instant",
                    "GPT Luna",
                    "MiniMax M3.1 Flash",
                    "Claude Haiku",
                    "GLM 5.3 Flash",
                ]),
            ),
            (
                Size::M,
                list(&[
                    "ChatGPT Dot",
                    "ChatGPT Instant",
                    "GPT Astra",
                    "GPT Luna",
                    "GLM 5.4",
                    "Claude Sonnet",
                    "GPT Terra",
                ]),
            ),
            (Size::L, list(&["GPT Astra", "MiniMax M4", "Claude Sonnet"])),
        ];
        Self {
            accounts: BTreeMap::new(),
            archive_after_minutes: 0,
            off: Vec::new(),
            parallel: default_parallel(),
            sizes: sizes.into(),
            projects: BTreeMap::new(),
            places: BTreeMap::new(),
            account_plans: BTreeMap::new(),
            plan_sizes: BTreeMap::new(),
        }
    }
}

fn one_line(name: &str) -> String {
    name.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn filled(text: Option<String>) -> Option<String> {
    text.map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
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
        let levels: Vec<_> = list
            .into_iter()
            .filter_map(|level| {
                let mut group = names(level.names());
                group.retain(|name| seen.insert(name.clone()));
                match group.len() {
                    0 => None,
                    1 => group.pop().map(Level::One),
                    _ => Some(Level::Together(group)),
                }
            })
            .collect();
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
        let project = Project {
            account: filled(project.account),
            hand_out: project.hand_out,
            parallel: project.parallel.map(|n| n.max(1)),
            sizes: lists(project.sizes),
            without: names(project.without),
            folder: filled(project.folder),
        };
        (project != Project::default()).then_some((topic_for_workspace(&name)?, project))
    });
    let places = models.places.into_iter().filter_map(|(name, place)| {
        let place = Place {
            instance: filled(Some(place.instance))?,
            model: filled(place.model),
        };
        Some((one_line(&name), place)).filter(|(name, _)| !name.is_empty())
    });
    WorkerModels {
        accounts: models.accounts,
        archive_after_minutes: models.archive_after_minutes,
        off: names(models.off),
        parallel: models.parallel.max(1),
        sizes,
        projects: projects.collect(),
        places: places.collect(),
        account_plans: models.account_plans,
        plan_sizes: models.plan_sizes,
    }
}

/// Where herder can start an item given to these models, in their order.
pub fn route<'a>(models: &'a WorkerModels, names: &[String]) -> Vec<&'a Place> {
    names
        .iter()
        .filter_map(|name| models.places.get(name))
        .collect()
}

fn account_model(
    accounts: &BTreeMap<String, BTreeMap<String, String>>,
    alias: Option<&str>,
    model: &str,
) -> String {
    if let Some((provider, id)) = model.split_once('/')
        && let Some(alias) = alias
        && accounts
            .get(alias)
            .is_some_and(|map| map.contains_key(provider))
    {
        return format!("{provider}-herder-{alias}/{id}");
    }
    model.to_owned()
}

pub fn variants(models: &WorkerModels) -> impl Iterator<Item = (String, String)> + '_ {
    models
        .places
        .iter()
        .filter_map(|(name, p)| Some((name, p.model.as_deref()?)))
        .flat_map(move |(name, model)| {
            std::iter::once((name.clone(), model.to_owned())).chain(
                models.accounts.keys().filter_map(move |alias| {
                    let pinned = account_model(&models.accounts, Some(alias), model);
                    (pinned != model).then(|| (format!("{alias}/{name}"), pinned))
                }),
            )
        })
}

pub fn project_route(models: &WorkerModels, topic: &str, names: &[String]) -> Vec<Place> {
    let alias = models
        .projects
        .get(topic)
        .and_then(|p| p.account.as_deref());
    route(models, names)
        .into_iter()
        .cloned()
        .map(|mut place| {
            place.model = place
                .model
                .map(|m| account_model(&models.accounts, alias, &m));
            place
        })
        .collect()
}

/// Sort only a working copy. Saving settings must retain the owner's tie order.
pub fn ranked(mut models: WorkerModels, limits: &serde_json::Value, now: i64) -> WorkerModels {
    let sort = |sizes: &mut Lists, alias: Option<&str>| {
        let rank = |name: &String| {
            let Some(model) = models.places.get(name).and_then(|p| p.model.as_deref()) else {
                return -1.0;
            };
            let limit = &limits[account_model(&models.accounts, alias, model)];
            let Some(left) = limit["remainingPercent"].as_f64() else {
                return -1.0;
            };
            if left <= 0.0 {
                return -2.0;
            }
            let (left, reset) = match limit["weekLeft"].as_f64() {
                Some(week) => (week, &limit["weekReset"]),
                None => (left, &limit["resetAt"]),
            };
            let Some(reset) = reset.as_i64().filter(|r| *r > now) else {
                return -1.0;
            };
            let share = limit["baseItemPercent"]
                .as_f64()
                .or_else(|| limit["itemPercent"].as_f64())
                .filter(|v| *v > 0.0)
                .unwrap_or(1.0);
            left / share * 3600.0 / (reset - now) as f64
        };
        for level in sizes.values_mut().flatten() {
            if let Level::Together(group) = level {
                group.sort_by(|a, b| rank(b).total_cmp(&rank(a)));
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
    let list = own
        .or_else(|| models.sizes.get(&size))
        .cloned()
        .unwrap_or_default();
    let without = project.map_or(&[][..], |project| &project.without);
    let banned = |name: &String| {
        let name = name.to_lowercase();
        without
            .iter()
            .any(|part| name.contains(&part.to_lowercase()))
    };
    list.into_iter()
        .flat_map(Level::names)
        .filter(|name| !models.off.contains(name) && !banned(name))
        .collect()
}

#[cfg(unix)]
pub mod file {
    use super::{tidy, WorkerModels};
    use crate::application::coordination::channel_store::ChannelStore;
    use std::{
        fs::{self, DirBuilder, OpenOptions},
        io::{self, Write},
        os::unix::fs::{DirBuilderExt, OpenOptionsExt},
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    fn path(store: &ChannelStore) -> PathBuf {
        store.root().join("worker-models.json")
    }

    fn warning(value: &serde_json::Value) -> Option<String> {
        let mut names = Vec::new();
        let known = [
            "accounts",
            "archiveAfterMinutes",
            "off",
            "parallel",
            "sizes",
            "projects",
            "places",
            "accountPlans",
            "planSizes",
        ];
        if let Some(object) = value.as_object() {
            names.extend(
                object
                    .keys()
                    .filter(|key| !known.contains(&key.as_str()))
                    .map(|key| key.to_string()),
            );
            if let Some(sizes) = object.get("sizes").and_then(serde_json::Value::as_object) {
                for (size, raw) in sizes {
                    if serde_json::from_value::<super::Size>(serde_json::Value::String(
                        size.clone(),
                    ))
                    .is_err()
                        || serde_json::from_value::<Vec<super::Level>>(raw.clone()).is_err()
                    {
                        names.push(format!("sizes.{size}"));
                    }
                }
            }
            if let Some(projects) = object
                .get("projects")
                .and_then(serde_json::Value::as_object)
            {
                let fields = [
                    "account", "handOut", "parallel", "sizes", "without", "folder",
                ];
                for (project, raw) in projects {
                    if let Some(raw) = raw.as_object() {
                        names.extend(
                            raw.keys()
                                .filter(|key| !fields.contains(&key.as_str()))
                                .map(|key| format!("projects.{project}.{key}")),
                        );
                    }
                }
            }
        }
        (!names.is_empty()).then(|| {
            format!(
                "ignored or preserved unsupported worker-models fields: {}",
                names.join(", ")
            )
        })
    }

    fn keep_unknown(old: &serde_json::Value, new: &mut serde_json::Value) {
        let known = [
            "accounts",
            "archiveAfterMinutes",
            "off",
            "parallel",
            "sizes",
            "projects",
            "places",
            "accountPlans",
            "planSizes",
        ];
        let project_fields = [
            "account", "handOut", "parallel", "sizes", "without", "folder",
        ];
        let (Some(old), Some(new)) = (old.as_object(), new.as_object_mut()) else {
            return;
        };
        for (key, value) in old {
            if !known.contains(&key.as_str()) {
                new.entry(key.clone()).or_insert_with(|| value.clone());
            }
        }
        if let (Some(old_projects), Some(new_projects)) = (
            old.get("projects").and_then(serde_json::Value::as_object),
            new.get_mut("projects")
                .and_then(serde_json::Value::as_object_mut),
        ) {
            for (name, raw) in old_projects {
                let (Some(raw), Some(current)) = (
                    raw.as_object(),
                    new_projects
                        .get_mut(name)
                        .and_then(serde_json::Value::as_object_mut),
                ) else {
                    continue;
                };
                for (key, value) in raw {
                    if !project_fields.contains(&key.as_str()) {
                        current.entry(key.clone()).or_insert_with(|| value.clone());
                    }
                }
            }
        }
    }

    /// The setting, and what is wrong with the file when the usual lists had
    /// to stand in for it.
    pub fn read(store: &ChannelStore) -> (WorkerModels, Option<String>) {
        let parsed = match fs::read(path(store)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Default::default(),
            Err(error) => Err(error.to_string()),
            Ok(bytes) => serde_json::from_slice::<serde_json::Value>(&bytes)
                .map_err(|error| error.to_string())
                .and_then(|value| {
                    serde_json::from_value::<WorkerModels>(value.clone())
                        .map(|models| (models, warning(&value)))
                        .map_err(|error| error.to_string())
                }),
        };
        match parsed {
            Ok((models, warning)) => {
                if let Some(line) = &warning {
                    eprintln!("worker-models.json contains fields this herder cannot interpret; keeping them on write: {line}");
                }
                (tidy(models), warning)
            }
            Err(error) => (WorkerModels::default(), Some(error)),
        }
    }

    pub fn write(store: &ChannelStore, models: WorkerModels) -> io::Result<WorkerModels> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let models = tidy(models);
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(store.root())?;
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let fresh = store
            .root()
            .join(format!(".worker-models-{}-{n}.tmp", std::process::id()));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&fresh)?;
        let old_value = match fs::read(path(store)) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                serde_json::Value::Object(Default::default())
            }
            Err(error) => return Err(error),
        };
        let mut value = serde_json::to_value(&models).map_err(io::Error::other)?;
        keep_unknown(&old_value, &mut value);
        if let (Some(old_sizes), Some(new_sizes)) = (old_value.get("sizes"), value.get_mut("sizes"))
        {
            if let (Some(old), Some(new)) = (old_sizes.as_object(), new_sizes.as_object_mut()) {
                for (size, raw) in old {
                    if serde_json::from_value::<super::Size>(serde_json::Value::String(
                        size.clone(),
                    ))
                    .is_err()
                        || serde_json::from_value::<Vec<super::Level>>(raw.clone()).is_err()
                    {
                        new.insert(size.clone(), raw.clone());
                    }
                }
            }
        }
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
    use serde_json::{json, Value};

    fn models(value: Value) -> WorkerModels {
        tidy(serde_json::from_value(value).unwrap())
    }

    #[test]
    fn inherited_ties_use_the_project_account() {
        let set = models(
            json!({"accounts":{"side":{"p":"other"}},"projects":{"app":{"account":"side"}},
            "places":{"A":{"instance":"oc","model":"p/m"},"B":{"instance":"oc","model":"q/m"}},"sizes":{"S":[["A","B"]]}}),
        );
        assert_eq!(variants(&set).count(), 3);
        let limits = json!({"p/m":{"remainingPercent":90,"resetAt":10},"q/m":{"remainingPercent":50,"resetAt":10},
            "p-herder-side/m":{"remainingPercent":0,"resetAt":10}});
        let set = ranked(set, &limits, 0);
        for (topic, expected) in [("app", ["B", "A"]), ("usual", ["A", "B"])] {
            assert_eq!(for_item(&set, topic, Size::S), expected);
        }
    }

    #[test]
    fn levels_keep_boundaries_and_break_ties_stably() {
        let set = models(json!({"sizes":{"L":["first",["a","b","c","d"],"last"]},
            "places":{"a":{"instance":"i","model":"a"},"b":{"instance":"i","model":"b"},
                "c":{"instance":"i","model":"c"},"d":{"instance":"i","model":"d"}}}));
        for (limits, order) in [
            (json!({}), ["a", "b", "c", "d"]),
            (
                json!({"a":{"remainingPercent":50,"resetAt":1,"weekLeft":60,"weekReset":100},"b":{"remainingPercent":70,"resetAt":100}}),
                ["b", "a", "c", "d"],
            ),
            (
                json!({"a":{"remainingPercent":0,"resetAt":1,"weekLeft":90,"weekReset":100},"b":{"remainingPercent":1,"resetAt":100}}),
                ["b", "c", "d", "a"],
            ),
            (
                json!({"a":{"window":"session","remainingPercent":10,"resetAt":2},"b":{"remainingPercent":8,"resetAt":1}}),
                ["b", "a", "c", "d"],
            ),
            (
                json!({"a":{"remainingPercent":1,"resetAt":10},"b":{"remainingPercent":2,"resetAt":10}}),
                ["b", "a", "c", "d"],
            ),
            (
                json!({"a":{"remainingPercent":1,"resetAt":10},"b":{"remainingPercent":1,"resetAt":5}}),
                ["b", "a", "c", "d"],
            ),
            (
                json!({"a":{"remainingPercent":2,"resetAt":10},"b":{"remainingPercent":1,"resetAt":10,"itemPercent":0.1}}),
                ["b", "a", "c", "d"],
            ),
            (
                json!({"a":{"remainingPercent":0},"d":{"remainingPercent":1,"resetAt":5}}),
                ["d", "b", "c", "a"],
            ),
        ] {
            let ordered = ranked(set.clone(), &limits, 0);
            assert_eq!(
                for_item(&ordered, "p", Size::L),
                ["first", order[0], order[1], order[2], order[3], "last"]
            );
        }
    }

    #[test]
    fn hand_out_defaults_and_disabled_names_round_trip() {
        let old = models(json!({"projects":{"p":{"folder":"/p"}}}));
        assert_eq!(old.parallel, 5);
        let saved = serde_json::to_value(old).unwrap();
        assert!(saved.get("parallel").is_none() && saved.get("off").is_none());
        assert!(saved["projects"]["p"].get("handOut").is_none());
        let set = models(
            json!({"parallel":0,"off":[" Dot "],"projects":{"p":{"handOut":true,"parallel":0},"disabled":{"handOut":false},
            "q":{"sizes":{"S":["Dot","Dot Plus"]}}}}),
        );
        assert_eq!(set.parallel, 1);
        assert!(set.projects["p"].hand_out);
        assert_eq!(set.projects["p"].parallel, Some(1));
        assert!(json!(set)["projects"]["p"].get("handOut").is_none());
        assert_eq!(json!(set)["projects"]["disabled"]["handOut"], false);
        assert_eq!(for_item(&set, "q", Size::S), ["Dot Plus"]);
        assert_eq!(
            json!(set.projects["q"].sizes[&Size::S]),
            json!(["Dot", "Dot Plus"])
        );
    }

    #[test]
    fn defaults_keep_the_owners_model_order() {
        let defaults = WorkerModels::default();
        assert_eq!(
            json!(defaults.sizes[&Size::S]),
            json!([
                "ChatGPT Dot",
                "ChatGPT Instant",
                "GPT Luna",
                "MiniMax M3.1 Flash",
                "Claude Haiku",
                "GLM 5.3 Flash"
            ])
        );
        assert_eq!(
            json!(defaults.sizes[&Size::M]),
            json!([
                "ChatGPT Dot",
                "ChatGPT Instant",
                "GPT Astra",
                "GPT Luna",
                "GLM 5.4",
                "Claude Sonnet",
                "GPT Terra"
            ])
        );
        assert_eq!(
            json!(defaults.sizes[&Size::L]),
            json!(["GPT Astra", "MiniMax M4", "Claude Sonnet"])
        );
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
        assert_eq!(
            json!(route),
            json!([{"instance": "pro100"}, {"instance": "oc", "model": "zai/glm"}])
        );
        assert_eq!(set.projects["p"].folder.as_deref(), Some("/srv/p"));
        assert!(!set.projects.contains_key("q") && !set.places.contains_key("X"));
    }

    #[test]
    fn blanks_mean_the_usual_lists() {
        assert_eq!(models(json!({})), WorkerModels::default());
        let set = models(
            json!({"sizes": {"S": [" "], "M": [" a  b ", "a b"]}, "projects": {"p": {"without": [""]}}}),
        );
        assert_eq!(set.sizes[&Size::S], WorkerModels::default().sizes[&Size::S]);
        assert_eq!(json!(set.sizes[&Size::M]), json!(["a b"]));
        assert!(set.projects.is_empty());
    }

    #[test]
    fn newer_fields_and_unreadable_size_survive_a_read_write_cycle() {
        let root =
            std::env::temp_dir().join(format!("worker-models-{}-new-fields", std::process::id()));
        let store = crate::application::coordination::channel_store::ChannelStore::new(&root);
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("worker-models.json");
        std::fs::write(&path, r#"{"parallel":7,"futureTop":{"x":1},"projects":{"p":{"futureProject":true,"without":["GPT"]}},"sizes":{"S":["kept"],"M":[[1]]}}"#).unwrap();

        let (loaded, warning) = file::read(&store);
        assert_eq!(loaded.parallel, 7);
        assert_eq!(for_item(&loaded, "p", Size::S), ["kept"]);
        assert_eq!(
            loaded.sizes[&Size::M],
            WorkerModels::default().sizes[&Size::M]
        );
        assert!(warning.as_deref().unwrap().contains("futureTop"));
        assert!(warning
            .as_deref()
            .unwrap()
            .contains("projects.p.futureProject"));
        assert!(warning.as_deref().unwrap().contains("sizes.M"));
        let mut changed = loaded;
        changed.parallel = 8;
        file::write(&store, changed).unwrap();
        let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["futureTop"], json!({"x":1}));
        assert_eq!(saved["projects"]["p"]["futureProject"], true);
        assert_eq!(saved["sizes"]["M"], json!([[1]]));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn unreadable_size_entries_fall_back_independently() {
        for (raw, expected, invalid) in [
            (json!({"S":["custom"],"M":[[1]]}), json!(["custom"]), true),
            (
                json!({"S":["custom"],"L":["also custom"]}),
                json!(["custom"]),
                false,
            ),
        ] {
            let models: WorkerModels = serde_json::from_value(json!({"sizes":raw})).unwrap();
            assert_eq!(json!(models.sizes[&Size::S]), expected);
            if invalid {
                assert_eq!(
                    models.sizes[&Size::M],
                    WorkerModels::default().sizes[&Size::M]
                );
            }
        }
    }
}
