//! Disposable native repair worker: pure tree and patch decisions plus file materialization.

use super::types::*;
use crate::pr_patch::MAX_PATCH_BYTES;
use base64::{Engine as _, prelude::BASE64_STANDARD};
use std::{
    collections::BTreeSet,
    fs::{self, File, Permissions},
    io::{self, Read},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::Path,
};

pub(super) fn workspace_patch(task: &Path, base: &Tree) -> WorkerResult<Vec<FileChange>> {
    let workspace = task.join("workspace");
    let mut tree = Tree::new();
    snapshot(&workspace, &workspace, &mut tree, &mut 0, &mut 0)?;
    changes(base, tree)
}

pub fn valid_gate(gate: &[String]) -> bool {
    gate.first()
        .is_some_and(|program| Path::new(program).is_absolute())
        && gate.len() <= 32
        && gate
            .iter()
            .all(|arg| arg.len() <= 1024 && !arg.contains('\0'))
}

pub(super) fn require_private_network(parent: &str) -> WorkerResult<()> {
    let (device, inode) = parent
        .split_once(':')
        .ok_or("missing parent network namespace identity")?;
    let parent = (device.parse::<u64>()?, inode.parse::<u64>()?);
    let current = fs::metadata("/proc/self/ns/net")?;
    let devices = fs::read_to_string("/proc/net/dev")?;
    let devices: Vec<_> = devices
        .lines()
        .skip(2)
        .filter_map(|line| line.split_once(':'))
        .map(|(name, _)| name.trim())
        .collect();
    if parent == (current.dev(), current.ino()) || devices != ["lo"] {
        return Err("worker requires a distinct, loopback-only network namespace".into());
    }
    Ok(())
}

pub(super) fn validate_path(path: &str) -> WorkerResult<()> {
    if path.len() > 1024
        || path.contains('\\')
        || path.chars().any(char::is_control)
        || path
            .split('/')
            .any(|part| matches!(part, "" | "." | "..") || part.eq_ignore_ascii_case(".git"))
    {
        return Err("invalid workspace path or Git metadata in worker data".into());
    }
    Ok(())
}

pub(super) fn materialize(workspace: &Path, files: Vec<BaseFile>) -> WorkerResult<Tree> {
    if files.len() > MAX_TREE_ENTRIES
        || files.iter().map(|file| file.contents.len()).sum::<usize>() > MAX_TREE_BYTES
    {
        return Err("verified base exceeds worker tree bounds".into());
    }
    let mut baseline = Tree::new();
    for file in files {
        validate_path(&file.path)?;
        if baseline.contains_key(&file.path) {
            return Err("duplicate path in worker base".into());
        }
        let target = workspace.join(&file.path);
        fs::create_dir_all(target.parent().ok_or("missing workspace path parent")?)?;
        fs::write(&target, &file.contents)?;
        fs::set_permissions(
            &target,
            Permissions::from_mode(if file.executable { 0o700 } else { 0o600 }),
        )?;
        baseline.insert(file.path, (file.contents, file.executable));
    }
    Ok(baseline)
}

pub(super) fn snapshot(
    root: &Path,
    dir: &Path,
    tree: &mut Tree,
    entries: &mut usize,
    bytes: &mut usize,
) -> WorkerResult<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        *entries += 1;
        if *entries > MAX_TREE_ENTRIES {
            return Err("worker output exceeds tree entry bound".into());
        }
        let relative = path
            .strip_prefix(root)?
            .to_str()
            .ok_or("non-UTF-8 worker path")?;
        let metadata = fs::symlink_metadata(&path)?;
        // Codex can leave its empty protected-path mount point behind. No
        // actual Git metadata, even on a failed cleanup, belongs in a patch.
        if relative == ".git"
            && ((metadata.is_file() && metadata.len() == 0 && metadata.nlink() == 1)
                || (metadata.is_dir() && fs::read_dir(&path)?.next().is_none()))
        {
            continue;
        }
        validate_path(relative)
            .map_err(|error| format!("worker output path {relative:?}: {error}"))?;
        if metadata.is_dir() {
            snapshot(root, &path, tree, entries, bytes)?;
        } else if metadata.is_file() && metadata.nlink() == 1 {
            let mut contents = Vec::new();
            File::open(&path)?
                .take((MAX_TREE_BYTES - *bytes + 1) as u64)
                .read_to_end(&mut contents)?;
            *bytes += contents.len();
            if *bytes > MAX_TREE_BYTES {
                return Err("worker output exceeds tree byte bound".into());
            }
            tree.insert(
                relative.to_owned(),
                (contents, metadata.mode() & 0o111 != 0),
            );
        } else {
            return Err(
                io::Error::other("worker output contains a link or non-regular file").into(),
            );
        }
    }
    Ok(())
}

pub(super) fn changes(base: &Tree, mut tree: Tree) -> WorkerResult<Vec<FileChange>> {
    let paths = base
        .keys()
        .chain(tree.keys())
        .cloned()
        .collect::<BTreeSet<_>>();
    let mut patch = Vec::new();
    let mut bytes = 0;
    for path in paths {
        let old = base.get(&path);
        let new = tree.remove(&path);
        if old == new.as_ref() {
            continue;
        }
        if old.is_some_and(|(_, executable)| *executable)
            || new.as_ref().is_some_and(|(_, executable)| *executable)
        {
            return Err("worker patch may change only ordinary, non-executable files".into());
        }
        let contents = new.map(|(contents, _)| contents);
        bytes += path.len() + contents.as_ref().map_or(0, Vec::len);
        if patch.len() >= MAX_PATCH_FILES || bytes > MAX_PATCH_BYTES {
            return Err("worker patch exceeds file or byte bound".into());
        }
        patch.push(FileChange {
            path,
            contents_base64: contents.map(|contents| BASE64_STANDARD.encode(contents)),
        });
    }
    if serde_json::to_vec(&patch)?.len() > MAX_PATCH_BYTES {
        return Err("encoded worker patch exceeds publisher byte bound".into());
    }
    Ok(patch)
}
