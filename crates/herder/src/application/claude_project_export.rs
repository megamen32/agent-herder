use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportResult {
    pub project_id: String,
    pub thread_count: usize,
    pub files: Vec<PathBuf>,
}

pub fn valid_output_dir(path: &Path) -> bool {
    path.is_absolute()
        && !path
            .components()
            .any(|component| component == std::path::Component::ParentDir)
}

pub fn export(document: &Value, output_dir: &Path) -> Result<ExportResult, String> {
    let object = document.as_object().ok_or("invalid Claude Web export")?;
    let coordinator = object.get("coordinator").ok_or("missing coordinator")?;
    let projects = object
        .get("projects")
        .and_then(Value::as_array)
        .ok_or("missing projects")?;
    std::fs::create_dir_all(output_dir).map_err(|e| e.to_string())?;
    atomic_json(&output_dir.join("coordinator.json"), coordinator)?;
    let mut files = vec![PathBuf::from("coordinator.json")];
    let mut thread_count = 1;
    let mut project_manifest = Vec::new();
    for project in projects {
        let project_id = project
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("unknown-project");
        let project_name = safe_name(project_id);
        let threads_dir = output_dir
            .join("projects")
            .join(&project_name)
            .join("threads");
        std::fs::create_dir_all(&threads_dir).map_err(|e| e.to_string())?;
        let mut thread_manifest = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        for thread in project
            .get("threads")
            .and_then(Value::as_array)
            .ok_or("missing project threads")?
        {
            let id = thread
                .get("id")
                .and_then(Value::as_str)
                .ok_or("missing thread id")?;
            if !seen.insert(id.to_owned()) {
                continue;
            }
            let file = format!("{}.json", safe_name(id));
            atomic_json(&threads_dir.join(&file), thread)?;
            let relative = PathBuf::from("projects")
                .join(&project_name)
                .join("threads")
                .join(&file);
            files.push(relative.clone());
            thread_manifest.push(serde_json::json!({"id": id, "file": relative}));
            thread_count += 1;
        }
        atomic_json(
            &output_dir
                .join("projects")
                .join(&project_name)
                .join("manifest.json"),
            &serde_json::json!({"projectId": project_id, "threads": thread_manifest}),
        )?;
        project_manifest.push(serde_json::json!({"id": project_id, "path": PathBuf::from("projects").join(&project_name).join("manifest.json")}));
    }
    atomic_json(
        &output_dir.join("manifest.json"),
        &serde_json::json!({
            "coordinator": "coordinator.json", "projects": project_manifest
        }),
    )?;
    Ok(ExportResult {
        project_id: "claude-web".to_string(),
        thread_count,
        files,
    })
}

fn safe_name(value: &str) -> String {
    let name: String = value
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let name = name.trim_matches('.');
    if name.is_empty() {
        "thread".into()
    } else {
        name.into()
    }
}

fn atomic_json(path: &Path, value: &Value) -> Result<(), String> {
    let parent = path.parent().ok_or("export path has no parent")?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
    let mut bytes = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    std::io::Write::write_all(&mut temporary, &bytes).map_err(|e| e.to_string())?;
    std::fs::rename(temporary.path(), path).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::export;
    use serde_json::json;
    use std::fs;

    #[test]
    fn exports_coordinator_and_each_raw_thread_idempotently() {
        let dir = tempfile::tempdir().unwrap();
        let document = json!({
            "coordinator": {"id":"coordinator","messages":[{"role":"user","content":"root"}]},
            "projects": [{"id":"project-1","threads":[
            {"id":"thread/one","messages":[{"role":"assistant","content":"ok"}]},
            {"id":"thread/two","messages":[{"role":"user","content":"next"}]}
            ]}]
        });
        let first = export(&document, dir.path()).unwrap();
        let second = export(&document, dir.path()).unwrap();
        assert_eq!(first, second);
        assert_eq!(first.thread_count, 3);
        assert_eq!(
            fs::read_to_string(dir.path().join("coordinator.json")).unwrap(),
            "{\n  \"id\": \"coordinator\",\n  \"messages\": [\n    {\n      \"content\": \"root\",\n      \"role\": \"user\"\n    }\n  ]\n}\n"
        );
        assert!(
            dir.path()
                .join("projects/project-1/threads/thread_one.json")
                .is_file()
        );
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(
                &fs::read_to_string(
                    dir.path()
                        .join("projects/project-1/threads/thread_two.json")
                )
                .unwrap()
            )
            .unwrap()["messages"][0]["content"],
            "next"
        );
    }
}
