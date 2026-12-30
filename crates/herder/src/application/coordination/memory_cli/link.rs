use super::{PROFILES, home};
use crate::application::coordination::{memory_files, memory_fs::Dir};
use std::{
    fs,
    io::{self, Write},
    os::unix::{ffi::OsStrExt, fs::symlink},
    path::{Path, PathBuf},
};

/// Claude replaces each non-ASCII-alphanumeric UTF-16 code unit. Long paths
/// retain a 200-character prefix and JS's signed 31-fold hash in base 36.
fn claude_key(path: &str) -> String {
    let mut key = String::new();
    let mut hash = 0i32;
    for unit in path.encode_utf16() {
        hash = hash.wrapping_mul(31).wrapping_add(i32::from(unit));
        key.push(
            u8::try_from(unit)
                .ok()
                .filter(u8::is_ascii_alphanumeric)
                .map_or('-', char::from),
        );
    }
    if key.len() > 200 {
        key.truncate(200);
        key.push('-');
        let mut number = hash.unsigned_abs();
        let mut digits = Vec::new();
        loop {
            digits.push(b"0123456789abcdefghijklmnopqrstuvwxyz"[(number % 36) as usize]);
            number /= 36;
            if number == 0 {
                break;
            }
        }
        key.extend(digits.into_iter().rev().map(char::from));
    }
    key
}

#[derive(Debug, PartialEq, Eq)]
enum Existing {
    Missing,
    Directory,
    Link(PathBuf),
    Other,
}

#[derive(Debug, PartialEq, Eq)]
enum Action {
    Link,
    ReplaceIfEmpty,
    AlreadyLinked,
    Keep,
}

fn decide(existing: Existing, target: &Path) -> Action {
    match existing {
        Existing::Missing => Action::Link,
        Existing::Directory => Action::ReplaceIfEmpty,
        Existing::Link(path) if path == target => Action::AlreadyLinked,
        Existing::Link(_) | Existing::Other => Action::Keep,
    }
}

fn existing(path: &Path) -> io::Result<Existing> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_symlink() => fs::read_link(path).map(Existing::Link),
        Ok(meta) if meta.is_dir() => Ok(Existing::Directory),
        Ok(_) => Ok(Existing::Other),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Existing::Missing),
        Err(error) => Err(error),
    }
}

// Explicitly never recurse into memory. rmdir checks emptiness atomically,
// and symlink refuses to overwrite a path created after that check.
fn apply(path: &Path, target: &Path) -> io::Result<&'static str> {
    let dir = path.parent().expect("memory has a project directory");
    fs::create_dir_all(dir)?;
    let link = || match symlink(target, path) {
        Ok(()) => Ok("linked"),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            let action = decide(existing(path)?, target);
            if action == Action::AlreadyLinked {
                Ok("already linked")
            } else {
                Ok("kept: a different entry appeared")
            }
        }
        Err(error) => Err(error),
    };
    match decide(existing(path)?, target) {
        Action::Link => link(),
        Action::AlreadyLinked => Ok("already linked"),
        Action::Keep => Ok("kept: existing file or different link"),
        Action::ReplaceIfEmpty => match fs::remove_dir(path) {
            Ok(()) => link(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => link(),
            Err(error) if error.kind() == io::ErrorKind::DirectoryNotEmpty => {
                Ok("kept: directory not empty")
            }
            Err(error) => Err(error),
        },
    }
}

pub(super) fn run(cwd: &Path, out: &mut impl Write) -> io::Result<()> {
    let cwd = cwd.canonicalize()?;
    if !cwd.is_dir() {
        return Err(io::Error::other("--cwd must be a directory"));
    }
    let project = memory_files::project(&cwd)
        .ok_or_else(|| io::Error::other("could not identify the shared-memory project"))?;
    let home = home()?;
    let root = memory_files::root()?;
    let _dir = Dir::project(&root, &project, true)?;
    let target = root.canonicalize()?.join(project);
    let checkout = memory_files::checkout_root(&cwd).unwrap_or(cwd);
    let primary = memory_files::primary_checkout(&checkout).unwrap_or_else(|| checkout.clone());
    // Claude may key auto-memory by the main checkout or the opened worktree,
    // depending on the profile/version. Either key points at the same memory.
    let mut keys = std::collections::BTreeSet::new();
    for dir in [primary, checkout] {
        let canonical = dir.canonicalize()?;
        let path = std::str::from_utf8(canonical.as_os_str().as_bytes())
            .map_err(|_| io::Error::other("Claude project path is not UTF-8"))?;
        keys.insert(claude_key(path));
    }
    let mut failure = None;
    for profile in PROFILES {
        for key in &keys {
            let path = home.join(profile).join("projects").join(key).join("memory");
            match apply(&path, &target) {
                Ok(status) => {
                    writeln!(out, "{} -> {}: {status}", path.display(), target.display())?
                }
                Err(error) => {
                    writeln!(out, "{}: {error}", path.display())?;
                    failure = Some(error);
                }
            }
        }
    }
    failure.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_claude_project_paths() {
        assert_eq!(claude_key("/home/me/A.b_c/猫🙂"), "-home-me-A-b-c----");
        assert_eq!(claude_key(&"a".repeat(200)), "a".repeat(200));
        assert_eq!(
            claude_key(&"a".repeat(201)),
            format!("{}-rkvsv5", "a".repeat(200))
        );
    }

    #[test]
    fn never_replaces_other_entries() {
        let target = Path::new("/memory/sample");
        for (existing, action) in [
            (Existing::Missing, Action::Link),
            (Existing::Directory, Action::ReplaceIfEmpty),
            (Existing::Other, Action::Keep),
            (Existing::Link(target.into()), Action::AlreadyLinked),
            (Existing::Link("/unrelated".into()), Action::Keep),
        ] {
            assert_eq!(decide(existing, target), action);
        }
    }
}
