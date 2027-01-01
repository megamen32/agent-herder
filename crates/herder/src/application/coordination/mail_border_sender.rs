//! Finds one sender project before considering any account or model restrictions.

use super::{
    super::{
        channel::fold,
        channel_store::ChannelStore,
        worker_models::{allowed, Project, WorkerModels},
    },
    works_in,
};
use std::path::Path;

type Candidate<'a> = (&'a str, &'a Project);

enum Match<'a> {
    None,
    One(Candidate<'a>),
    Ambiguous,
}

fn unique<'a>(mut candidates: impl Iterator<Item = Candidate<'a>>) -> Match<'a> {
    match (candidates.next(), candidates.next()) {
        (None, _) => Match::None,
        (Some(project), None) => Match::One(project),
        _ => Match::Ambiguous,
    }
}

/// A configured checkout is stronger evidence than a matching path component.
fn from_folder<'a>(models: &'a WorkerModels, cwd: &Path) -> Match<'a> {
    let projects = || {
        models
            .projects
            .iter()
            .map(|(topic, project)| (topic.as_str(), project))
    };
    match unique(projects().filter(|(_, project)| {
        project
            .folder
            .as_deref()
            .is_some_and(|folder| cwd.starts_with(folder))
    })) {
        Match::None => {
            unique(projects().filter(|(topic, project)| allowed::holds(topic, project, cwd)))
        }
        found => found,
    }
}

fn from_topic<'a>(models: &'a WorkerModels, topic: &str) -> Match<'a> {
    if let Some((name, project)) = models.projects.get_key_value(topic) {
        return Match::One((name, project));
    }
    unique(
        models
            .projects
            .iter()
            .filter(|(_, project)| project.parts.iter().any(|part| part == topic))
            .map(|(name, project)| (name.as_str(), project)),
    )
}

fn works_in_topic(store: &ChannelStore, topic: &str, me: &str, quoted_me: &str) -> bool {
    store
        .topic_path(topic)
        .and_then(|path| std::fs::read_to_string(path).ok())
        .filter(|raw| raw.contains(quoted_me))
        .is_some_and(|raw| works_in(&fold(&raw), me))
}

pub(super) fn resolve<'a>(
    store: &ChannelStore,
    models: &'a WorkerModels,
    cwd: Option<&str>,
    topic: Option<&str>,
    me: &str,
) -> Option<Candidate<'a>> {
    if let Some(cwd) = cwd.filter(|cwd| !cwd.is_empty()) {
        match from_folder(models, Path::new(cwd)) {
            Match::None => {}
            Match::One(project) => return Some(project),
            Match::Ambiguous => return None,
        }
    }
    if me.is_empty() {
        return None;
    }
    let quoted_me = serde_json::json!(me).to_string();
    // A named destination is only evidence of origin if the sender is
    // actually working there. A cross-project letter need not be sent from it.
    if let Some(topic) = topic.filter(|topic| works_in_topic(store, topic, me, &quoted_me)) {
        match from_topic(models, topic) {
            Match::None => {}
            Match::One(project) => return Some(project),
            Match::Ambiguous => return None,
        }
    }
    let found = unique(models.projects.iter().filter_map(|(name, project)| {
        std::iter::once(name)
            .chain(&project.parts)
            .any(|topic| works_in_topic(store, topic, me, &quoted_me))
            .then_some((name.as_str(), project))
    }));
    match found {
        Match::One(project) => Some(project),
        Match::None | Match::Ambiguous => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn unique_does_not_choose_the_first_of_two_projects() {
        let project = Project::default();
        assert!(matches!(unique(std::iter::empty()), Match::None));
        assert!(matches!(
            unique([("free", &project)].into_iter()),
            Match::One(("free", _))
        ));
        assert!(matches!(
            unique([("films", &project), ("free", &project)].into_iter()),
            Match::Ambiguous
        ));
    }

    #[test]
    fn folder_and_topic_do_not_prefer_a_project_with_bans() {
        let models = serde_json::from_value(json!({"projects": {
            "films": {"without": ["Claude"], "parts": ["shared", "free"]},
            "free": {"folder": "/work/free", "parts": ["shared"]},
        }}))
        .unwrap();
        assert!(matches!(
            from_folder(&models, Path::new("/work/free/src")),
            Match::One(("free", _))
        ));
        assert!(matches!(
            from_folder(&models, Path::new("/other/shared/src")),
            Match::Ambiguous
        ));
        assert!(matches!(
            from_folder(&models, Path::new("/other/films/src")),
            Match::One(("films", _))
        ));
        assert!(matches!(
            from_folder(&models, Path::new("/unrelated")),
            Match::None
        ));
        assert!(matches!(
            from_topic(&models, "free"),
            Match::One(("free", _))
        ));
        assert!(matches!(from_topic(&models, "shared"), Match::Ambiguous));
        assert!(matches!(from_topic(&models, "unrelated"), Match::None));
    }
}
