//! The worktrees of a project, as Git lists them.
use super::invalid;
use std::{
    io,
    path::{Path, PathBuf},
    process::Command,
};

fn worktree_list_args() -> [&'static str; 3] {
    ["worktree", "list", "--porcelain"]
}
pub(crate) fn decode_worktree_path(value: &str) -> io::Result<PathBuf> {
    if !value.starts_with('"') {
        return Ok(PathBuf::from(value));
    }
    if !value.ends_with('"') || value.len() < 2 {
        return Err(invalid());
    }
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len() - 2);
    let mut i = 1;
    while i + 1 < bytes.len() {
        if bytes[i] != b'\\' {
            decoded.push(bytes[i]);
            i += 1;
            continue;
        }
        i += 1;
        let escaped = *bytes.get(i).ok_or_else(invalid)?;
        match escaped {
            b'\\' | b'"' => decoded.push(escaped),
            b't' => decoded.push(b'\t'),
            b'n' => decoded.push(b'\n'),
            b'r' => decoded.push(b'\r'),
            b'0'..=b'7' => {
                let end = (i + 3).min(bytes.len() - 1);
                let octal = std::str::from_utf8(&bytes[i..end]).map_err(|_| invalid())?;
                let count = octal
                    .bytes()
                    .take_while(|b| (b'0'..=b'7').contains(b))
                    .count();
                if count == 0 {
                    return Err(invalid());
                }
                decoded.push(u8::from_str_radix(&octal[..count], 8).map_err(|_| invalid())?);
                i += count - 1;
            }
            _ => return Err(invalid()),
        }
        i += 1;
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Ok(PathBuf::from(std::ffi::OsString::from_vec(decoded)))
    }
    #[cfg(not(unix))]
    {
        Ok(PathBuf::from(
            String::from_utf8(decoded).map_err(|_| invalid())?,
        ))
    }
}
fn parse_worktrees(listing: &str) -> io::Result<Vec<PathBuf>> {
    listing
        .split("\n\n")
        .filter(|entry| !entry.trim().is_empty())
        .filter_map(|entry| {
            let bare = entry.lines().any(|line| line == "bare");
            let prunable = entry.lines().any(|line| line.starts_with("prunable "));
            (!bare && !prunable)
                .then(|| {
                    entry
                        .lines()
                        .find_map(|line| line.strip_prefix("worktree "))
                })
                .flatten()
                .map(decode_worktree_path)
        })
        .collect()
}
pub(super) fn worktrees(folder: &Path) -> io::Result<Vec<PathBuf>> {
    if !folder.is_dir() {
        return Err(invalid());
    }
    let mut paths = vec![folder.to_owned()];
    if folder.join(".git").exists() {
        let out = Command::new("git")
            .current_dir(folder)
            .args(worktree_list_args())
            .output()?;
        if !out.status.success() {
            return Err(invalid());
        }
        paths.extend(
            parse_worktrees(std::str::from_utf8(&out.stdout).map_err(|_| invalid())?)?
                .into_iter()
                .filter(|p| p.as_path() != folder && p.is_dir()),
        );
    }
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_git_234_worktree_porcelain_without_nul_mode() {
        let listing = concat!(
            "worktree /repo/main folder\nHEAD abc\nbranch refs/heads/main\n\n",
            "worktree /repo/detached\nHEAD def\ndetached\n\n",
            "worktree /repo/bare.git\nbare\n\n",
            "worktree /repo/prunable\nHEAD ghi\nprunable gitdir file points to non-existent location\n\n",
            "worktree \"/repo/quoted\\040folder\"\nHEAD jkl\n\n",
        );
        assert_eq!(
            parse_worktrees(listing).unwrap(),
            vec![
                PathBuf::from("/repo/main folder"),
                PathBuf::from("/repo/detached"),
                PathBuf::from("/repo/quoted folder"),
            ]
        );
    }

    #[test]
    fn worktree_list_arguments_support_git_234() {
        assert_eq!(worktree_list_args(), ["worktree", "list", "--porcelain"]);
    }
}
