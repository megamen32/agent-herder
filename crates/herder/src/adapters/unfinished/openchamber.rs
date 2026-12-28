//! OpenChamber keeps one to-do list for a whole project in
//! `projects/<identity>/context.json`; the folder of the project is in its settings.
//! The goal of a session is in OpenCode's store and is read there.
use super::{Read, sqlite};
use crate::domain::unfinished::{Evidence, Todo, project};
use serde_json::Value;
use std::{io::ErrorKind, path::Path};

pub fn project_folders() -> Vec<String> {
    let Some(home) = std::env::home_dir() else { return vec![] };
    let settings = json(&home.join(".config/openchamber/settings.json")).unwrap_or_default();
    settings["projects"].as_array().into_iter().flatten()
        .filter_map(|p| p["path"].as_str()).map(str::to_owned).collect()
}

pub(super) fn read(config: &Path) -> Read {
    let lists = config.join("projects");
    let folders = match std::fs::read_dir(&lists) {
        Ok(entries) => entries.filter_map(|e| e.ok()?.file_name().into_string().ok()).collect::<Vec<_>>(),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(sqlite::unreadable(e)),
    };
    let settings = json(&config.join("settings.json"))?;
    let identities = json(&config.join("project-identities.json"))?;
    let mut found = Vec::new();
    for id in folders {
        let context = json(&lists.join(&id).join("context.json"))?;
        let cwd = folder(&id, &settings, &identities);
        found.push(list(id, cwd, &context));
    }
    Ok(found)
}

/// A JSON file, or null when there is none.
fn json(path: &Path) -> Result<Value, &'static str> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(sqlite::unreadable),
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(Value::Null),
        Err(e) => Err(sqlite::unreadable(e)),
    }
}

/// The folder of a list: a git project is stored under its identity, any other under its
/// own id. The first of several checkouts of one repository wins.
fn folder(id: &str, settings: &Value, identities: &Value) -> Option<String> {
    let projects = settings["projects"].as_array()?;
    projects
        .iter()
        .find(|p| {
            let own = p["id"].as_str().unwrap_or_default();
            own == id || identities["projects"][own]["identity"]["id"] == id
        })
        .and_then(|p| p["path"].as_str())
        .map(str::to_owned)
}

/// OpenChamber stores no time of a completion, so the latest new item is the last movement.
fn list(id: String, cwd: Option<String>, context: &Value) -> Evidence {
    let todos = context["todos"].as_array().map(Vec::as_slice).unwrap_or_default();
    let name = cwd.as_deref().and_then(project).unwrap_or_else(|| id.clone());
    Evidence {
        title: format!("{name}: project to-do list"),
        moved_at_ms: todos.iter().filter_map(|t| t["createdAt"].as_i64()).max().unwrap_or(0),
        todos: todos
            .iter()
            .map(|t| Todo {
                text: t["text"].as_str().unwrap_or_default().into(),
                status: if t["completed"] == true { "completed" } else { "pending" }.into(),
            })
            .collect(),
        id,
        cwd,
        goal: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_list_belongs_to_the_first_folder_of_its_repository() {
        let settings = json!({"projects": [
            {"id": "path_home", "path": "/home/x"}, {"id": "path_a", "path": "/work/shop"},
            {"id": "path_b", "path": "/tmp/shop-audit"}]});
        let git = json!({"identity": {"id": "git_1"}});
        let identities = json!({"projects": {"path_a": git, "path_b": git}});
        for (id, expected) in [("git_1", Some("/work/shop")), ("path_home", Some("/home/x")), ("git_2", None)] {
            assert_eq!(folder(id, &settings, &identities).as_deref(), expected, "{id}");
        }
        assert_eq!(folder("git_1", &Value::Null, &Value::Null), None);
    }

    #[test]
    fn the_latest_new_item_dates_the_list() {
        let context = json!({"todos": [
            {"text": "a", "completed": true, "createdAt": 5}, {"text": "b", "completed": false, "createdAt": 3}]});
        let found = list("git_1".into(), Some("/work/shop".into()), &context);
        assert_eq!((found.title.as_str(), found.moved_at_ms), ("shop: project to-do list", 5));
        let statuses: Vec<_> = found.todos.iter().map(|t| t.status.as_str()).collect();
        assert_eq!(statuses, ["completed", "pending"]);
        assert_eq!(list("git_2".into(), None, &Value::Null).todos, []);
    }
}
