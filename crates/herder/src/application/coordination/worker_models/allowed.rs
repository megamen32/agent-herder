//! Which accounts a project may use, in every harness. The settings name the
//! places of each account; an adapter only says where a session runs. Nothing
//! here knows a harness: a place is an instance, or an instance and the start
//! of a model id.

use super::{Project, WorkerModels, pick, topic_for_workspace};
use std::path::{Component, Path, PathBuf};

/// Where a session works, as far as its adapter can tell.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionPlace {
    pub folder: Option<String>,
    pub model: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Refusal {
    pub project: String,
    pub account: String,
    pub allowed: Vec<String>,
}

impl Refusal {
    /// Without `/`: refusal texts lose everything that looks like a path.
    pub fn text(&self) -> String {
        let shown = |account: &str| account.replace('/', " ");
        let allowed = self.allowed.iter().map(|account| shown(account)).collect::<Vec<_>>().join(", ");
        let rule = if allowed.is_empty() { format!("does not take {}", shown(&self.account)) } else { format!("takes only {allowed}") };
        format!("account_not_allowed: project {} {rule}, this session runs on {}", self.project, shown(&self.account))
    }
}

/// `part` is `whole` or begins it, cut at a `/`.
fn begins(whole: &str, part: &str) -> bool {
    whole.strip_prefix(part).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// The account of an instance and model; the most exact place wins. An account
/// named inside the model id needs no place of its own.
pub(in crate::application::coordination) fn account(models: &WorkerModels, instance: &str, model: Option<&str>) -> Option<String> {
    let place = model.map_or(instance.to_owned(), |model| format!("{instance}/{model}"));
    let (_, found) = models.account_places.iter()
        .flat_map(|(account, places)| places.iter().map(move |known| (known, account)))
        .filter(|(known, _)| begins(&place, known))
        .max_by_key(|(known, _)| known.len())?;
    let named = model.and_then(|model| pick::named(models, model));
    Some(named.map_or(found.clone(), |alias| format!("{}/{alias}", service(found))))
}

pub(in crate::application::coordination) fn service(account: &str) -> &str {
    account.split_once('/').map_or(account, |(service, _)| service)
}

/// What a model id that a harness recorded for a session says about its
/// account: the same model on every instance a place of `accountPlaces`
/// names (`instance/...`) gives that account; one place for each of two
/// accounts gives none, and so does a start the places name. A provider no
/// place names is a service of its own: the rule of another service, say a
/// ban on an account, says nothing about it. `(account, service)`.
pub(in crate::application::coordination) fn recorded(models: &WorkerModels, model: &str) -> (Option<String>, Option<String>) {
    let places = models.account_places.values().flatten().collect::<Vec<_>>();
    let instances = places.iter().filter_map(|place| place.split_once('/')).map(|(instance, _)| instance).collect::<Vec<_>>();
    let mut accounts = instances.iter()
        .filter_map(|instance| account(models, instance, Some(model)))
        .collect::<Vec<_>>();
    accounts.sort();
    accounts.dedup();
    if let [one] = accounts.as_slice() {
        return (Some(one.clone()), None);
    }
    let provider = model.split('/').next().unwrap_or(model);
    let named = places.iter().any(|place| place.split_once('/').map_or(place.as_str(), |(_, start)| start).split('/').next() == Some(provider));
    (!named).then(|| (None, Some(provider.to_owned()))).unwrap_or((None, None))
}

/// The names of one service limit only that service: `gpt/pro100` says
/// nothing about Claude.
pub(in crate::application::coordination) fn permits(project: &Project, account: &str) -> bool {
    let allowed = &project.only_accounts;
    if project.except_accounts.iter().any(|name| name == account) { return false; }
    allowed.iter().any(|name| name == account) || !allowed.iter().any(|name| service(name) == service(account))
}

fn called(topic: &str, project: &Project, name: &str) -> bool {
    topic == name || project.parts.iter().any(|part| part == name)
}

pub(in crate::application::coordination) fn holds(topic: &str, project: &Project, path: &Path) -> bool {
    project.folder.as_deref().is_some_and(|folder| path.starts_with(folder))
        || path.components().any(|part| match part {
            Component::Normal(name) => name.to_str().and_then(topic_for_workspace).is_some_and(|name| called(topic, project, &name)),
            _ => false,
        })
}

/// The first project of these paths (the folder of a session, its repository
/// and the name of that repository) that does not take the account.
pub fn refusal(models: &WorkerModels, paths: &[PathBuf], instance: &str, model: Option<&str>) -> Option<Refusal> {
    let account = account(models, instance, model)?;
    models.projects.iter()
        .filter(|(_, project)| !permits(project, &account))
        .find(|(topic, project)| paths.iter().any(|path| holds(topic, project, path)))
        .map(|(topic, project)| Refusal {
            project: topic.clone(),
            allowed: project.only_accounts.iter().filter(|name| service(name) == service(&account)).cloned().collect(),
            account: account.clone(),
        })
}

#[derive(Debug, PartialEq, Eq)]
pub enum StartRefusal {
    Known(Refusal),
    Unknown { project: String },
}

impl StartRefusal {
    pub fn text(&self) -> String {
        match self {
            Self::Known(refusal) => refusal.text(),
            Self::Unknown { project } => format!(
                "account_not_allowed: project {project} restricts accounts; this session's account could not be determined. Select an instance or model configured for an allowed account."
            ),
        }
    }
}

/// Routes may still propose a place before its default is known. The actual
/// start (and any later send) must prove the account if the project has a rule.
pub fn start_refusal(
    models: &WorkerModels,
    paths: &[PathBuf],
    instance: &str,
    model: Option<&str>,
) -> Option<StartRefusal> {
    if account(models, instance, model).is_some() {
        return refusal(models, paths, instance, model).map(StartRefusal::Known);
    }
    owners(models, paths).into_iter().next().map(|project| StartRefusal::Unknown { project })
}

/// Pick the first catalog model that both names an account and satisfies every
/// project rule on this path. The catalog belongs to the already authorized
/// instance; an account on some other instance is not a usable alternative.
pub fn allowed_create_model<'a>(
    models: &WorkerModels,
    paths: &[PathBuf],
    instance: &str,
    catalog: &'a [String],
) -> Option<&'a str> {
    catalog.iter().map(String::as_str).find(|model| {
        account(models, instance, Some(model)).is_some()
            && refusal(models, paths, instance, Some(model)).is_none()
    })
}

/// Only a fresh root can bind a catalog model; a child inherits its account.
pub(crate) enum CreateCatalog<'a> {
    NotApplicable,
    Unread,
    Models(&'a [String]),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CreateAdmission<'a> {
    Proceed(Option<&'a str>),
    ReadCatalog,
    Refuse(StartRefusal),
}

/// Decide admission from the current rules and the catalog (if already read).
pub(crate) fn create_admission<'a>(
    models: &WorkerModels,
    paths: &[PathBuf],
    instance: &str,
    model: Option<&str>,
    catalog: CreateCatalog<'a>,
) -> CreateAdmission<'a> {
    use CreateAdmission::{Proceed, ReadCatalog, Refuse};
    match (start_refusal(models, paths, instance, model), catalog) {
        (None, _) => Proceed(None),
        (Some(StartRefusal::Unknown { .. }), CreateCatalog::Unread) => ReadCatalog,
        (Some(refusal @ StartRefusal::Unknown { .. }), CreateCatalog::Models(models_in_catalog)) => {
            allowed_create_model(models, paths, instance, models_in_catalog)
                .map_or(Refuse(refusal), |model| Proceed(Some(model)))
        }
        (Some(refusal), _) => Refuse(refusal),
    }
}

/// Whether we need to ask the adapter for a session's folder at all.
pub fn has_rules(models: &WorkerModels) -> bool {
    models.projects.values().any(|project| !project.only_accounts.is_empty() || !project.except_accounts.is_empty())
}

/// Whether the owner switched the place off on the site: its instance, or the
/// account it runs on. The limits know an account as `provider:name` or
/// `provider:key` (GPT is `codex` there), the settings as `service/name`.
fn switched(models: &WorkerModels, instance: &str, account: Option<&str>) -> bool {
    if models.switched_off.instance(instance) {
        return true;
    }
    let Some((service, name)) = account.and_then(|account| account.split_once('/')) else { return false };
    let provider = if service == "gpt" { "codex" } else { service };
    let mut keys = std::iter::once(name).chain(models.accounts.get(name).into_iter().flatten().map(|(_, key)| key.as_str()).filter(|key| key.starts_with("key-")));
    keys.any(|key| [provider, service].iter().any(|provider| models.switched_off.account(&format!("{provider}:{key}"))))
}

/// Whether the project takes this place of the hand-out.
pub fn takes(models: &WorkerModels, topic: &str, instance: &str, model: Option<&str>) -> bool {
    let account = account(models, instance, model);
    if switched(models, instance, account.as_deref()) {
        return false;
    }
    account.is_none_or(|account| {
        models.projects.iter().filter(|(name, project)| called(name, project, topic)).all(|(_, project)| permits(project, &account))
    })
}

/// All projects with a rule that these paths belong to (`refusal`).
pub fn owners(models: &WorkerModels, paths: &[PathBuf]) -> Vec<String> {
    models.projects.iter()
        .filter(|(_, project)| !project.only_accounts.is_empty() || !project.except_accounts.is_empty())
        .filter(|(topic, project)| paths.iter().any(|path| holds(topic, project, path)))
        .map(|(topic, _)| topic.clone())
        .collect()
}

/// Whether the project refuses this model id on an instance that serves its provider.
pub fn refused_model(models: &WorkerModels, topic: &str, model: &str) -> bool {
    let provider = model.split('/').next();
    models.account_places.values().flatten().filter_map(|place| place.split_once('/'))
        .filter(|(_, start)| start.split('/').next() == provider)
        .any(|(instance, _)| !takes(models, topic, instance, Some(model)))
}

/// The repository of a linked worktree, from the text of its `.git` file.
fn main_repository(git_file: &str) -> Option<PathBuf> {
    let git = git_file.trim().strip_prefix("gitdir:")?.trim();
    let (main, _) = git.split_once("/.git/worktrees/").or_else(|| git.split_once(".git/worktrees/"))?;
    Some(PathBuf::from(main)).filter(|path| path.is_absolute())
}

/// The name of the repository behind the remote `origin`, from a git config.
fn origin(config: &str) -> Option<PathBuf> {
    let (_, section) = config.split_once("[remote \"origin\"]")?;
    let url = section.lines().map(str::trim).take_while(|line| !line.starts_with('['))
        .find_map(|line| line.strip_prefix("url")?.trim_start().strip_prefix('='))?;
    let name = url.trim().trim_end_matches('/').rsplit(['/', ':']).next()?;
    Some(PathBuf::from(name.trim_end_matches(".git"))).filter(|name| !name.as_os_str().is_empty())
}

/// The folder itself and, if git on this machine knows more, the repository of
/// its worktree and the name of that repository.
pub fn paths(folder: &str) -> Vec<PathBuf> {
    let folder = PathBuf::from(folder);
    let root = folder.ancestors().find(|path| path.join(".git").exists());
    let main = root.and_then(|root| std::fs::read_to_string(root.join(".git")).ok()).and_then(|text| main_repository(&text));
    let config = main.as_deref().or(root).and_then(|main| std::fs::read_to_string(main.join(".git/config")).ok());
    let name = config.and_then(|text| origin(&text));
    [Some(folder), main, name].into_iter().flatten().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn models() -> WorkerModels {
        super::super::tidy(serde_json::from_value(json!({
            "accounts": {"maha": {"pool": "main"}},
            "accountPlaces": {
                "gpt/maha": ["codex", "oc/pool/main", "maha-dot"],
                "gpt/pro100": ["oc/pool"],
                "claude/own": ["claude-code"],
            },
            "projects": {
                "video_watching": {"onlyAccounts": [" gpt/pro100 ", "gpt/pro100"], "folder": "/srv/films", "parts": ["/x/Film_Tools"]},
                "free": {"folder": "/srv/free"},
                "no-maha": {"exceptAccounts": ["gpt/maha"]},
            },
        })).unwrap())
    }

    #[test]
    fn a_project_refuses_only_other_accounts_of_the_named_service() {
        let set = models();
        for (path, instance, model, refused) in [
            ("/w/video_watching", "codex", None, true),
            ("/w/Video_Watching/sub", "codex", Some("gpt-6"), true),
            ("/srv/films/deep", "codex", None, true),
            ("/srv/films-other", "codex", None, false),
            ("/w/film_tools", "codex", None, true),
            ("film_tools", "codex", None, true),
            ("/w/other", "codex", None, false),
            ("/w/video_watching", "codex-2", None, false),
            ("/w/video_watching", "oc", Some("pool/gpt-6"), false),
            ("/w/video_watching", "oc", Some("pool/main/gpt-6"), true),
            ("/w/video_watching", "oc", Some("pool/maha/gpt-6"), true),
            ("/w/no-maha", "oc", Some("pool/maha/gpt-6"), true),
            ("/w/no-maha", "oc", Some("pool/gpt-6"), false),
            ("/w/no-maha", "codex", None, true),
            ("/w/video_watching", "oc", Some("zai/glm"), false),
            ("/w/video_watching", "oc", None, false),
            ("/w/video_watching", "claude-code", Some("opus"), false),
        ] {
            let found = refusal(&set, &[path.into()], instance, model);
            assert_eq!(found.is_some(), refused, "{path} {instance} {model:?}");
        }
        let found = refusal(&set, &["/tmp/tree".into(), "/w/video_watching".into()], "codex", None).unwrap();
        assert_eq!(found.text(), "account_not_allowed: project video_watching takes only gpt pro100, this session runs on gpt maha");
        assert_eq!(refusal(&set, &["/w/no-maha".into()], "codex", None).unwrap().text(), "account_not_allowed: project no-maha does not take gpt maha, this session runs on gpt maha");
        assert_eq!(crate::error::delivery_refusal_reason(&found.text(), "hello"), Some(found.text()));
    }

    /// What the model id recorded for a session says: an account by its start on one instance, a
    /// service of its own where the places name the provider nowhere, nothing where two disagree.
    #[test]
    fn a_recorded_model_names_one_account_or_a_service_of_its_own() {
        let set = models();
        for (model, account, service) in [
            ("pool/main/gpt-6", Some("gpt/maha"), None),
            ("pool/gpt-6", Some("gpt/pro100"), None),
            ("pool/maha/gpt-6", Some("gpt/maha"), None),
            ("zai/glm", None, Some("zai")),
            ("claude-web", None, Some("claude-web")),
        ] {
            assert_eq!(recorded(&set, model), (account.map(str::to_owned), service.map(str::to_owned)), "{model}");
        }
        let mut two = set.clone();
        two.account_places.get_mut("gpt/pro100").unwrap().push("x/pool/main".into());
        assert_eq!(recorded(&two, "pool/main/gpt-6"), (None, None), "two accounts on one start, and the places name that start");
        assert_eq!(recorded(&two, "zai/glm").1.as_deref(), Some("zai"));
    }

    #[test]
    fn a_part_belongs_to_the_project_with_the_rule() {
        let set = models();
        for (path, expected) in [("/w/film_tools", vec!["video_watching"]), ("/srv/films/x", vec!["video_watching"]), ("/srv/free", vec![]), ("/w", vec![])] {
            assert_eq!(owners(&set, &[path.into()]), expected, "{path}");
        }
    }

    #[test]
    fn only_settings_with_account_rules_need_a_folder_lookup() {
        assert!(has_rules(&models()));
        assert!(!has_rules(&WorkerModels::default()));
    }

    #[test]
    fn starts_require_an_account_only_in_a_project_with_a_rule() {
        let set = models();
        let paths = ["/w/video_watching".into()];
        assert_eq!(start_refusal(&set, &paths, "unmapped", None),
            Some(StartRefusal::Unknown { project: "video_watching".into() }));
        assert!(matches!(start_refusal(&set, &paths, "codex", None), Some(StartRefusal::Known(_))));
        assert_eq!(start_refusal(&set, &paths, "claude-code", Some("opus")), None);
        assert_eq!(start_refusal(&set, &["/w/free".into()], "unmapped", None), None);
        assert!(matches!(start_refusal(&set, &["/w/no-maha".into()], "unmapped", None), Some(StartRefusal::Unknown { .. })));
        let catalog = ["unmapped/gpt".into(), "pool/maha/gpt".into(), "pool/gpt".into()];
        assert_eq!(allowed_create_model(&set, &paths, "oc", &catalog), Some("pool/gpt"));
        assert_eq!(allowed_create_model(&set, &paths, "unmapped", &catalog), None);
    }

    #[test]
    fn create_admission_distinguishes_an_unread_catalog_from_no_allowed_model() {
        use CreateAdmission::{Proceed, ReadCatalog, Refuse};
        use CreateCatalog::{Models, NotApplicable, Unread};
        let set = models();
        let paths = ["/w/video_watching".into()];
        let catalog = ["pool/maha/gpt".into(), "pool/gpt".into()];
        let unknown = Refuse(StartRefusal::Unknown { project: "video_watching".into() });

        assert_eq!(create_admission(&set, &paths, "oc", None, Unread), ReadCatalog);
        assert_eq!(
            create_admission(&set, &paths, "oc", None, Models(&catalog)),
            Proceed(Some("pool/gpt")),
        );
        assert_eq!(create_admission(&set, &paths, "oc", None, Models(&catalog[..1])), unknown);
        assert_eq!(create_admission(&set, &paths, "oc", None, NotApplicable), unknown);
        assert!(matches!(
            create_admission(&set, &paths, "oc", Some("pool/maha/gpt"), Models(&catalog)),
            Refuse(StartRefusal::Known(_)),
        ));
        assert_eq!(
            create_admission(&set, &["/w/free".into()], "oc", None, Unread),
            Proceed(None),
        );
    }

    #[test]
    fn the_hand_out_leaves_out_places_and_members_the_project_refuses() {
        let set = models();
        for (topic, place, expected) in [("video_watching", "maha-dot", false), ("film_tools", "maha-dot", false), ("video_watching", "pro100-dot", true), ("free", "maha-dot", true), ("new", "codex", true)] {
            assert_eq!(takes(&set, topic, place, None), expected, "{topic} {place}");
        }
    }

    #[test]
    fn a_switched_off_instance_or_account_takes_nothing() {
        use crate::application::switched_off::SwitchedOff;
        let with = |section: serde_json::Value| WorkerModels { switched_off: SwitchedOff::read(Some(&section)), ..models() };
        for (place, model) in [("codex", None), ("maha-dot", None), ("oc", Some("pool/main/gpt-6")), ("oc", Some("pool/gpt-6")), ("claude-code", Some("opus"))] {
            assert!(takes(&models(), "new", place, model), "{place} {model:?}");
        }
        // The site names an account as the limits do; the name of the settings counts too.
        for account in ["codex:maha", "gpt:maha"] {
            let set = with(json!({ "accounts": [account] }));
            for (place, model) in [("codex", None), ("maha-dot", None), ("oc", Some("pool/main/gpt-6"))] {
                assert!(!takes(&set, "new", place, model), "{account} {place} {model:?}");
            }
            for (place, model) in [("oc", Some("pool/gpt-6")), ("claude-code", Some("opus"))] {
                assert!(takes(&set, "new", place, model), "{account} {place} {model:?}");
            }
        }
        // A model prefix is not a key: only the exact quota key of an account names it.
        assert!(takes(&with(json!({ "accounts": ["codex:main"] })), "new", "codex", None));
        let glm = |off: &str| WorkerModels { switched_off: SwitchedOff::read(Some(&json!({ "accounts": [off] }))), ..super::super::tidy(serde_json::from_value(json!({
            "accounts": { "glm-max": { "zai-coding-plan": "key-283" }, "glm-pro": { "zai-coding-plan": "key-cfc" } },
            "accountPlaces": { "glm/glm-max": ["oc/zai-coding-plan/glm"], "glm/glm-pro": ["oc-pro/zai-coding-plan/glm"] },
        })).unwrap()) };
        assert!(!takes(&glm("glm:key-283"), "app", "oc", Some("zai-coding-plan/glm")));
        assert!(takes(&glm("glm:key-283"), "app", "oc-pro", Some("zai-coding-plan/glm")));
        // An instance leaves every route, whatever account it runs on.
        let set = with(json!({ "instances": ["codex", "claude-code"] }));
        assert!(!takes(&set, "new", "codex", None) && !takes(&set, "new", "claude-code", Some("opus")));
        assert!(takes(&set, "new", "oc", Some("pool/main/gpt-6")));
    }

    #[test]
    fn router_places_respect_runtime_switches() {
        let routes = |off| {
            let set = super::super::tidy(serde_json::from_value(json!({
                "accountPlaces": {"gpt/maha": ["codex", "maha-dot"]},
                "router": {"models": [{"instance": "codex"}, {"instance": "claude-code"},
                    {"members": ["maha-dot", "other-dot"]}]}
            })).unwrap());
            super::super::router_route(&WorkerModels {
                switched_off: crate::application::switched_off::SwitchedOff::read(Some(&off)),
                ..set
            }, "app").into_iter().map(|place| {
                if place.instance.is_empty() { place.members.join(",") } else { place.instance }
            }).collect::<Vec<_>>()
        };
        for (off, expected) in [
            (json!({}), vec!["codex", "claude-code", "maha-dot,other-dot"]),
            (json!({"instances": ["claude-code"]}), vec!["codex", "maha-dot,other-dot"]),
            (json!({"accounts": ["codex:maha"]}), vec!["claude-code", "other-dot"]),
            (json!({"instances": ["maha-dot", "other-dot"]}), vec!["codex", "claude-code"]),
        ] {
            assert_eq!(routes(off), expected);
        }
    }

    #[test]
    fn the_origin_names_a_clone_in_any_folder() {
        for (url, expected) in [
            ("git@github.com:o/Films.git", Some("Films")),
            ("https://github.com/o/Films/", Some("Films")),
            ("host:Films.git", Some("Films")),
            ("", None),
        ] {
            let config = format!("[core]\n\tbare = false\n[remote \"origin\"]\n\tfetch = x\n\turl = {url}\n[branch \"main\"]\n\tremote = origin\n");
            assert_eq!(origin(&config), expected.map(PathBuf::from), "{url}");
        }
        assert_eq!(origin("[remote \"origin\"]\n[remote \"fork\"]\n\turl = x/y"), None);
    }

    #[test]
    fn a_worktree_names_its_repository() {
        for (text, expected) in [
            ("gitdir: /w/broker/.git/worktrees/peers\n", Some("/w/broker")),
            ("gitdir: /w/broker.git/worktrees/peers", Some("/w/broker")),
            ("gitdir: ../.git/modules/x", None),
            ("", None),
        ] {
            assert_eq!(main_repository(text), expected.map(PathBuf::from), "{text}");
        }
    }
}
