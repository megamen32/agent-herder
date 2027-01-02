//! Pure shared hand-out route ordering and native-only filtering.
use super::{worker_models, Place, Task, WorkerModels};

/// Head members take the item first, then the allowed ladder steps and the other names.
pub(in crate::application::coordination) fn every_name(
    models: &WorkerModels,
    steps: &[String],
    usual: Vec<String>,
) -> Vec<String> {
    let head = usual
        .iter()
        .take_while(|name| {
            models
                .places
                .get(*name)
                .is_some_and(|place| !place.members.is_empty())
        })
        .count();
    let (members, rest) = usual.split_at(head);
    members
        .iter()
        .chain(steps)
        .chain(rest.iter().filter(|name| !steps.contains(name)))
        .cloned()
        .collect()
}

/// The same project policy serves the automatic and the reserve routes.
pub(in crate::application::coordination) fn route_for(
    models: &WorkerModels,
    topic: &str,
    task: &Task,
    names: &[String],
) -> Vec<Place> {
    let mut route = worker_models::project_route(models, topic, names);
    if task.native_only {
        route.retain(|place| place.members.is_empty());
    }
    skip_returned_member(route, task.returned_by.as_deref())
}

/// Pure: remove the member who returned an item while keeping every other route place.
pub(super) fn skip_returned_member(route: Vec<Place>, returned_by: Option<&str>) -> Vec<Place> {
    let Some(returned_by) = returned_by else {
        return route;
    };
    route
        .into_iter()
        .filter_map(|mut place| {
            if place.members.is_empty() {
                return Some(place);
            }
            place.members.retain(|member| member != returned_by);
            (!place.members.is_empty()).then_some(place)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(instance: &str, model: &str) -> Place {
        Place {
            instance: instance.into(),
            model: Some(model.into()),
            members: vec![],
        }
    }

    fn members(names: &[&str]) -> Place {
        Place {
            instance: String::new(),
            model: None,
            members: names.iter().map(|name| (*name).into()).collect(),
        }
    }

    #[test]
    fn native_only_route_uses_allowed_models_without_members() {
        let models = WorkerModels {
            places: [
                ("Dots".into(), members(&["author", "other"])),
                ("GLM".into(), model("worker", "glm")),
            ].into(),
            ..WorkerModels::default()
        };
        let names = ["Dots".into(), "GLM".into()];
        let task = Task { returned_by: Some("author".into()), ..Task::default() };

        assert_eq!(route_for(&models, "p", &task, &names),
            vec![members(&["other"]), model("worker", "glm")]);
        let native = Task { native_only: true, ..task };
        assert_eq!(route_for(&models, "p", &native, &names), vec![model("worker", "glm")]);
    }

    #[test]
    fn returned_member_is_skipped_when_another_route_place_is_free() {
        let route = vec![members(&["author", "other"]), model("worker", "glm")];

        let chosen = skip_returned_member(route, Some("author"));

        assert_eq!(chosen, vec![members(&["other"]), model("worker", "glm")]);
    }

    #[test]
    fn a_route_without_a_returned_member_stays_unchanged() {
        let route = vec![members(&["author"]), model("worker", "glm")];

        assert_eq!(skip_returned_member(route.clone(), None), route);
        assert_eq!(skip_returned_member(route.clone(), Some("unknown")), route);
    }
}
