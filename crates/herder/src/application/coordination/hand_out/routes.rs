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
pub(in crate::application::coordination) fn route(
    models: &WorkerModels,
    topic: &str,
    task: &Task,
    names: &[String],
) -> Vec<Place> {
    let mut route = worker_models::project_route(models, topic, names);
    if task.native_only {
        route.retain(|place| place.members.is_empty());
    }
    route
}
