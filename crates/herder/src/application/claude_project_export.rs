use serde_json::Value;
use std::path::{Component, Path, PathBuf};

#[cfg(target_os = "linux")]
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::CString,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::{
        fd::AsRawFd,
        unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    },
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportResult {
    pub project_id: String,
    pub thread_count: usize,
    pub files: Vec<PathBuf>,
}

pub fn valid_output_dir(path: &Path) -> bool {
    path.is_absolute()
        && path.file_name().is_some()
        && !path
            .components()
            .any(|component| component == Component::ParentDir)
}

pub fn export(document: &Value, output_dir: &Path) -> Result<ExportResult, String> {
    if !valid_output_dir(output_dir) {
        return Err("invalid output directory".into());
    }
    #[cfg(target_os = "linux")]
    return publish(document, output_dir);
    #[cfg(not(target_os = "linux"))]
    {
        let _ = document;
        Err("atomic Claude project export requires Linux".into())
    }
}

#[cfg(target_os = "linux")]
fn pinned_parent(path: &Path) -> io::Result<File> {
    let mut dir = File::open("/")?;
    for component in path.components() {
        let Component::Normal(name) = component else {
            continue;
        };
        let child = fd_path(&dir).join(name);
        let open = || {
            OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
                .open(&child)
        };
        dir = match open() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                match fs::create_dir(&child) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(error) => return Err(error),
                }
                open()?
            }
            result => result?,
        };
    }
    Ok(dir)
}

#[cfg(target_os = "linux")]
fn fd_path(dir: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()))
}

#[cfg(target_os = "linux")]
fn publish(document: &Value, output_dir: &Path) -> Result<ExportResult, String> {
    let io_error = |error: io::Error| error.to_string();
    let parent = pinned_parent(output_dir.parent().expect("validated path")).map_err(io_error)?;
    let parent_path = fd_path(&parent);
    let destination = parent_path.join(output_dir.file_name().expect("validated path"));
    // Serialize validation and replacement of exports in this directory.
    if unsafe { libc::flock(parent.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    let flags = match fs::symlink_metadata(&destination) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => libc::RENAME_NOREPLACE,
        Err(error) => return Err(error.to_string()),
        Ok(metadata) if metadata.is_dir() => {
            let existing = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
                .open(&destination)
                .map_err(io_error)?;
            let existing = fd_path(&existing);
            if fs::read_dir(&existing).map_err(io_error)?.next().is_some() {
                let marker = OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                    .open(existing.join("manifest.json"));
                let valid = marker
                    .ok()
                    .filter(|file| file.metadata().is_ok_and(|m| m.is_file()))
                    .and_then(|file| serde_json::from_reader::<_, Value>(file).ok())
                    .is_some_and(|value| {
                        value["coordinator"] == "coordinator.json" && value["projects"].is_array()
                    });
                if !valid {
                    return Err("output directory is not empty or a Claude project export".into());
                }
            }
            libc::RENAME_EXCHANGE
        }
        Ok(_) => return Err("output must be a directory, not a symlink or file".into()),
    };

    // A killed process leaves only a private sibling; retries build a fresh candidate.
    let stage = tempfile::Builder::new()
        .prefix(".claude-export-")
        .tempdir_in(&parent_path)
        .map_err(io_error)?;
    let generation = stage.path().join("generation");
    fs::create_dir(&generation).map_err(io_error)?;
    fs::set_permissions(
        &generation,
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .map_err(io_error)?;
    let result = write_generation(document, &generation)?;

    let source = CString::new(generation.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
    let target = CString::new(destination.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
    // Both paths are pinned to the same parent; one rename is the commit point.
    if unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            source.as_ptr(),
            libc::AT_FDCWD,
            target.as_ptr(),
            flags,
        )
    } != 0
    {
        return Err(io::Error::last_os_error().to_string());
    }
    Ok(result)
}

#[cfg(target_os = "linux")]
fn write_generation(document: &Value, output_dir: &Path) -> Result<ExportResult, String> {
    let object = document.as_object().ok_or("invalid Claude Web export")?;
    let coordinator = object.get("coordinator").ok_or("missing coordinator")?;
    let projects = object
        .get("projects")
        .and_then(Value::as_array)
        .ok_or("missing projects")?;
    let mut grouped = BTreeMap::<_, Vec<_>>::new();
    for project in projects {
        let project_id = project
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("unknown-project");
        let threads = project
            .get("threads")
            .and_then(Value::as_array)
            .ok_or("missing project threads")?;
        grouped.entry(project_id).or_default().extend(threads);
    }
    write_json(&output_dir.join("coordinator.json"), coordinator)?;
    let mut files = vec![PathBuf::from("coordinator.json")];
    let mut thread_count = 1;
    let mut project_manifest = Vec::new();
    let mut project_names = BTreeMap::new();
    for (project_id, threads) in grouped {
        let project_name = unique_name(project_id, &mut project_names);
        let threads_dir = output_dir
            .join("projects")
            .join(&project_name)
            .join("threads");
        std::fs::create_dir_all(&threads_dir).map_err(|e| e.to_string())?;
        let mut thread_manifest = Vec::new();
        let mut seen = BTreeSet::new();
        let mut thread_names = BTreeMap::new();
        for thread in threads {
            let id = thread
                .get("id")
                .and_then(Value::as_str)
                .ok_or("missing thread id")?;
            if !seen.insert(id) {
                continue;
            }
            let file = format!("{}.json", unique_name(id, &mut thread_names));
            write_json(&threads_dir.join(&file), thread)?;
            let relative = PathBuf::from("projects")
                .join(&project_name)
                .join("threads")
                .join(&file);
            files.push(relative.clone());
            thread_manifest.push(serde_json::json!({"id": id, "file": relative}));
            thread_count += 1;
        }
        write_json(
            &output_dir
                .join("projects")
                .join(&project_name)
                .join("manifest.json"),
            &serde_json::json!({"projectId": project_id, "threads": thread_manifest}),
        )?;
        project_manifest.push(serde_json::json!({"id": project_id, "path": PathBuf::from("projects").join(&project_name).join("manifest.json")}));
    }
    write_json(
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

#[cfg(target_os = "linux")]
fn unique_name(value: &str, names: &mut BTreeMap<String, usize>) -> String {
    let name: String = value
        .chars()
        .take(180)
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let name = name.trim_matches('.');
    let name = if name.is_empty() { "thread" } else { name };
    let count = names.entry(name.into()).or_default();
    *count += 1;
    // `~` cannot occur in a sanitized stem, including user-supplied lookalikes.
    if *count == 1 {
        name.into()
    } else {
        format!("{name}~{count}")
    }
}

#[cfg(target_os = "linux")]
fn write_json(path: &Path, value: &Value) -> Result<(), String> {
    let mut file = File::create_new(path).map_err(|e| e.to_string())?;
    serde_json::to_writer_pretty(&mut file, value).map_err(|e| e.to_string())?;
    file.write_all(b"\n").map_err(|e| e.to_string())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::export;
    use serde_json::json;
    use std::fs;

    #[test]
    fn claude_export_collisions_duplicates_and_stale_files() {
        let root = tempfile::tempdir().unwrap();
        let output = root.path().join("export");
        let mut document = json!({"coordinator":{}, "projects":[
            {"id":"p/q", "threads":[{"id":"a/b","raw":1},{"id":"a_b","raw":2},{"id":"a/b","raw":3}]},
            {"id":"p_q", "threads":[{"id":"a/b","raw":4}]}
        ]});
        let first = export(&document, &output).unwrap();
        let bytes = |result: &super::ExportResult| {
            result
                .files
                .iter()
                .map(|file| fs::read(output.join(file)).unwrap())
                .collect::<Vec<_>>()
        };
        let expected = [
            &document["coordinator"],
            &document["projects"][0]["threads"][0],
            &document["projects"][0]["threads"][1],
            &document["projects"][1]["threads"][0],
        ];
        let snapshot = bytes(&first);
        assert_eq!(
            snapshot,
            expected.map(
                |object| format!("{}\n", serde_json::to_string_pretty(object).unwrap())
                    .into_bytes()
            )
        );
        assert_eq!(first.thread_count, 4);
        assert_eq!(first, export(&document, &output).unwrap());
        assert_eq!(snapshot, bytes(&first));
        document["projects"] = json!([]);
        let last = export(&document, &output).unwrap();
        assert_eq!(last.files.len(), 1);
        assert!(!output.join("projects").exists());
    }

    #[test]
    fn claude_export_failed_staging_preserves_publication_and_can_retry() {
        let root = tempfile::tempdir().unwrap();
        let output = root.path().join("export");
        let mut document = json!({"coordinator":{"version":1}, "projects":[]});
        export(&document, &output).unwrap();
        document["coordinator"]["version"] = json!(2);
        document["projects"] =
            json!([{"id":"first","threads":[{"id":"ok"}]},{"id":"second","threads":[{}]}]);
        let manifest = fs::read(output.join("manifest.json")).unwrap();
        assert!(export(&document, &output).is_err());
        assert_eq!(fs::read(output.join("manifest.json")).unwrap(), manifest);
        assert_eq!(
            fs::read_to_string(output.join("coordinator.json")).unwrap(),
            "{\n  \"version\": 1\n}\n"
        );
        assert!(!output.join("projects").exists());
        let interrupted = root.path().join(".claude-export-interrupted/generation");
        fs::create_dir_all(&interrupted).unwrap();
        fs::write(interrupted.join("coordinator.json"), "partial").unwrap();
        document["projects"][1]["threads"] = json!([]);
        export(&document, &output).unwrap();
        assert!(output.join("projects/first/threads/ok.json").is_file());
    }

    #[test]
    fn claude_export_rejects_traversal_and_symlink_ancestors() {
        let root = tempfile::tempdir().unwrap();
        let real = root.path().join("real");
        fs::create_dir(&real).unwrap();
        let alias = root.path().join("alias");
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        let document = json!({"coordinator":{}, "projects":[]});
        assert!(export(&document, &alias.join("out")).is_err());
        assert!(export(&document, &real.join("../out")).is_err());
        assert!(export(&document, std::path::Path::new("relative")).is_err());
        assert!(!real.join("out").exists());
    }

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
