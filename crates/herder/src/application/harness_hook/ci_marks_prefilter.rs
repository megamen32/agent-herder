//! A negative-only shortcut: look for possible marks in the committed tree
//! without starting Python or Git. `touch` still decides and formats all advice.
use git2::{ErrorCode, Repository, Tree};
use std::path::Path;
use toml_edit::DocumentMut;

const MANIFEST: &str = "ci-marks.toml";

fn same_path_or_descendant(path: &str, prefix: &str) -> bool {
    path == prefix
        || path
            .strip_prefix(prefix)
            .is_some_and(|tail| tail.starts_with('/'))
}

fn scope_might_match(path: &str, scope: &str) -> bool {
    let scope = scope.trim_end_matches('/');
    match scope.find(['*', '?', '[']) {
        // Only check complete literal directory components. The scanner
        // handles wildcard matching, including ** and malformed patterns.
        Some(wildcard) => scope[..wildcard]
            .rfind('/')
            .is_none_or(|slash| same_path_or_descendant(path, &scope[..slash])),
        None => same_path_or_descendant(path, scope),
    }
}

fn manifest_might_mark(manifest: &[u8], path: &str) -> Option<bool> {
    let document = std::str::from_utf8(manifest)
        .ok()?
        .parse::<DocumentMut>()
        .ok()?;
    let Some(rows) = document.get("mark") else {
        return Some(false);
    };
    // If the scanner accepts another TOML representation, let it read it.
    for row in rows.as_array_of_tables()? {
        if !matches!(row.get("kind")?.as_str()?, "frozen" | "remove") {
            continue;
        }
        let key = if row.contains_key("count") {
            "in"
        } else {
            "paths"
        };
        for scope in row.get(key)?.as_array()? {
            if scope_might_match(path, scope.as_str()?) {
                return Some(true);
            }
        }
    }
    Some(false)
}

fn may_have_inline_mark(path: &str, blob: &[u8]) -> bool {
    path != MANIFEST
        && (path.rsplit('/').next() == Some("flat_rows_retired.rs")
            || blob
                .windows(b"CI-MARK".len())
                .any(|part| part == b"CI-MARK"))
}

fn blob<'repo>(
    repo: &'repo Repository,
    tree: &Tree<'_>,
    path: &Path,
) -> Result<Option<git2::Blob<'repo>>, git2::Error> {
    match tree.get_path(path) {
        Ok(entry) if matches!(entry.filemode(), 0o100644 | 0o100755) => {
            repo.find_blob(entry.id()).map(Some)
        }
        Ok(_) => Ok(None),
        Err(error) if error.code() == ErrorCode::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// A missing leaf (a Write creating a file) can still match a manifest scope.
/// Only shortcut a normal absent leaf; unknown paths go to the scanner.
fn resolve_path(cwd: &Path, path: &str) -> Option<std::path::PathBuf> {
    let file = cwd.join(path);
    match file.canonicalize() {
        Ok(file) => Some(file),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // A dangling symlink is resolved differently by Python. Don't
            // claim a negative result unless the leaf itself is absent.
            let error = file.symlink_metadata().err()?;
            if error.kind() != std::io::ErrorKind::NotFound {
                return None;
            }
            Some(file.parent()?.canonicalize().ok()?.join(file.file_name()?))
        }
        Err(_) => None,
    }
}

/// False only when every edit path is conclusively outside any scope. Unknown
/// layouts or formats return None so the hook can call the authoritative scanner.
pub(super) fn might_need_touch(cwd: &Path, paths: &[&str]) -> Option<bool> {
    if paths.is_empty() {
        return Some(false);
    }
    let repo = match Repository::discover(cwd) {
        Ok(repo) => repo,
        Err(error) if error.code() == ErrorCode::NotFound => return Some(false),
        Err(_) => return None,
    };
    let root = repo.workdir()?.canonicalize().ok()?;
    let tree = repo.head().ok()?.peel_to_tree().ok()?;
    let manifest = blob(&repo, &tree, Path::new(MANIFEST)).ok()?;
    for candidate in paths {
        let file = resolve_path(cwd, candidate)?;
        let Ok(path) = file.strip_prefix(&root) else {
            continue;
        };
        let path_str = path.to_str()?;
        if path_str.is_empty() {
            continue;
        }
        if let Some(manifest) = &manifest {
            if manifest_might_mark(manifest.content(), path_str)? {
                return Some(true);
            }
        }
        if let Some(file) = blob(&repo, &tree, path).ok()? {
            if may_have_inline_mark(path_str, file.content()) {
                return Some(true);
            }
        }
    }
    Some(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_literal_component_proves_that_a_scope_cannot_match() {
        for (path, scope, expected) in [
            ("legacy/a.rs", "legacy/", true),
            ("legacy/a.rs", "legacy/a.rs", true),
            ("legacy/a.rs", "legacy/b.rs", false),
            ("legacy/a.rs", "legacy-old/**", false),
            ("legacy/a.rs", "legacy/*/b.rs", true),
            ("legacy/a.rs", "leg?cy/[a].rs", true),
            ("outside/a.rs", "**/a.rs", true),
        ] {
            assert_eq!(scope_might_match(path, scope), expected, "{path}: {scope}");
        }
        assert!(!same_path_or_descendant("legacy-old/a.rs", "legacy"));
    }

    #[test]
    fn manifest_shortcuts_only_known_non_matching_scopes() {
        let manifest = br#"
[[mark]]
kind = "frozen"
paths = ["legacy/"]
[[mark]]
kind = "remove"
count = "a"
in = ["tools/**"]
[[mark]]
kind = "change"
paths = ["src/"]
"#;
        for (path, expected) in [
            ("legacy/new.rs", true),
            ("tools/new.rs", true),
            ("src/new.rs", false),
        ] {
            assert_eq!(manifest_might_mark(manifest, path), Some(expected));
        }
        assert_eq!(manifest_might_mark(b"mark = [", "any.rs"), None);
        assert_eq!(
            manifest_might_mark(
                br#"mark = [{ kind = "frozen", paths = ["any.rs"] }]"#,
                "any.rs"
            ),
            None
        );
    }

    #[test]
    fn inline_and_retired_carriers_go_to_the_scanner() {
        assert!(may_have_inline_mark("old.rs", b"// CI-MARK frozen"));
        assert!(may_have_inline_mark(
            "mcp/flat_rows_retired.rs",
            b"Retired {"
        ));
        assert!(!may_have_inline_mark("new.rs", b"fn main() {}"));
    }
}
