//! The progress board edits only scheduling settings, never the state or holder.
use super::{
    channel::{
        Channel, Code, GoalLine, GoalState, Outcome, Standing, Task, TaskLine, next_task,
        render_entry, standing, task_key, unmet,
    },
    channel_store::ChannelStore,
    hand_out::{self, Folders, Slots, selected},
    worker_limits,
    worker_models::{self, WorkerModels},
};
use crate::application::automation_jobs::JobRegistry;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::Path;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    model: String,
    urgent: bool,
}

fn can_edit(channel: &Channel, task: &Task, now_ms: i64) -> bool {
    standing(channel, task, now_ms) != Standing::Closed
        && !super::channel::tree::branch(channel, task)
}

fn change(
    channel: &Channel,
    task: &Task,
    settings: &Settings,
    options: &[String],
    now_ms: i64,
) -> Result<(Task, Option<String>), Code> {
    if !can_edit(channel, task, now_ms) {
        return Err("item_settings_read_only");
    }
    if !settings.model.is_empty() && !options.contains(&settings.model) {
        return Err("item_model_not_allowed");
    }
    let line = TaskLine {
        id: task.id.clone(),
        worker_model: Some(settings.model.clone()),
        urgent: Some(settings.urgent),
        goal: GoalLine {
            from: "owner".into(),
            ..GoalLine::default()
        },
        ..TaskLine::default()
    };
    let next = next_task(Some(task), line.clone()).ok_or("task_not_found")?;
    let append = (next != *task).then(|| render_entry(&super::channel::Entry::Task(line)));
    Ok((next, append))
}

fn deferred_checks(task: &Task) -> bool {
    task.goal.note.as_deref().is_some_and(|note| {
        note.starts_with("GitHub compiles its draft PR:")
            || note.starts_with("PR checks are running")
    })
}

struct Inspector<'a> {
    channel: &'a Channel,
    topic: &'a str,
    models: &'a WorkerModels,
    folder: Option<&'a str>,
    folder_exists: bool,
    slots: &'a Slots,
    now_ms: i64,
}

impl Inspector<'_> {
    fn why(&self, task: &Task) -> &'static str {
        match standing(self.channel, task, self.now_ms) {
            Standing::Closed => "closed",
            Standing::After => "dependency",
            Standing::Later if deferred_checks(task) => "checks",
            Standing::Later => "due",
            Standing::Held if self.slots.only_waits(self.topic, task) => {
                if super::channel::waited_for(self.channel, &task.id) {
                    "merge"
                } else {
                    "checks"
                }
            }
            Standing::Held => "running",
            Standing::Asked => "offered",
            Standing::Waits if task.needs_owner => "owner",
            Standing::Waits => "blocked",
            Standing::Branch | Standing::Decide => "planning",
            Standing::Free => {
                if self
                    .models
                    .projects
                    .get(self.topic)
                    .is_some_and(|project| !project.hand_out)
                {
                    return "disabled";
                }
                let Some(size) = task.size else {
                    return "no_size";
                };
                if !self.folder_exists {
                    return "folder";
                }
                let names = hand_out::every_name(
                    self.models,
                    &hand_out::steps(self.models, self.topic, task),
                    hand_out::names(self.models, self.topic, task, size),
                );
                let route = selected::route(
                    self.models,
                    self.topic,
                    task,
                    self.folder,
                    task.worker_model.is_some(),
                    &names,
                );
                if route.is_empty() {
                    return "no_model";
                }
                let Some(open) = self.slots.fitting(route.clone(), self.models, true) else {
                    return "accounts";
                };
                if self.slots.fitting(route, self.models, task.urgent).is_none() {
                    return if self.slots.past_mark(&open) {
                        "time_mark"
                    } else {
                        "accounts"
                    };
                }
                "queue"
            }
        }
    }

    fn describe(&self, task: &Task) -> Value {
        let editable = can_edit(self.channel, task, self.now_ms);
        let options = if editable {
            selected::options(self.models, self.topic, task, self.folder)
        } else {
            vec![]
        };
        json!({"inspector":{
            "size":task.size, "model":task.worker_model, "urgent":task.urgent, "models":options,
            "running":task.goal.state == GoalState::Active, "editable":editable, "due":task.due,
            "reason":self.why(task),
            "dependencies":unmet(self.channel, task).iter().map(|t| t.title.as_deref().unwrap_or(&t.id)).collect::<Vec<_>>(),
        }})
    }
}

pub(super) fn read(
    store: &ChannelStore,
    topic: &str,
    id: &str,
    jobs: Option<&JobRegistry>,
    now_ms: i64,
) -> Result<Value, Code> {
    let path = store.topic_path(topic).ok_or("invalid_topic")?;
    let channel = store.read(&path).map_err(|_| "coordination_unavailable")?;
    let task = channel.tasks.get(&task_key(id)).ok_or("task_not_found")?;
    let (models, _) = worker_models::file::read(store);
    let (models, limits) = worker_limits::for_start(store, models, now_ms / 1000);
    let mut slots = Slots::read(&models, limits, store, jobs, now_ms)
        .map_err(|_| "coordination_unavailable")?;
    slots
        .read_refused(jobs, &models, now_ms)
        .map_err(|_| "coordination_unavailable")?;
    let folders = Folders::default();
    let folder = folders.find(&models, topic, task.cwd.as_deref());
    let folder_exists = folder.is_some_and(|p| Path::new(p).is_dir());
    Ok(Inspector {
        channel: &channel,
        topic,
        models: &models,
        folder,
        folder_exists,
        slots: &slots,
        now_ms,
    }
    .describe(task))
}

/// Only the owner-authenticated HTTP panel calls this; MCP cannot change it.
pub fn save(
    store: &ChannelStore,
    topic: &str,
    id: &str,
    settings: Settings,
    now_ms: i64,
) -> Result<Value, Code> {
    let path = store.topic_path(topic).ok_or("invalid_topic")?;
    let folders = Folders::default();
    let (models, error) = worker_models::file::read(store);
    if error.is_some() && !settings.model.is_empty() {
        return Err("item_models_unavailable");
    }
    let key = task_key(id);
    store.transact(&path, |channel| {
        let changed = channel.tasks.get(&key).ok_or("task_not_found").and_then(|task| {
            let folder = folders.find(&models, topic, task.cwd.as_deref());
            let options = selected::options(&models, topic, task, folder);
            change(channel, task, &settings, &options, now_ms)
        });
        match changed {
            Ok((task, line)) => Outcome {
                result: Ok(json!({"saved":true,"model":task.worker_model,"urgent":task.urgent,"running":task.goal.state == GoalState::Active})),
                line,
            },
            Err(code) => Outcome { result: Err(code), line: None },
        }
    }).map_err(|_| "coordination_unavailable")?
}

/// An open item with its size also says which models to give it to, where they
/// can be started and in which folder.
pub(super) fn with_models(folders: &hand_out::Folders, mut value: Value, models: &WorkerModels, topic: &str, task: &Task, slots: &hand_out::Slots) -> Value {
    if let Some(size) = task.size.filter(|_| task.goal.state.open() || task.native_only) {
        let names = hand_out::every_name(models, &hand_out::steps(models, topic, task), hand_out::names(models, topic, task, size));
        let pinned = task.worker_model.is_some();
        let names = task.worker_model.as_ref().map_or(names, |model| vec![model.clone()]);
        value["models"] = json!(names);
        let folder = folders.find(models, topic, task.cwd.as_deref());
        let route = selected::route(models, topic, task, folder, pinned, &names);
        let plan = slots.plan(models, topic, size, &names, hand_out::RouteContext {
            planner: task.native_only, urgent: task.urgent, folder,
        });
        // The workflow uses `route` for permission after classification of an
        // existing reservation; `modelChoice` is the live admission preview.
        value["route"] = json!(route);
        value["modelChoice"] = json!(plan);
        value["folder"] = json!(folder);
        let enabled = models.projects.get(topic).is_none_or(|p| p.hand_out);
        value["handOut"] = json!(enabled);
        let has_route = if pinned { !route.is_empty() } else { !plan.levels.is_empty() };
        let available = if pinned {
            slots.fitting(route, models, task.urgent)
        } else {
            slots.select(plan.route, || route)
        };
        if task.native_only {
            value["availableRoute"] = json!(available.as_deref().unwrap_or_default());
        }
        if value["standing"] == "free" {
            let exists = folder.is_some_and(|path| std::path::Path::new(path).is_dir());
            if task.without_gpt && !has_route && enabled {
                value["notStarted"] = json!("GPT refused it (cyber_policy); it waits for a model that is not GPT.");
            } else if let Some(reason) = hand_out::reason(enabled, folder, exists, has_route) {
                value["notStarted"] = json!(reason);
            } else if available.is_none() {
                value["notStarted"] = json!("The accounts on this route are at the time mark of their week, at their own number of items, or have nearly used their short window. It begins by itself when the mark moves on; urgent: true begins it now.");
            }
        }
    }
    value
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::coordination::channel::fold;

    #[test]
    fn settings_only_change_model_and_urgent_and_are_idempotent() {
        let file = r#"{"type":"task","id":"i","from":"filer","text":"Work","state":"active","assignee":"worker","note":"in progress","at":"2026-01-01"}"#;
        let channel = fold(file);
        let task = &channel.tasks["i"];
        let settings = Settings {
            model: "Wanted".into(),
            urgent: true,
        };
        let allowed = vec!["Wanted".into()];
        assert_eq!(
            change(&channel, task, &settings, &[], 0),
            Err("item_model_not_allowed")
        );
        let (after, line) = change(&channel, task, &settings, &allowed, 0).unwrap();
        assert_eq!(
            after,
            Task {
                worker_model: Some("Wanted".into()),
                urgent: true,
                ..task.clone()
            }
        );
        let saved = fold(&format!("{file}\n{}", line.unwrap()));
        assert_eq!(saved.tasks["i"], after);
        assert!(
            change(&saved, &after, &settings, &allowed, 0)
                .unwrap()
                .1
                .is_none()
        );
        let reset = Settings {
            model: String::new(),
            urgent: false,
        };
        assert_eq!(
            change(&saved, &after, &reset, &allowed, 0).unwrap().0,
            *task
        );
    }

    #[test]
    fn the_inspector_distinguishes_a_dependency_from_checks_and_a_date() {
        let channel = fold(concat!(
            r#"{"type":"task","id":"a","from":"filer","text":"A","title":"Подготовка"}"#,
            "\n",
            r#"{"type":"task","id":"b","from":"filer","text":"B","after":["a"]}"#,
            "\n",
            r#"{"type":"task","id":"c","from":"filer","text":"C","due":"2026-02-01","note":"GitHub compiles its draft PR: x"}"#,
            "\n",
            r#"{"type":"task","id":"d","from":"filer","text":"D","due":"2026-02-01"}"#,
        ));
        let inspector = Inspector {
            channel: &channel,
            topic: "t",
            models: &WorkerModels::default(),
            folder: None,
            folder_exists: false,
            slots: &Slots::default(),
            now_ms: 0,
        };
        let describe_item = |id: &str| inspector.describe(&channel.tasks[id]);
        let b = describe_item("b");
        assert_eq!(b["inspector"]["reason"], "dependency");
        assert_eq!(b["inspector"]["dependencies"], json!(["Подготовка"]));
        assert_eq!(describe_item("c")["inspector"]["reason"], "checks");
        assert_eq!(describe_item("d")["inspector"]["reason"], "due");
    }
}
