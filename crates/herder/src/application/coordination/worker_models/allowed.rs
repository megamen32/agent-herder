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

pub(super) fn service(account: &str) -> &str {
    account.split_once('/').map_or(account, |(service, _)| service)
}

/// The names of one service limit only that service: `gpt/pro100` says
/// nothing about Claude.
fn permits(project: &Project, account: &str) -> bool {
    let allowed = &project.only_accounts;
    if project.except_accounts.iter().any(|name| name == account) { return false; }
    allowed.iter().any(|name| name == account) || !allowed.iter().any(|name| service(name) == service(account))
}

fn called(topic: &str, project: &Project, name: &str) -> bool {
    topic == name || project.parts.iter().any(|part| part == name)
}

fn holds(topic: &str, project: &Project, path: &Path) -> bool {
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

/// Whether any project could refuse a session of this instance. If not, nobody
/// has to ask the adapter where the session works.
pub fn concerns(models: &WorkerModels, instance: &str) -> bool {
    models.account_places.iter()
        .filter(|(_, places)| places.iter().any(|place| begins(place, instance)))
        .map(|(account, _)| service(account))
        .any(|service| models.projects.values().any(|project| project.only_accounts.iter().chain(&project.except_accounts).any(|name| self::service(name) == service)))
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

    #[test]
    fn a_part_belongs_to_the_project_with_the_rule() {
        let set = models();
        for (path, expected) in [("/w/film_tools", vec!["video_watching"]), ("/srv/films/x", vec!["video_watching"]), ("/srv/free", vec![]), ("/w", vec![])] {
            assert_eq!(owners(&set, &[path.into()]), expected, "{path}");
        }
    }

    #[test]
    fn only_an_instance_that_can_be_refused_is_looked_up() {
        let set = models();
        for (instance, expected) in [("codex", true), ("oc", true), ("claude-code", false), ("unknown", false)] {
            assert_eq!(concerns(&set, instance), expected, "{instance}");
        }
        assert!(!concerns(&WorkerModels::default(), "codex"));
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
