//! Atomic writes with a fresh read on each attempt. Writers outside Herder don't
//! take our lock; a compare just before publishing keeps their intervening edits.
use super::{Edit, Editor, Result};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::Path,
};

const RACED: &str = "skill_scope_config_changed_meanwhile";

pub(super) fn lock(path: &Path) -> Result<File> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(unwritable)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path.join("lock"))
        .map_err(unwritable)?;
    lock.lock().map_err(unwritable)?;
    Ok(lock)
}

pub(super) fn read(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err("skill_scope_config_unreadable"),
    }
}

fn retry_race<T>(mut attempt: impl FnMut() -> Result<T>) -> Result<T> {
    for _ in 0..3 {
        match attempt() {
            Err(RACED) => continue,
            result => return result,
        }
    }
    Err(RACED)
}

pub(super) fn apply(edit: &Edit, name: &str, editor: Editor) -> Result<bool> {
    retry_race(|| {
        let current = read(&edit.path)?;
        let text = current.as_deref().unwrap_or_default();
        let next = edit.render(text, name, editor)?;
        if next == text {
            // A previous attempt may have published the file before it was interrupted.
            if let Some(parent) = edit.path.parent().filter(|path| path.is_dir()) {
                sync_folder(parent)?;
            }
            return Ok(false);
        }
        write(&edit.path, &next, current.as_deref(), true)?;
        Ok(true)
    })
}

pub(super) fn write(path: &Path, text: &str, expected: Option<&str>, config: bool) -> Result<()> {
    // Replace a linked config's target, not its link.
    let target = if expected.is_some() {
        match fs::canonicalize(path) {
            Ok(target) => target,
            Err(error) if config && error.kind() == io::ErrorKind::NotFound => return Err(RACED),
            Err(error) => return Err(unwritable(error)),
        }
    } else {
        path.to_owned()
    };
    let folder = target.parent().ok_or("skill_scope_invalid_path")?;
    fs::create_dir_all(folder).map_err(unwritable)?;
    let mut tmp = tempfile::NamedTempFile::new_in(folder).map_err(unwritable)?;
    tmp.write_all(text.as_bytes()).map_err(unwritable)?;
    if expected.is_some() {
        let mode = match fs::metadata(&target) {
            Ok(meta) => meta.permissions().mode(),
            Err(error) if config && error.kind() == io::ErrorKind::NotFound => return Err(RACED),
            Err(error) => return Err(unwritable(error)),
        };
        tmp.as_file()
            .set_permissions(fs::Permissions::from_mode(mode))
            .map_err(unwritable)?;
    }
    tmp.as_file().sync_all().map_err(unwritable)?;
    if config
        && (read(path)?.as_deref() != expected
            || (expected.is_some() && fs::canonicalize(path).ok().as_ref() != Some(&target)))
    {
        return Err(RACED);
    }
    if config && expected.is_none() {
        tmp.persist_noclobber(&target).map_err(|error| {
            if error.error.kind() == io::ErrorKind::AlreadyExists {
                RACED
            } else {
                unwritable(error.error)
            }
        })?;
    } else {
        tmp.persist(&target)
            .map_err(|error| unwritable(error.error))?;
    }
    sync_folder(folder)
}

pub(super) fn sync_folder(path: &Path) -> Result<()> {
    File::open(path)
        .and_then(|directory| directory.sync_all())
        .map_err(unwritable)
}

pub(super) fn unwritable(_: io::Error) -> &'static str {
    "skill_scope_files_not_writable"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retries_only_concurrent_writes_up_to_three_attempts() {
        for (results, expected, attempts) in [
            ([Err(RACED), Err(RACED), Ok(true)], Ok(true), 3),
            ([Err(RACED); 3], Err(RACED), 3),
            (
                [Err("permission denied"), Ok(true), Ok(true)],
                Err("permission denied"),
                1,
            ),
        ] {
            let mut observed = 0;
            let actual = retry_race(|| {
                let result = results[observed];
                observed += 1;
                result
            });
            assert_eq!((actual, observed), (expected, attempts));
        }
    }
}
