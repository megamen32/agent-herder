//! Configuration errors, independent of capacity, quota, and urgency marks.

use super::{Letter, every_name, in_folder, names, steps};
use crate::application::coordination::{
    channel::{self, Size, Task},
    worker_models::{self, Place, WorkerModels, allowed, pick},
};
use serde::Serialize;

pub(in crate::application::coordination) fn configured(
    models: &WorkerModels, topic: &str, task: &Task, size: Size, folder: Option<&str>,
) -> (Vec<String>, Vec<Place>) {
    let names = every_name(models, &steps(models, topic, task), names(models, topic, task, size));
    let route = worker_models::project_route(models, topic, &names);
    let route = match folder {
        Some(folder) => in_folder(models, route, folder),
        None => route,
    };
    (names, route)
}

/// A route is empty before any temporary availability checks. Explain each
/// stage that removed candidates, rather than describing rejected names as
/// missing places or telling the coordinator to mark the item urgent.
pub(in crate::application::coordination) fn empty_reason(
    models: &WorkerModels, topic: &str, task: &Task, size: Size, folder: Option<&str>,
    names: &[String], route: &[Place],
) -> Option<String> {
    if !route.is_empty() { return None; }
    let sized = worker_models::size_names(models, topic, size);
    let project = worker_models::for_item(models, topic, size);
    let kind = worker_models::for_item_kind(models, topic, size, task.kind.as_deref());
    let mut reasons = Vec::new();
    if sized.is_empty() {
        reasons.push(format!("no models in the size {size:?} list"));
    }
    let mut removed_by = |before: &[String], after: &[String], rule: &str| {
        let removed = before.iter().filter(|name| !after.contains(name)).map(String::as_str).collect::<Vec<_>>();
        if !removed.is_empty() { reasons.push(format!("{rule}: {}", removed.join(", "))); }
    };
    let enabled = sized.iter().filter(|name| !models.off.contains(name)).cloned().collect::<Vec<_>>();
    removed_by(&sized, &enabled, "off");
    removed_by(&enabled, &project, &format!("project {topic} without"));
    if let Some(label) = &task.kind {
        removed_by(&project, &kind, &format!("kind {label} without"));
    }
    removed_by(&kind, names, "GPT refused the item (cyber_policy)");
    for name in names {
        let Some(place) = models.places.get(name) else {
            reasons.push(format!("{name}: no configured place"));
            continue;
        };
        let refusals = account_refusals(models, topic, place, folder);
        if refusals.is_empty() {
            reasons.push(format!("{name}: no configured account place"));
        } else {
            reasons.push(format!("{name}: {}", refusals.into_iter().collect::<Vec<_>>().join(", ")));
        }
    }
    Some(format!("No eligible worker for {topic}, size {size:?} — {}.", reasons.join("; ")))
}

fn account_refusals(
    models: &WorkerModels, topic: &str, place: &Place, folder: Option<&str>,
) -> std::collections::BTreeSet<String> {
    let paths = folder.map(|folder| [std::path::PathBuf::from(folder)]);
    let why = |instance: &str, model: Option<&str>| {
        let (project, account) = if let Some(account) = allowed::account(models, instance, model)
            && let Some(project) = allowed::topic_rule(models, topic, &account)
        {
            (project.to_owned(), account)
        } else {
            let refused = allowed::refusal(models, paths.as_ref()?, instance, model)?;
            (refused.project, refused.account)
        };
        let rule = if models.projects[&project].except_accounts.contains(&account) {
            "exceptAccounts"
        } else {
            "onlyAccounts"
        };
        Some(format!("project {project} {rule} excludes {account}"))
    };
    if place.instance.is_empty() {
        place.members.iter().filter_map(|member| why(member, None)).collect()
    } else if let Some(model) = &place.model {
        pick::every(models, model).iter().filter_map(|id| why(&place.instance, Some(id))).collect()
    } else {
        why(&place.instance, None).into_iter().collect()
    }
}

#[derive(Serialize)]
pub(in crate::application::coordination) struct RouteError<'a> {
    pub topic: &'a str,
    pub id: &'a str,
    pub reason: String,
}

impl RouteError<'_> {
    pub(in crate::application::coordination) fn letter(&self) -> Letter {
        let text = format!("Hand-out route error at {}/{}: {}", self.topic, self.id, self.reason);
        Letter {
            topic: self.topic.into(),
            me: "herder-hands-routing".into(),
            to: vec![channel::address::COORDINATOR.into()],
            nonce: format!("route-error-{}", channel::key_hash(&text)),
            text,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn explains_combined_kind_project_and_account_bans_but_not_availability() {
        let models = serde_json::from_value(json!({
            "sizes": {"L": ["A", "B", "C", "D"]},
            "off": ["D"],
            "projects": {"p": {"without": ["C"], "exceptAccounts": ["gpt/pro100"]}},
            "router": {"kinds": {"security": {"without": ["B"]}}},
            "accountPlaces": {"gpt/pro100": ["pro100-dot"]},
            "places": {"A": {"members": ["pro100-dot"]}, "B": {"instance": "oc"}}
        })).unwrap();
        let channel = channel::fold(r#"{"type":"task","id":"a","from":"lead","text":"do","size":"L","state":"open","kind":"security"}"#);
        let task = &channel.tasks["a"];
        let (names, route) = configured(&models, "p", task, Size::L, None);
        let reason = empty_reason(&models, "p", task, Size::L, None, &names, &route).unwrap();
        for part in ["off: D", "project p without: C", "kind security without: B", "A: project p exceptAccounts excludes gpt/pro100"] {
            assert!(reason.contains(part), "{reason}");
        }
        let (names, route) = configured(&models, "other", task, Size::L, None);
        assert_eq!(empty_reason(&models, "other", task, Size::L, None, &names, &route), None);
    }

    #[test]
    fn a_folder_account_rule_can_remove_the_last_mail_member() {
        let models = serde_json::from_value(json!({
            "sizes": {"L": ["Dot"]},
            "projects": {"other": {"folder": "/work/other", "onlyAccounts": ["gpt/maha"]}},
            "accountPlaces": {"gpt/pro100": ["pro100-dot"]},
            "places": {"Dot": {"members": ["pro100-dot"]}}
        })).unwrap();
        let channel = channel::fold(r#"{"type":"task","id":"a","from":"lead","text":"do","size":"L","state":"open"}"#);
        let task = &channel.tasks["a"];
        let (names, route) = configured(&models, "p", task, Size::L, Some("/work/other"));
        let reason = empty_reason(&models, "p", task, Size::L, Some("/work/other"), &names, &route).unwrap();
        assert!(reason.contains("Dot: project other onlyAccounts excludes gpt/pro100"), "{reason}");
    }
}
