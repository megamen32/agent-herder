//! What to check, decided from what GitHub lists and what was seen before.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Repo {
    pub name: String,
    pub public: bool,
    pub pushed: String,
    #[serde(default)]
    pub fork: bool,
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Task {
    /// Everything that is not reachable from these tips.
    Since(BTreeSet<String>),
    /// Only remember the tips: a new fork starts as somebody else's history, sometimes a huge one.
    Remember,
}

/// Repositories with something to do.
/// A repository that became public is checked from the start: its whole history is now exposed.
pub fn to_check<'a>(listed: &'a [Repo], state: &State) -> Vec<(&'a Repo, Task)> {
    let mut done = BTreeSet::new();
    listed
        .iter()
        .filter(|r| done.insert(&r.name))
        .filter_map(|r| match state.get(&r.name) {
            Some(s) if r.public && !s.public => Some((r, Task::Since(BTreeSet::new()))),
            Some(s) if s.pushed == r.pushed => None,
            Some(s) => Some((r, Task::Since(s.tips.clone()))),
            None if r.fork => Some((r, Task::Remember)),
            None => Some((r, Task::Since(BTreeSet::new()))),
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

/// Tips checked before: those still there, and those replaced since, which GitHub may have dropped.
pub fn split_known<'a>(before: &'a BTreeSet<String>, now: &BTreeSet<String>) -> (Vec<&'a str>, Vec<&'a str>) {
    before.iter().map(String::as_str).partition(|t| now.contains(*t))
}

/// Tips whose history need not be read again. One that is gone cannot be excluded: more is checked, not less.
pub fn excluded<'a>(kept: Vec<&'a str>, replaced: Vec<&'a str>, gone: &BTreeSet<&str>) -> Vec<&'a str> {
    kept.into_iter().chain(replaced.into_iter().filter(|t| !gone.contains(t))).collect()
}

/// Input of `git update-ref --stdin` that turns the tips a cache holds into the tips checked now.
pub fn reference_changes(folder: &str, held: &BTreeSet<String>, now: &BTreeSet<String>) -> String {
    let made = now.difference(held).map(|tip| format!("create {folder}/{tip} {tip}\n"));
    made.chain(held.difference(now).map(|tip| format!("delete {folder}/{tip}\n"))).collect()
}

/// `git rev-list --objects-edge-aggressive --missing=print`: objects with their path, and objects still to download.
/// Lines with `-` are commits that were already checked.
pub fn objects(rev_list: &str) -> (Vec<(String, String)>, Vec<String>) {
    let (mut here, mut missing) = (Vec::new(), Vec::new());
    for line in rev_list.lines().filter(|l| !l.is_empty() && !l.starts_with('-')) {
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
        Repo { name: name.into(), public, pushed: pushed.into(), fork: false }
    }

    #[test]
    fn checks_new_pushed_and_newly_public_repositories() {
        let tip = BTreeSet::from(["t".to_string()]);
        let seen = |public| Seen { public, pushed: "1".into(), tips: tip.clone() };
        let state = State::from([("same".into(), seen(true)), ("pushed".into(), seen(false)), ("opened".into(), seen(false)), ("hidden".into(), seen(true))]);
        let listed = [repo("same", true, "1"), repo("pushed", false, "2"), repo("opened", true, "1"), repo("hidden", false, "1"), repo("new", false, "1"), repo("new", false, "1"), Repo { fork: true, ..repo("fork", true, "1") }];
        let got: Vec<_> = to_check(&listed, &state).into_iter().map(|(r, t)| (r.name.as_str(), t)).collect();
        let start = || Task::Since(BTreeSet::new());
        assert_eq!(got, [("pushed", Task::Since(tip)), ("opened", start()), ("new", start()), ("fork", Task::Remember)]);
    }

    #[test]
    fn a_gist_is_a_repository_with_its_own_address() {
        assert_eq!(repo("me/x", true, "1").url(), "https://github.com/me/x.git");
        assert_eq!(repo("gist:ab1", true, "1").url(), "https://gist.github.com/ab1.git");
    }

    #[test]
    fn excludes_what_was_checked_unless_it_is_gone() {
        let set = |ids: &[&str]| ids.iter().map(|t| t.to_string()).collect::<BTreeSet<_>>();
        let (before, now) = (set(&["a", "b", "c"]), set(&["a", "d"]));
        let (kept, replaced) = split_known(&before, &now);
        assert_eq!((&kept, &replaced), (&vec!["a"], &vec!["b", "c"]));
        for (gone, left) in [(vec![], vec!["a", "b", "c"]), (vec!["b"], vec!["a", "c"]), (vec!["b", "c"], vec!["a"])] {
            assert_eq!(excluded(kept.clone(), replaced.clone(), &gone.into_iter().collect()), left);
        }
    }

    #[test]
    fn a_cache_refers_to_the_tips_checked_last() {
        let set = |ids: &[&str]| ids.iter().map(|t| t.to_string()).collect::<BTreeSet<_>>();
        for (held, now, input) in [
            (set(&[]), set(&["a", "b"]), "create r/a a\ncreate r/b b\n"),
            (set(&["a", "b"]), set(&["b", "c"]), "create r/c c\ndelete r/a\n"),
            (set(&["a"]), set(&["a"]), ""),
        ] {
            assert_eq!(reference_changes("r", &held, &now), input);
        }
    }

    #[test]
    fn reads_git_output() {
        assert_eq!(tips("a\tHEAD\nb\trefs/heads/x\nc\trefs/pull/1/head\nd\trefs/tags/v1\n").into_iter().collect::<Vec<_>>(), ["b", "d"]);
        let (here, missing) = objects("-c0\nc1\nt1 \nb1 dir/a b.txt\n?b2\n");
        assert_eq!(here[2], ("b1".to_string(), "dir/a b.txt".to_string()));
        assert_eq!((here.len(), missing), (3, vec!["b2".to_string()]));
    }
}
