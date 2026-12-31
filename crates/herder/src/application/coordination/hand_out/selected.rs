//! A saved name pins the model, not its login. Apply project and folder rules
//! again on every start; a newly banned model waits rather than being replaced.
use super::{Place, Task, WorkerModels, in_folder, worker_models};

fn allowed_places(
    models: &WorkerModels,
    topic: &str,
    task: &Task,
    folder: Option<&str>,
    name: &str,
) -> Vec<Place> {
    if !worker_models::takes_kind(models, topic, task.kind.as_deref(), name) {
        return vec![];
    }
    let places = worker_models::project_route(models, topic, &[name.to_owned()]);
    let mut places = match folder {
        Some(folder) => in_folder(models, places, folder),
        None => places,
    };
    places.retain(|place| {
        place.members.is_empty()
            && place.model.is_some()
            && !(task.without_gpt && worker_models::gpt(models, place))
    });
    places
}

pub(in crate::application::coordination) fn options(
    models: &WorkerModels,
    topic: &str,
    task: &Task,
    folder: Option<&str>,
) -> Vec<String> {
    models
        .places
        .keys()
        .filter(|name| !allowed_places(models, topic, task, folder, name).is_empty())
        .cloned()
        .collect()
}

pub(in crate::application::coordination) fn route(
    models: &WorkerModels,
    topic: &str,
    task: &Task,
    folder: Option<&str>,
    pinned: bool,
    names: &[String],
) -> Vec<Place> {
    if let Some(name) = task.worker_model.as_deref().filter(|_| pinned) {
        return allowed_places(models, topic, task, folder, name);
    }
    let route = worker_models::project_route(models, topic, names);
    match folder {
        Some(folder) => in_folder(models, route, folder),
        None => route,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn options_and_the_pinned_route_apply_the_same_bans_even_when_urgent() {
        let mut models: WorkerModels = serde_json::from_value(json!({
            "places": {
                "Allowed": {"instance":"local","model":"test/a"},
                "No account": {"instance":"other","model":"other/b"},
                "No model": {"instance":"local","model":"test/c"},
                "Turned off": {"instance":"local","model":"test/d"}
            },
            "off":["Turned off"],
            "accountPlaces":{"team/other":["other"]},
            "projects":{
                "project":{"without":["No model"]},
                "outer":{"folder":"/outer","exceptAccounts":["team/other"]}
            }
        }))
        .unwrap();
        let task = Task {
            worker_model: Some("Allowed".into()),
            urgent: true,
            ..Task::default()
        };
        let folder = Some("/outer/project");
        assert_eq!(options(&models, "project", &task, folder), ["Allowed"]);
        let fallbacks = ["No model".into()];
        let picked = route(&models, "project", &task, folder, true, &fallbacks);
        assert_eq!(picked.len(), 1);
        assert_eq!(picked[0].model.as_deref(), Some("test/a"));
        models.off.push("Allowed".into());
        assert!(route(&models, "project", &task, folder, true, &fallbacks).is_empty());
    }
}
