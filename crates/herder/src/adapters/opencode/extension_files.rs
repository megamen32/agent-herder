//! Files of an OpenCode user: configs and skill folders. The previous version always stays
//! in herder's state folder, never next to the project's own files.
use sha2::{Digest, Sha256};
use std::{
    fs,
    io,
    path::{Path, PathBuf},
};
#[cfg(unix)]
use std::{
    io::Write,
    os::unix::fs::{DirBuilderExt, symlink},
    time::{SystemTime, UNIX_EPOCH},
};

const BACKUPS: &str = ".local/state/agent-herder/extension-backups";

pub struct Files {
    backups: PathBuf,
}

/// One kept copy per file: its name tells which file it was, the prefix keeps equal names apart.
fn backup_name(path: &Path) -> String {
    let digest = Sha256::digest(path.as_os_str().as_encoded_bytes());
    let id: String = digest.iter().take(8).map(|byte| format!("{byte:02x}")).collect();
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    format!("{id}-{name}")
}

impl Files {
    pub fn new(home: &str) -> Self {
        Self { backups: Path::new(home).join(BACKUPS) }
    }

    /// `None` for a file that does not exist yet.
    pub fn read(&self, path: &Path) -> io::Result<Option<String>> {
        match fs::read_to_string(path) {
            Ok(text) => Ok(Some(text)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    #[cfg(unix)]
    fn keep(&self, name: &str, text: &str) -> io::Result<()> {
        self.backup_folder()?;
        let mut copy = tempfile::NamedTempFile::new_in(&self.backups)?;
        copy.write_all(text.as_bytes())?;
        copy.persist(self.backups.join(name)).map_err(|error| error.error)?;
        Ok(())
    }

    #[cfg(unix)]
    fn backup_folder(&self) -> io::Result<()> {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(&self.backups)
    }

    /// Replaces `previous` with `text`. Refuses when someone edited the file meanwhile.
    #[cfg(unix)]
    pub fn write(&self, path: &Path, previous: Option<&str>, text: &str) -> io::Result<()> {
        // A linked config stays a link: its target is rewritten.
        let path = match previous {
            Some(_) => fs::canonicalize(path)?,
            None => path.to_owned(),
        };
        let folder = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        fs::create_dir_all(folder)?;
        let mut next = tempfile::NamedTempFile::new_in(folder)?;
        next.write_all(text.as_bytes())?;
        if previous.is_some() {
            next.as_file().set_permissions(fs::metadata(&path)?.permissions())?;
        }
        next.as_file().sync_all()?;
        if self.read(&path)?.as_deref() != previous {
            return Err(io::ErrorKind::ResourceBusy.into());
        }
        match previous {
            Some(previous) => {
                self.keep(&backup_name(&path), previous)?;
                next.persist(&path)
            }
            // A file that appeared meanwhile is someone's: never overwrite it.
            None => next.persist_noclobber(&path),
        }
        .map(drop)
        .map_err(|error| match error.error.kind() {
            io::ErrorKind::AlreadyExists => io::ErrorKind::ResourceBusy.into(),
            _ => error.error,
        })
    }

    /// Takes a skill folder away from the harness and keeps it whole among the backups.
    #[cfg(unix)]
    pub fn put_away(&self, folder: &Path) -> io::Result<()> {
        self.backup_folder()?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
        let kept = self.backups.join(format!("{}-{now}", backup_name(folder)));
        match fs::rename(folder, &kept) {
            // The project may be on another disk than the home folder.
            Err(error) if error.kind() == io::ErrorKind::CrossesDevices => {
                copy_tree(folder, &kept)?;
                fs::remove_dir_all(folder)
            }
            done => done,
        }
    }

    #[cfg(not(unix))]
    pub fn write(&self, _: &Path, _: Option<&str>, _: &str) -> io::Result<()> {
        Err(io::Error::new(io::ErrorKind::Unsupported,
            "private extension backup and replacement are unavailable on this platform"))
    }

    #[cfg(not(unix))]
    pub fn put_away(&self, _: &Path) -> io::Result<()> {
        Err(io::Error::new(io::ErrorKind::Unsupported,
            "private extension backup and directory move are unavailable on this platform"))
    }
}

#[cfg(unix)]
fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let (kind, target) = (entry.file_type()?, to.join(entry.file_name()));
        if kind.is_symlink() {
            symlink(fs::read_link(entry.path())?, target)?;
        } else if kind.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn equal_names_of_different_folders_keep_separate_copies() {
        let (a, b) = (backup_name(Path::new("/a/opencode.json")), backup_name(Path::new("/b/opencode.json")));
        assert_ne!(a, b);
        assert!(a.ends_with("-opencode.json") && b.ends_with("-opencode.json"));
    }

    #[test]
    fn a_file_is_replaced_whole_and_its_previous_version_is_kept() {
        let home = tempfile::tempdir().unwrap();
        let files = Files::new(home.path().to_str().unwrap());
        let real = home.path().join("real.json");
        let link = home.path().join("opencode.json");
        files.write(&real, None, "one").unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o640)).unwrap();
        symlink(&real, &link).unwrap();
        files.write(&link, Some("one"), "two").unwrap();
        assert_eq!(files.read(&real).unwrap().as_deref(), Some("two"));
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o640);
        // Someone else's edit wins over a stale one.
        assert!(files.write(&real, Some("one"), "three").is_err());
        assert_eq!(files.read(&real).unwrap().as_deref(), Some("two"));

        let skill = home.path().join("skills/notes");
        files.write(&skill.join("SKILL.md"), None, "text").unwrap();
        assert!(files.write(&skill.join("SKILL.md"), None, "late").is_err());
        symlink("SKILL.md", skill.join("link")).unwrap();
        files.write(&skill.join("more/a.txt"), None, "a").unwrap();
        let copy = home.path().join("copy");
        copy_tree(&skill, &copy).unwrap();
        assert_eq!(fs::read_to_string(copy.join("link")).unwrap(), "text");
        assert_eq!(fs::read_to_string(copy.join("more/a.txt")).unwrap(), "a");
        files.put_away(&skill).unwrap();
        assert_eq!(files.read(&skill.join("SKILL.md")).unwrap(), None);
        let kept: Vec<_> = fs::read_dir(&files.backups).unwrap().map(|row| row.unwrap().path()).collect();
        assert_eq!(fs::metadata(&files.backups).unwrap().permissions().mode() & 0o777, 0o700);
        assert!(kept.iter().any(|path| fs::read_to_string(path.join("SKILL.md")).is_ok_and(|text| text == "text")));
    }
}

#[cfg(all(test, not(unix)))]
mod unavailable_tests {
    use super::*;

    #[test]
    fn config_reads_work_without_mutating_an_unverified_backup_store() {
        let fixture = tempfile::tempdir().unwrap();
        let files = Files::new(fixture.path().to_str().unwrap());
        let config = fixture.path().join("config.json");
        let folder = fixture.path().join("skill");
        fs::write(&config, "original").unwrap();
        fs::create_dir(&folder).unwrap();
        assert_eq!(files.read(&config).unwrap().as_deref(), Some("original"));
        assert_eq!(files.read(&fixture.path().join("absent")).unwrap(), None);
        assert_eq!(files.write(&config, Some("original"), "changed").unwrap_err().kind(), io::ErrorKind::Unsupported);
        assert_eq!(files.write(&fixture.path().join("new"), None, "changed").unwrap_err().kind(), io::ErrorKind::Unsupported);
        assert_eq!(files.put_away(&folder).unwrap_err().kind(), io::ErrorKind::Unsupported);
        assert_eq!(fs::read_to_string(&config).unwrap(), "original");
        assert!(folder.is_dir());
        assert!(!files.backups.exists());
        assert!(!fixture.path().join("new").exists());
    }
}
