//! Reversible, local installation. The entire journal is published before
//! the first edit. Each file can then be at either its before or after value.
use super::{PROFILES, home};
use crate::{adapters::opencode::memory_brief, application::coordination::memory_files};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    env,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct Snapshot {
    text: String,
    mode: u32,
}

#[derive(Debug, Deserialize, Serialize)]
struct Edit {
    path: PathBuf,
    before: Option<Snapshot>,
    after: Snapshot,
}

#[derive(Debug, Eq, PartialEq)]
enum Action {
    Already,
    Publish,
    Conflict,
}

fn decide(
    current: Option<&Snapshot>,
    source: Option<&Snapshot>,
    target: Option<&Snapshot>,
) -> Action {
    if current == target {
        Action::Already
    } else if current == source {
        Action::Publish
    } else {
        Action::Conflict
    }
}

fn settings(before: Option<&str>, memory: &str, home_memory: bool) -> io::Result<Option<String>> {
    let bad = || {
        io::Error::other(
            "expected a Claude settings object with a permissions.additionalDirectories string array",
        )
    };
    let mut root: Value = serde_json::from_str(before.unwrap_or("{}")).map_err(|_| bad())?;
    let permissions = root
        .as_object_mut()
        .ok_or_else(bad)?
        .entry("permissions")
        .or_insert_with(|| Value::Object(Default::default()));
    let directories = permissions
        .as_object_mut()
        .ok_or_else(bad)?
        .entry("additionalDirectories")
        .or_insert_with(|| Value::Array(Vec::new()));
    let dirs = directories.as_array_mut().ok_or_else(bad)?;
    if dirs.iter().any(|dir| !dir.is_string()) {
        return Err(bad());
    }
    if dirs
        .iter()
        .any(|dir| dir == memory || (home_memory && dir == "~/memory"))
    {
        return Ok(None);
    }
    dirs.push(Value::String(memory.into()));
    Ok(Some(format!("{}\n", serde_json::to_string_pretty(&root)?)))
}

fn open() -> OpenOptions {
    let mut options = OpenOptions::new();
    options
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    options
}

fn read(path: &Path) -> io::Result<Option<Snapshot>> {
    let mut file = match open().open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::other(format!(
            "not a regular file: {}",
            path.display()
        )));
    }
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    Ok(Some(Snapshot {
        text,
        mode: metadata.mode() & 0o777,
    }))
}

fn parent(path: &Path) -> &Path {
    path.parent().expect("installation paths have parents")
}

fn publish(path: &Path, snapshot: &Snapshot, replacing: bool) -> io::Result<()> {
    fs::create_dir_all(parent(path))?;
    let mut staged = NamedTempFile::new_in(parent(path))?;
    staged.write_all(snapshot.text.as_bytes())?;
    staged
        .as_file()
        .set_permissions(fs::Permissions::from_mode(snapshot.mode))?;
    staged.as_file().sync_all()?;
    if replacing {
        staged.persist(path)?;
    } else {
        staged.persist_noclobber(path)?;
    }
    File::open(parent(path))?.sync_all()
}

fn restore_absence(path: &Path) -> io::Result<()> {
    fs::remove_file(path)?;
    File::open(parent(path))?.sync_all()
}

impl Edit {
    fn states(&self, undo: bool) -> (Option<&Snapshot>, Option<&Snapshot>) {
        if undo {
            (Some(&self.after), self.before.as_ref())
        } else {
            (self.before.as_ref(), Some(&self.after))
        }
    }

    fn observe(&self, undo: bool) -> io::Result<Action> {
        let (from, to) = self.states(undo);
        let current = read(&self.path)?;
        match decide(current.as_ref(), from, to) {
            Action::Conflict => Err(io::Error::other(format!(
                "{} changed outside the installer; kept it and the backup",
                self.path.display(),
            ))),
            action => Ok(action),
        }
    }

    fn apply(&self, undo: bool) -> io::Result<()> {
        if self.observe(undo)? == Action::Already {
            return Ok(());
        }
        let (from, to) = self.states(undo);
        match to {
            Some(snapshot) => publish(&self.path, snapshot, from.is_some()),
            None => restore_absence(&self.path),
        }
    }
}

fn absolute(path: &Path) -> io::Result<PathBuf> {
    std::path::absolute(path)
}

fn utf8(path: &Path) -> io::Result<&str> {
    path.to_str()
        .ok_or_else(|| io::Error::other("installation paths must be UTF-8"))
}

fn executable() -> io::Result<PathBuf> {
    if let Some(argv0) = env::args_os().next() {
        let path = PathBuf::from(argv0);
        // Keep the rollout's stable symlink when invoked through it.
        if path.components().count() > 1 {
            return absolute(&path);
        }
    }
    env::current_exe()
}

fn plan(home: &Path, config_home: &Path, memory: &Path, herder: &Path) -> io::Result<Vec<Edit>> {
    let mut edits = Vec::new();
    for profile in PROFILES {
        let path = home.join(profile).join("settings.json");
        let before = read(&path)
            .map_err(|error| io::Error::other(format!("{}: {error}", path.display())))?;
        let text = settings(
            before.as_ref().map(|snapshot| snapshot.text.as_str()),
            utf8(memory)?,
            memory == home.join("memory"),
        )
        .map_err(|error| io::Error::other(format!("{}: {error}", path.display())))?;
        if let Some(text) = text {
            let mode = before.as_ref().map_or(0o600, |snapshot| snapshot.mode);
            edits.push(Edit {
                path,
                before,
                after: Snapshot { text, mode },
            });
        }
    }
    let path = memory_brief::path(config_home);
    let text = memory_brief::source(utf8(herder)?, utf8(memory)?)?;
    match read(&path)? {
        None => edits.push(Edit {
            path,
            before: None,
            after: Snapshot { text, mode: 0o600 },
        }),
        Some(snapshot) if snapshot.text == text => {}
        Some(_) => {
            return Err(io::Error::other(format!(
                "will not overwrite {}",
                path.display()
            )));
        }
    }
    Ok(edits)
}

fn private_dir(path: &Path) -> io::Result<()> {
    fs::create_dir_all(parent(path))?;
    let created = DirBuilder::new().mode(0o700).create(path);
    if let Err(error) = created
        && error.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(error);
    }
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || meta.mode() & 0o077 != 0 || meta.uid() != unsafe { libc::geteuid() } {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "installation state must be a private directory owned by you",
        ));
    }
    Ok(())
}

pub(super) fn run(undo: bool, out: &mut impl Write) -> io::Result<()> {
    let home = home()?;
    let state = home.join(".local/state/agent-herder/memory-integration");
    let journal = state.join("configs.json");
    private_dir(&state)?;
    let _lock = {
        let file = open()
            .write(true)
            .create(true)
            .mode(0o600)
            .open(state.join("lock"))?;
        if !file.metadata()?.is_file() {
            return Err(io::Error::other("installation lock is not a regular file"));
        }
        file.lock()?;
        file
    };
    let edits: Vec<Edit> = match read(&journal)? {
        Some(snapshot) => serde_json::from_str(&snapshot.text)?,
        None if undo => return writeln!(out, "No shared-memory installation to undo."),
        None => {
            let config = env::var_os("XDG_CONFIG_HOME")
                .filter(|p| !p.is_empty())
                .map_or_else(|| home.join(".config"), PathBuf::from);
            let edits = plan(
                &home,
                &absolute(&config)?,
                &absolute(&memory_files::root()?)?,
                &executable()?,
            )?;
            if edits.is_empty() {
                return writeln!(out, "Shared-memory integration already present.");
            }
            publish(
                &journal,
                &Snapshot {
                    text: serde_json::to_string(&edits)?,
                    mode: 0o600,
                },
                false,
            )?;
            edits
        }
    };
    // Report conflicts before touching another config; check again at each write.
    for edit in &edits {
        edit.observe(undo)?;
    }
    for edit in &edits {
        edit.apply(undo)?;
        writeln!(
            out,
            "{}: {}",
            if undo { "restored" } else { "installed" },
            edit.path.display()
        )?;
    }
    if undo {
        restore_absence(&journal)?;
    } else {
        writeln!(out, "Config backups: {}", journal.display())?;
    }
    writeln!(out, "No OpenCode service was restarted.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_path_helpers_check_the_parent_and_utf8() {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

        assert_eq!(
            parent(Path::new("/profile/settings.json")),
            Path::new("/profile")
        );
        assert_eq!(utf8(Path::new("/память")).unwrap(), "/память");
        assert!(utf8(Path::new(OsStr::from_bytes(b"/bad/\xff"))).is_err());
    }

    #[test]
    fn edit_states_follow_the_direction_with_or_without_an_original() {
        let after = Snapshot {
            text: "installed".into(),
            mode: 0o600,
        };
        let before = Snapshot {
            text: "original".into(),
            mode: 0o644,
        };
        for original in [None, Some(before)] {
            let edit = Edit {
                path: "/profile/settings.json".into(),
                before: original,
                after: after.clone(),
            };
            assert_eq!(edit.states(false), (edit.before.as_ref(), Some(&after)));
            assert_eq!(edit.states(true), (Some(&after), edit.before.as_ref()));
        }
    }

    #[test]
    fn adds_only_the_requested_setting() {
        let before = r#"{"permissions":{"allow":["Read"],"additionalDirectories":["/other"]},"someOtherSetting":true}"#;
        let changed = settings(Some(before), "/home/test/memory", true)
            .unwrap()
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&changed).unwrap(),
            serde_json::json!({"permissions":{"allow":["Read"],"additionalDirectories":["/other","/home/test/memory"]},"someOtherSetting":true}),
        );
        assert_eq!(
            settings(Some(&changed), "/home/test/memory", true).unwrap(),
            None
        );
        assert_eq!(
            settings(
                Some(r#"{"permissions":{"additionalDirectories":["~/memory"]}}"#),
                "/home/test/memory",
                true
            )
            .unwrap(),
            None,
        );
        assert!(
            settings(
                Some(r#"{"permissions":{"additionalDirectories":"bad"}}"#),
                "/home/test/memory",
                true
            )
            .is_err()
        );
    }

    #[test]
    fn retries_either_direction_without_overwriting_other_edits() {
        let snap = |text: &str| Snapshot {
            text: text.into(),
            mode: 0o600,
        };
        let before = snap("original");
        let after = snap("installed");
        let other = snap("external");
        for (now, from, to, result) in [
            (None, None, Some(&after), Action::Publish),
            (Some(&after), None, Some(&after), Action::Already),
            (Some(&after), Some(&after), None, Action::Publish),
            (None, Some(&after), None, Action::Already),
            (Some(&before), Some(&before), Some(&after), Action::Publish),
            (Some(&before), Some(&after), Some(&before), Action::Already),
            (Some(&other), Some(&before), Some(&after), Action::Conflict),
        ] {
            assert_eq!(decide(now, from, to), result);
        }
    }
}
