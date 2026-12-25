//! What to check, decided from what GitHub lists and what was seen before.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Repo {
    pub name: String,
    pub public: bool,
    pub pushed: String,
}

impl Repo {
    /// Where git reads it. A gist is a repository too, named `gist:<id>`.
    pub fn url(&self) -> String {
        match self.name.strip_prefix("gist:") {
            Some(id) => format!("https://gist.github.com/{id}.git"),
            None => format!("https://github.com/{}.git", self.name),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    pub public: bool,
    pub pushed: String,
    /// Commits at the branch and tag tips that were already checked.
    pub tips: BTreeSet<String>,
}

pub type State = BTreeMap<String, Seen>;

/// Repositories with something to check and the tips that need no second look.
/// A repository that became public is checked from the start: its whole history is now exposed.
pub fn to_check<'a>(listed: &'a [Repo], state: &State) -> Vec<(&'a Repo, BTreeSet<String>)> {
    let mut done = BTreeSet::new();
    listed
        .iter()
        .filter(|r| done.insert(&r.name))
        .filter_map(|r| match state.get(&r.name) {
            Some(s) if r.public && !s.public => Some((r, BTreeSet::new())),
            Some(s) if s.pushed == r.pushed => None,
            Some(s) => Some((r, s.tips.clone())),
            None => Some((r, BTreeSet::new())),
        })
        .collect()
}

/// Branch and tag tips from `git ls-remote`.
pub fn tips(ls_remote: &str) -> BTreeSet<String> {
    ls_remote
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .filter(|(_, name)| name.starts_with("refs/heads/") || name.starts_with("refs/tags/"))
        .map(|(id, _)| id.to_string())
        .collect()
}

/// `git rev-list --objects --missing=print`: objects with their path, and objects still to download.
pub fn objects(rev_list: &str) -> (Vec<(String, String)>, Vec<String>) {
    let (mut here, mut missing) = (Vec::new(), Vec::new());
    for line in rev_list.lines().filter(|l| !l.is_empty()) {
        match line.strip_prefix('?') {
            Some(id) => missing.push(id.to_string()),
            None => {
                let (id, path) = line.split_once(' ').unwrap_or((line, ""));
                here.push((id.to_string(), path.to_string()));
            }
        }
    }
    (here, missing)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(name: &str, public: bool, pushed: &str) -> Repo {
        Repo { name: name.into(), public, pushed: pushed.into() }
    }

    #[test]
    fn checks_new_pushed_and_newly_public_repositories() {
        let tip = BTreeSet::from(["t".to_string()]);
        let seen = |public| Seen { public, pushed: "1".into(), tips: tip.clone() };
        let state = State::from([("same".into(), seen(true)), ("pushed".into(), seen(false)), ("opened".into(), seen(false)), ("hidden".into(), seen(true))]);
        let listed = [repo("same", true, "1"), repo("pushed", false, "2"), repo("opened", true, "1"), repo("hidden", false, "1"), repo("new", false, "1"), repo("new", false, "1")];
        let got: Vec<_> = to_check(&listed, &state).into_iter().map(|(r, t)| (r.name.as_str(), t.len())).collect();
        assert_eq!(got, [("pushed", 1), ("opened", 0), ("new", 0)]);
    }

    #[test]
    fn a_gist_is_a_repository_with_its_own_address() {
        assert_eq!(repo("me/x", true, "1").url(), "https://github.com/me/x.git");
        assert_eq!(repo("gist:ab1", true, "1").url(), "https://gist.github.com/ab1.git");
    }

    #[test]
    fn reads_git_output() {
        assert_eq!(tips("a\tHEAD\nb\trefs/heads/x\nc\trefs/pull/1/head\nd\trefs/tags/v1\n").into_iter().collect::<Vec<_>>(), ["b", "d"]);
        let (here, missing) = objects("c1\nt1 \nb1 dir/a b.txt\n?b2\n");
        assert_eq!(here[2], ("b1".to_string(), "dir/a b.txt".to_string()));
        assert_eq!((here.len(), missing), (3, vec!["b2".to_string()]));
    }
}
