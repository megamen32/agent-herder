//! An owner's workspace directory may disappear while the owner runs, for
//! example to an age-based sweep. The profile still names it, so the next
//! start creates it again instead of leaving the owner offline.
use std::{
    fs, io,
    path::{Component, Path},
};

/// Pure decision: only a plain absolute path that names nothing is created.
/// Anything that exists, a dangling link included, is left as it is.
fn missing(cwd: &Path, observed: Result<(), io::ErrorKind>) -> bool {
    observed == Err(io::ErrorKind::NotFound)
        && cwd.is_absolute()
        && !cwd.components().any(|part| matches!(part, Component::ParentDir))
}

/// A failure here is only logged: the owner's own startup reports what it needs.
pub(super) fn restore(instance: &str, cwd: &Path) {
    let observed = fs::symlink_metadata(cwd).map(drop).map_err(|error| error.kind());
    if !missing(cwd, observed) {
        return;
    }
    match fs::create_dir_all(cwd) {
        Ok(()) => herder::qlog!(
            "owner workspace was missing, created again instance={instance} cwd={}",
            cwd.display()
        ),
        Err(error) => herder::qlog!(
            "owner workspace is missing and cannot be created instance={instance} cwd={} cause={error}",
            cwd.display()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::missing;
    use std::{io::ErrorKind, path::Path};

    #[test]
    fn only_an_absent_plain_absolute_path_is_created() {
        let absent = Err(ErrorKind::NotFound);
        assert!(missing(Path::new("/work/owner"), absent));
        assert!(!missing(Path::new("/work/owner"), Ok(())));
        assert!(!missing(Path::new("/work/owner"), Err(ErrorKind::PermissionDenied)));
        assert!(!missing(Path::new("/work/owner"), Err(ErrorKind::NotADirectory)));
        assert!(!missing(Path::new("work/owner"), absent));
        assert!(!missing(Path::new("/work/../owner"), absent));
    }
}
