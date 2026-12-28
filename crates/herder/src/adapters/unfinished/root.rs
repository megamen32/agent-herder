//! The project a working folder belongs to: the checkout around it, and for a worktree the
//! main checkout, whose name is the name of the project.
use std::path::{Path, PathBuf};

pub(in crate::adapters) fn of(cwd: &str) -> Option<String> {
    let found = Path::new(cwd).ancestors().find_map(|folder| {
        let git = folder.join(".git");
        let meta = git.metadata().ok()?;
        let link = if meta.is_file() { std::fs::read_to_string(&git).ok() } else { None };
        Some(link.as_deref().and_then(main_checkout).unwrap_or_else(|| folder.to_owned()))
    })?;
    found.to_str().map(str::to_owned)
}

/// The main checkout named by the `.git` file of a worktree.
fn main_checkout(link: &str) -> Option<PathBuf> {
    let (main, _) = link.trim().strip_prefix("gitdir:")?.trim().split_once("/.git/worktrees/")?;
    main.starts_with('/').then(|| main.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_worktree_names_its_main_checkout() {
        for (link, expected) in [
            ("gitdir: /work/shop/.git/worktrees/fix\n", Some("/work/shop")),
            ("gitdir: ../.git/modules/part", None),
            ("gitdir: ../shop/.git/worktrees/fix", None),
            ("", None),
        ] {
            assert_eq!(main_checkout(link), expected.map(PathBuf::from), "{link}");
        }
    }

    #[test]
    fn the_nearest_checkout_around_the_folder_is_the_project() {
        let home = tempfile::tempdir().unwrap();
        let inside = home.path().join("shop/.tmp/check");
        std::fs::create_dir_all(&inside).unwrap();
        std::fs::create_dir(home.path().join("shop/.git")).unwrap();
        let shop = home.path().join("shop");
        assert_eq!(of(inside.to_str().unwrap()).as_deref(), shop.to_str());
        let tree = home.path().join("tree");
        std::fs::create_dir(&tree).unwrap();
        std::fs::write(tree.join(".git"), "gitdir: /work/shop/.git/worktrees/tree").unwrap();
        assert_eq!(of(tree.to_str().unwrap()).as_deref(), Some("/work/shop"));
    }
}
