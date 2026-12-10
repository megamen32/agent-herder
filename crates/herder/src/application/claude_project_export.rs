//! Publish authenticated Claude thread objects as deterministic semantic JSON.
//! After an interrupted exchange, the destination is one complete generation;
//! the private exchange directory can still hold the previous generation.
use serde_json::Value;
use std::path::{Component, Path, PathBuf};

#[cfg(target_os = "linux")]
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::CString,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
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

#[derive(Debug)]
pub struct ExportError {
    pub message: String,
    pub effect: &'static str,
}

/// A terminal authenticated inventory, before validation and publication.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Acquisition {
    pub coordinator: Value,
    pub projects: Vec<Value>,
    /// Includes the coordinator, even if it is also listed by a project.
    pub expected_unique_thread_count: usize,
}

pub fn valid_output_dir(path: &Path) -> bool {
    path.is_absolute()
        && path.file_name().is_some()
        && !path
            .components()
            .any(|component| component == Component::ParentDir)
}

pub fn export(document: &Acquisition, output_dir: &Path) -> Result<ExportResult, ExportError> {
    let mut changed = false;
    let result = if !valid_output_dir(output_dir) {
        Err("invalid output directory".into())
    } else {
        #[cfg(target_os = "linux")]
        {
            plan(document).and_then(|files| publish(&files, output_dir, &mut changed))
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = document;
            Err("atomic Claude project export requires Linux".into())
        }
    };
    result.map_err(|message| ExportError {
        message,
        effect: if changed { "unknown" } else { "none" },
    })
}

#[cfg(target_os = "linux")]
fn pinned_parent(path: &Path, changed: &mut bool) -> io::Result<File> {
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
                    Ok(()) => {
                        *changed = true;
                        dir.sync_all()?;
                    }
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
fn publish(
    files: &Generation,
    output_dir: &Path,
    changed: &mut bool,
) -> Result<ExportResult, String> {
    let io_error = |error: io::Error| error.to_string();
    let parent =
        pinned_parent(output_dir.parent().expect("validated path"), changed).map_err(io_error)?;
    let parent_path = fd_path(&parent);
    let destination = parent_path.join(output_dir.file_name().expect("validated path"));
    // Serialize validation and replacement of exports in this directory.
    if unsafe { libc::flock(parent.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    let previous = match fs::symlink_metadata(&destination) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.to_string()),
        Ok(metadata) if metadata.is_dir() => {
            let existing = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
                .open(&destination)
                .map_err(io_error)?;
            Some(verify_generation(&fd_path(&existing).join("."))?)
        }
        Ok(_) => return Err("output must be a directory, not a symlink or file".into()),
    };
    let flags = if previous.is_some() {
        libc::RENAME_EXCHANGE
    } else {
        libc::RENAME_NOREPLACE
    };

    // A killed process leaves only a private sibling; retries build a fresh candidate.
    let mut stage = tempfile::Builder::new()
        .prefix(".claude-export-")
        .tempdir_in(&parent_path)
        .map_err(io_error)?;
    *changed = true;
    let generation = stage.path().join("generation");
    fs::create_dir(&generation).map_err(io_error)?;
    fs::set_permissions(
        &generation,
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .map_err(io_error)?;
    for (path, value) in &files.documents {
        let target = generation.join(path);
        fs::create_dir_all(target.parent().unwrap()).map_err(io_error)?;
        write_json(&target, value)?;
    }
    let inventory = inventory(&generation, Path::new(""), true)?;
    write_json(
        &generation.join(MARKER),
        &serde_json::json!({"format": FORMAT, "inventory": inventory}),
    )?;
    File::open(&generation)
        .and_then(|dir| dir.sync_all())
        .map_err(io_error)?;
    let stage_dir = File::open(stage.path()).map_err(io_error)?;
    stage_dir.sync_all().map_err(io_error)?;
    parent.sync_all().map_err(io_error)?;

    if let Some(previous) = &previous {
        if !fs::symlink_metadata(&destination)
            .map_err(io_error)?
            .is_dir()
            || verify_generation(&destination)? != *previous
        {
            return Err("destination changed while staging".into());
        }
        if previous == &inventory {
            return Ok(files.result.clone());
        }
    }

    let source = CString::new(generation.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
    let target = CString::new(destination.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
    // Both paths are pinned to the same parent; one rename is the commit point.
    let rename = |from: &CString, to: &CString, flags| {
        if unsafe {
            libc::renameat2(
                libc::AT_FDCWD,
                from.as_ptr(),
                libc::AT_FDCWD,
                to.as_ptr(),
                flags,
            )
        } != 0
        {
            Err(io::Error::last_os_error().to_string())
        } else {
            Ok(())
        }
    };
    // The exchanged generation remains in the private recovery directory.
    stage.disable_cleanup(true);
    if let Err(error) = rename(&source, &target, flags) {
        stage.disable_cleanup(false);
        return Err(error);
    }
    let durable = (|| {
        if let Some(previous) = &previous
            && verify_generation(&generation)? != *previous
        {
            return Err("destination changed while publishing".to_owned());
        }
        stage_dir
            .sync_all()
            .and_then(|()| parent.sync_all())
            .map_err(io_error)
    })();
    if let Err(error) = durable {
        let _ = parent.sync_all();
        let _ = stage_dir.sync_all();
        return Err(format!(
            "publication durability failed: {error}; recovery directory: {}",
            output_dir
                .with_file_name(stage.path().file_name().unwrap())
                .display()
        ));
    }
    if previous.is_none() {
        let _ = fs::remove_dir(stage.path());
    }
    Ok(files.result.clone())
}

#[cfg(target_os = "linux")]
const MARKER: &str = ".herder-claude-export.json";
#[cfg(target_os = "linux")]
const FORMAT: &str = "agent-herder/claude-project-generation/v1";

#[cfg(target_os = "linux")]
fn inventory(root: &Path, path: &Path, sync: bool) -> Result<BTreeMap<String, String>, String> {
    use sha2::{Digest, Sha256};
    let inspect = || -> io::Result<_> {
        let mut entries = BTreeMap::new();
        let dir = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(root.join(path))?;
        for entry in fs::read_dir(fd_path(&dir))? {
            let entry = entry?;
            let relative = path.join(entry.file_name());
            let key = relative
                .to_str()
                .ok_or(io::Error::other("non-UTF-8 export path"))?;
            if key == MARKER {
                continue;
            }
            if entry.file_type()?.is_dir() {
                entries.insert(key.to_owned(), "directory".to_owned());
                entries.extend(inventory(root, &relative, sync).map_err(io::Error::other)?);
            } else {
                let mut file = regular_file(&entry.path())?;
                let mut hash = Sha256::new();
                let mut buffer = [0; 8192];
                loop {
                    let len = file.read(&mut buffer)?;
                    if len == 0 {
                        break;
                    }
                    hash.update(&buffer[..len]);
                }
                entries.insert(
                    key.to_owned(),
                    hash.finalize()
                        .iter()
                        .map(|byte| format!("{byte:02x}"))
                        .collect(),
                );
            }
        }
        if sync {
            dir.sync_all()?;
        }
        Ok(entries)
    };
    inspect().map_err(|error| error.to_string())
}

#[cfg(target_os = "linux")]
fn regular_file(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::MetadataExt;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.nlink() != 1 {
        return Err(io::Error::other("not a regular export file"));
    }
    Ok(file)
}

#[cfg(target_os = "linux")]
fn verify_generation(dir: &Path) -> Result<BTreeMap<String, String>, String> {
    let marker: Value = serde_json::from_reader(
        regular_file(&dir.join(MARKER)).map_err(|_| "destination is not an owned Claude export")?,
    )
    .map_err(|_| "invalid Claude export marker")?;
    let actual = inventory(dir, Path::new(""), false)?;
    if marker != serde_json::json!({"format": FORMAT, "inventory": actual})
        || !actual.contains_key("coordinator.json")
        || !actual.contains_key("manifest.json")
    {
        return Err("destination contains modified or unrelated entries".into());
    }
    Ok(actual)
}

#[cfg(target_os = "linux")]
struct Generation {
    documents: BTreeMap<PathBuf, Value>,
    result: ExportResult,
}

#[cfg(target_os = "linux")]
fn plan(document: &Acquisition) -> Result<Generation, String> {
    fn identity(value: &Value) -> Result<&str, String> {
        value
            .get("uuid")
            .or_else(|| value.get("id"))
            .and_then(Value::as_str)
            .filter(|id| {
                !id.is_empty()
                    && id.trim() == *id
                    && id.len() <= 4096
                    && !id.chars().any(char::is_control)
            })
            .ok_or_else(|| "invalid Claude identity".into())
    }
    let coordinator = &document.coordinator;
    let coordinator_id = identity(coordinator)?;
    let mut grouped = BTreeMap::new();
    let mut unique = BTreeMap::from([(coordinator_id, coordinator)]);
    for project in &document.projects {
        let project_id = identity(project)?;
        let threads = project
            .get("threads")
            .and_then(Value::as_array)
            .ok_or("missing project threads")?;
        let mut references = BTreeSet::new();
        for thread in threads {
            let id = identity(thread)?;
            if let Some(previous) = unique.insert(id, thread)
                && previous != thread
            {
                return Err(format!("conflicting Claude thread identity: {id}"));
            }
            references.insert(id);
        }
        if grouped.insert(project_id, references).is_some() {
            return Err(format!("duplicate Claude project identity: {project_id}"));
        }
    }
    if unique.len() != document.expected_unique_thread_count {
        return Err("Claude acquisition unique thread count mismatch".into());
    }
    let mut files = vec![PathBuf::from("coordinator.json")];
    let mut documents = BTreeMap::from([(files[0].clone(), coordinator.clone())]);
    let mut thread_paths = BTreeMap::from([(coordinator_id, files[0].clone())]);
    let mut thread_names = BTreeMap::new();
    for (id, thread) in unique {
        if id == coordinator_id {
            continue;
        }
        let path =
            PathBuf::from("threads").join(format!("{}.json", unique_name(id, &mut thread_names)));
        files.push(path.clone());
        documents.insert(path.clone(), thread.clone());
        thread_paths.insert(id, path);
    }
    let mut project_manifest = Vec::new();
    let mut project_names = BTreeMap::new();
    for (project_id, threads) in grouped {
        let project_name = unique_name(project_id, &mut project_names);
        let path = PathBuf::from("projects")
            .join(project_name)
            .join("manifest.json");
        let threads: Vec<_> = threads
            .into_iter()
            .map(|id| serde_json::json!({"id": id, "file": thread_paths[id]}))
            .collect();
        documents.insert(
            path.clone(),
            serde_json::json!({"projectId": project_id, "threads": threads}),
        );
        project_manifest.push(serde_json::json!({"id": project_id, "path": path}));
    }
    documents.insert(
        PathBuf::from("manifest.json"),
        serde_json::json!({
            "coordinator": "coordinator.json", "projects": project_manifest
        }),
    );
    Ok(Generation {
        documents,
        result: ExportResult {
            project_id: coordinator["uuid"]
                .as_str()
                .unwrap_or("claude-web")
                .to_owned(),
            thread_count: if coordinator["uuid"].is_string() {
                files.len() - 1
            } else {
                files.len()
            },
            files,
        },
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
    let mut canonical = value.clone();
    canonical.sort_all_objects();
    serde_json::to_writer_pretty(&mut file, &canonical).map_err(|e| e.to_string())?;
    file.write_all(b"\n")
        .and_then(|()| file.sync_all())
        .map_err(|e| e.to_string())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use serde_json::{Value, json};
    use std::{fs, path::Path};

    fn export(document: &Value, path: &Path) -> Result<super::ExportResult, super::ExportError> {
        let acquisition =
            serde_json::from_value(document.clone()).map_err(|error| super::ExportError {
                message: error.to_string(),
                effect: "none",
            })?;
        super::export(&acquisition, path)
    }
    #[test]
    fn claude_export_requires_completion_before_creating_parents() {
        let root = tempfile::tempdir().unwrap();
        let parent = root.path().join("missing");
        let document = json!({"coordinator":{"id":"root"}, "projects":[]});
        assert!(export(&document, &parent.join("export")).is_err());
        assert!(!parent.exists());
    }

    #[test]
    fn claude_export_rejects_foreign_files_even_with_a_manifest() {
        let root = tempfile::tempdir().unwrap();
        let output = root.path().join("export");
        fs::create_dir(&output).unwrap();
        fs::write(output.join("notes.txt"), "keep").unwrap();
        fs::write(
            output.join("manifest.json"),
            r#"{"coordinator":"coordinator.json","projects":[]}"#,
        )
        .unwrap();
        let document =
            json!({"coordinator":{"id":"root"}, "projects":[], "expectedUniqueThreadCount":1});
        assert!(export(&document, &output).is_err());
        assert_eq!(
            fs::read_to_string(output.join("notes.txt")).unwrap(),
            "keep"
        );
    }

    #[test]
    fn claude_export_rejects_conflicting_global_identity() {
        let root = tempfile::tempdir().unwrap();
        let output = root.path().join("export");
        let document = json!({"coordinator":{"id":"root"}, "expectedUniqueThreadCount":2, "projects":[
            {"id":"a", "threads":[{"id":"shared","content":1}]},
            {"id":"b", "threads":[{"id":"shared","content":2}]}
        ]});
        assert!(export(&document, &output).is_err());
        assert!(!output.exists());
    }

    #[test]
    fn claude_export_reports_effect_after_parent_creation() {
        let root = tempfile::tempdir().unwrap();
        let parent = root.path().join("created");
        let document =
            json!({"coordinator":{"id":"root"}, "projects":[], "expectedUniqueThreadCount":1});
        assert_eq!(
            export(&document, &parent.join("x".repeat(256)).join("out"))
                .unwrap_err()
                .effect,
            "unknown"
        );
        assert!(parent.is_dir());
    }

    #[test]
    fn claude_export_collisions_duplicates_and_stale_files() {
        let root = tempfile::tempdir().unwrap();
        let output = root.path().join("export");
        let mut document = json!({"coordinator":{"id":"root"}, "expectedUniqueThreadCount":3, "projects":[
            {"id":"p/q", "threads":[{"id":"a/b","raw":1},{"id":"a_b","raw":2},{"id":"a/b","raw":1}]},
            {"id":"p_q", "threads":[{"id":"a/b","raw":1}]}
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
        ];
        let snapshot = bytes(&first);
        assert_eq!(
            snapshot,
            expected.map(
                |object| format!("{}\n", serde_json::to_string_pretty(object).unwrap())
                    .into_bytes()
            )
        );
        assert_eq!(first.thread_count, 3);
        for project in ["p_q", "p_q~2"] {
            let manifest: Value = serde_json::from_slice(
                &fs::read(output.join("projects").join(project).join("manifest.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(manifest["threads"][0]["file"], "threads/a_b.json");
        }
        assert_eq!(first, export(&document, &output).unwrap());
        assert_eq!(snapshot, bytes(&first));
        document["projects"] = json!([]);
        assert_eq!(export(&document, &output).unwrap_err().effect, "none");
        assert_eq!(snapshot, bytes(&first));
        document["expectedUniqueThreadCount"] = json!(1);
        let last = export(&document, &output).unwrap();
        assert_eq!(last.files.len(), 1);
        assert!(!output.join("projects").exists());
        let rollback = fs::read_dir(root.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(".claude-export-")
            })
            .unwrap()
            .join("generation");
        assert_eq!(
            first
                .files
                .iter()
                .map(|file| fs::read(rollback.join(file)).unwrap())
                .collect::<Vec<_>>(),
            snapshot
        );
    }

    #[test]
    fn claude_export_failed_staging_preserves_publication_and_can_retry() {
        let root = tempfile::tempdir().unwrap();
        let output = root.path().join("export");
        let mut document = json!({"coordinator":{"id":"root","version":1}, "projects":[], "expectedUniqueThreadCount":1});
        export(&document, &output).unwrap();
        document["coordinator"]["version"] = json!(2);
        document["projects"] =
            json!([{"id":"first","threads":[{"id":"ok"}]},{"id":"second","threads":[{}]}]);
        let manifest = fs::read(output.join("manifest.json")).unwrap();
        assert!(export(&document, &output).is_err());
        assert_eq!(fs::read(output.join("manifest.json")).unwrap(), manifest);
        assert_eq!(
            fs::read_to_string(output.join("coordinator.json")).unwrap(),
            "{\n  \"id\": \"root\",\n  \"version\": 1\n}\n"
        );
        assert!(!output.join("projects").exists());
        let interrupted = root.path().join(".claude-export-interrupted/generation");
        fs::create_dir_all(&interrupted).unwrap();
        fs::write(interrupted.join("coordinator.json"), "partial").unwrap();
        document["projects"][1]["threads"] = json!([]);
        document["expectedUniqueThreadCount"] = json!(2);
        export(&document, &output).unwrap();
        assert!(output.join("threads/ok.json").is_file());
        assert!(interrupted.join("coordinator.json").is_file());
        fs::write(output.join("unrelated"), "keep").unwrap();
        assert_eq!(export(&document, &output).unwrap_err().effect, "none");
        assert_eq!(
            fs::read_to_string(output.join("unrelated")).unwrap(),
            "keep"
        );
    }

    #[test]
    fn claude_export_rejects_traversal_and_symlink_ancestors() {
        let root = tempfile::tempdir().unwrap();
        let real = root.path().join("real");
        fs::create_dir(&real).unwrap();
        let alias = root.path().join("alias");
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        let document =
            json!({"coordinator":{"id":"root"}, "projects":[], "expectedUniqueThreadCount":1});
        assert!(export(&document, &alias.join("out")).is_err());
        assert!(export(&document, &real.join("../out")).is_err());
        assert!(export(&document, std::path::Path::new("relative")).is_err());
        assert!(!real.join("out").exists());
    }

    #[test]
    fn exports_coordinator_and_each_raw_thread_idempotently() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("export");
        let document = json!({
            "expectedUniqueThreadCount": 3,
            "coordinator": {"id":"coordinator","messages":[{"role":"user","content":"root"}]},
            "projects": [{"id":"project-1","threads":[
            {"id":"thread/one","messages":[{"role":"assistant","content":"ok"}]},
            {"id":"thread/two","messages":[{"role":"user","content":"next"}]}
            ]}]
        });
        let first = export(&document, &output).unwrap();
        let second = export(&document, &output).unwrap();
        assert_eq!(first, second);
        assert_eq!(first.thread_count, 3);
        assert_eq!(
            fs::read_to_string(output.join("coordinator.json")).unwrap(),
            "{\n  \"id\": \"coordinator\",\n  \"messages\": [\n    {\n      \"content\": \"root\",\n      \"role\": \"user\"\n    }\n  ]\n}\n"
        );
        assert!(output.join("threads/thread_one.json").is_file());
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(
                &fs::read_to_string(output.join("threads/thread_two.json")).unwrap()
            )
            .unwrap()["messages"][0]["content"],
            "next"
        );
    }
}
