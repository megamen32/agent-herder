//! Stage a whole skill before publishing it. Never write into a foreign skill directory.
use super::{sync_folder, unwritable, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use crate::process::storage::hex;
use std::{
    fs::{self, File},
    io::{self, Read},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Copy {
    from: PathBuf,
    to: PathBuf,
    version: String,
}

pub(super) struct KeptCopy {
    pub path: PathBuf,
}

impl Copy {
    pub fn plan(from: &Path, to: &Path) -> Result<Option<Self>> {
        // The source can be a linked store checkout; the destination cannot be a link.
        let from = fs::canonicalize(from).map_err(unwritable)?;
        let version = fingerprint(&from)?.ok_or("skill_source_not_found")?;
        if to
            .ancestors()
            .skip(1)
            .any(|p| fs::symlink_metadata(p).is_ok_and(|m| m.is_symlink()))
        {
            return Err("project_skill_folder_is_linked");
        }
        match fingerprint(to).map_err(|_| "project_skill_has_other_content")? {
            Some(found) if found == version => Ok(None),
            Some(_) => Err("project_skill_has_other_content"),
            None => Ok(Some(Self {
                from,
                to: to.to_owned(),
                version,
            })),
        }
    }

    pub fn install(&self) -> Result<()> {
        match fingerprint(&self.to).map_err(|_| "project_skill_has_other_content")? {
            Some(version) if version == self.version => return Ok(()),
            Some(_) => return Err("project_skill_has_other_content"),
            None => {}
        }
        let parent = self.to.parent().ok_or("skill_scope_invalid_path")?;
        fs::create_dir_all(parent).map_err(unwritable)?;
        // Do not follow .agents/skills symlinks out of the selected project.
        if fs::canonicalize(parent).map_err(unwritable)? != parent {
            return Err("project_skill_folder_is_linked");
        }
        let stage = tempfile::Builder::new()
            .prefix(".herder-skill-")
            .tempdir_in(parent)
            .map_err(unwritable)?;
        let staged = stage.path().join("skill");
        copy_tree(&self.from, &staged)?;
        if fingerprint(&staged)?.as_ref() != Some(&self.version) {
            return Err("skill_source_changed_meanwhile");
        }
        rename_noreplace(&staged, &self.to).map_err(|error| {
            if error.kind() == io::ErrorKind::AlreadyExists {
                "project_skill_has_other_content"
            } else {
                unwritable(error)
            }
        })?;
        sync_folder(parent)
    }

    pub(super) fn retire(&self) -> Result<Option<KeptCopy>> {
        match fingerprint(&self.to) {
            Ok(None) => return Ok(None),
            Ok(Some(version)) if version == self.version => {}
            _ => {
                return Ok(Some(KeptCopy {
                    path: self.to.clone(),
                }))
            }
        }
        let parent = self.to.parent().ok_or("skill_scope_invalid_path")?;
        if fs::canonicalize(parent).map_err(unwritable)? != parent {
            return Ok(Some(KeptCopy {
                path: self.to.clone(),
            }));
        }
        let stage = tempfile::Builder::new()
            .prefix(".herder-skill-retired-")
            .tempdir_in(parent)
            .map_err(unwritable)?;
        let retired = stage.path().join("skill");
        fs::rename(&self.to, &retired).map_err(unwritable)?;
        if fingerprint(&retired).ok().flatten().as_ref() != Some(&self.version) {
            // A concurrent edit won. Keep it even if its original name is now taken.
            let path = if rename_noreplace(&retired, &self.to).is_ok() {
                self.to.clone()
            } else {
                stage.keep().join("skill")
            };
            sync_folder(parent)?;
            return Ok(Some(KeptCopy { path }));
        }
        sync_folder(parent)?;
        Ok(None)
    }
}

// A racing writer may have created even an empty folder; do not replace it.
fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let from = CString::new(from.as_os_str().as_bytes())?;
    let to = CString::new(to.as_os_str().as_bytes())?;
    #[cfg(target_os = "linux")]
    let status = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    #[cfg(target_os = "macos")]
    let status = unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) };
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    return Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "atomic no-replace unavailable",
    ));
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn fingerprint(folder: &Path) -> Result<Option<String>> {
    match fs::symlink_metadata(folder) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return Err("skill_folder_not_a_plain_directory"),
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(unwritable(error)),
    }
    let mut hash = Sha256::new();
    hash_tree(folder, &mut hash)?;
    Ok(Some(hex(&hash.finalize())))
}

fn items(folder: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = fs::read_dir(folder)
        .map_err(unwritable)?
        .map(|entry| entry.map(|entry| entry.path()).map_err(unwritable))
        .collect::<Result<Vec<_>>>()?;
    paths.sort();
    Ok(paths)
}

fn hash_tree(folder: &Path, hash: &mut Sha256) -> Result<()> {
    for path in items(folder)? {
        let name = path
            .file_name()
            .ok_or("skill_scope_invalid_path")?
            .as_encoded_bytes();
        hash.update((name.len() as u64).to_le_bytes());
        hash.update(name);
        let meta = fs::symlink_metadata(&path).map_err(unwritable)?;
        if meta.is_dir() {
            hash.update(b"dir");
            hash_tree(&path, hash)?;
            hash.update(b"end");
        } else if meta.is_file() {
            hash.update(b"file");
            hash.update(meta.permissions().mode().to_le_bytes());
            let mut file = File::open(&path).map_err(unwritable)?;
            let mut bytes = Sha256::new();
            let mut chunk = [0; 8192];
            loop {
                let count = file.read(&mut chunk).map_err(unwritable)?;
                if count == 0 {
                    break;
                }
                bytes.update(&chunk[..count]);
            }
            hash.update(bytes.finalize());
        } else {
            return Err("skill_folder_contains_link_or_special_file");
        }
    }
    Ok(())
}

fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir(to).map_err(unwritable)?;
    for path in items(from)? {
        let dest = to.join(path.file_name().ok_or("skill_scope_invalid_path")?);
        let meta = fs::symlink_metadata(&path).map_err(unwritable)?;
        if meta.is_dir() {
            copy_tree(&path, &dest)?;
        } else if meta.is_file() {
            fs::copy(&path, &dest).map_err(unwritable)?;
            File::open(&dest)
                .and_then(|file| file.sync_all())
                .map_err(unwritable)?;
        } else {
            return Err("skill_folder_contains_link_or_special_file");
        }
    }
    sync_folder(to)
}
