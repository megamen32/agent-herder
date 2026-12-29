//! What the next model of a route hears about work a cut-off worker left on a hand-out item
//! (a used-up limit, a lost or gone session). Decisions are pure; `facts` reads git at the edge.

use std::path::Path;
use std::time::Duration;

/// The prompt tail every handoff got before work could be found; kept when none is found.
pub(super) const TODAY: &str = "\n\nPrevious worker handoff. The previous worker may have left commits; check git log.\n";
const MAX_CHANGES: usize = 10;

/// Work of one item found in the project's git, without a model.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct Work {
    pub branch: String,
    pub worktree: Option<String>,
    pub commit: Option<String>,
    pub changes: Vec<String>,
    pub pr: Option<String>,
}

/// The text appended to the original prompt. `clean` keeps secrets out of what workers wrote.
pub(super) fn note(work: Option<&Work>, report: &str, clean: impl Fn(&str) -> String) -> String {
    let Some(work) = work else { return format!("{TODAY}{report}") };
    let mut text = String::from("\n\nPrevious worker handoff. A worker before you was cut off (used-up limit or lost session) and left work on this item. Continue that work where it is; do not start over and do not redo what is done.");
    text.push_str(&format!("\n- Branch: {}", work.branch));
    if let Some(tree) = &work.worktree { text.push_str(&format!("\n- Worktree: {tree} (work there)")); }
    if let Some(commit) = &work.commit { text.push_str(&format!("\n- Last commit: {}", clean(commit))); }
    if !work.changes.is_empty() {
        let names: Vec<String> = work.changes.iter().map(|name| clean(name)).collect();
        text.push_str(&format!("\n- Uncommitted changes: {}", names.join(", ")));
    }
    if let Some(pr) = &work.pr { text.push_str(&format!("\n- Open PR: {pr}")); }
    match report.trim() {
        "" => text.push_str("\nThe cut worker left no report: read its commits and changes to see what is left."),
        said => text.push_str(&format!("\nWhat is left, by the cut worker's last report:\n{}", clean(said))),
    }
    text
}

/// The branch of the item, newest first, and its worktree: a branch or worktree folder named after the item.
pub(super) fn pick(item: &str, worktrees: &str, branches: &str) -> Option<(String, Option<String>)> {
    let item = item.to_lowercase();
    let trees: Vec<(&str, &str)> = worktrees.split("\n\n").filter_map(|entry| {
        let path = entry.lines().find_map(|l| l.strip_prefix("worktree "))?;
        let branch = entry.lines().find_map(|l| l.strip_prefix("branch refs/heads/"))?;
        Some((path, branch))
    }).collect();
    let folder = |path: &str| Path::new(path).file_name().is_some_and(|n| n.to_string_lossy().to_lowercase().contains(&item));
    branches.lines().map(str::trim).filter(|b| !b.is_empty()).find_map(|branch| {
        let tree = trees.iter().find(|(_, b)| *b == branch).map(|(p, _)| *p);
        (branch.to_lowercase().contains(&item) || tree.is_some_and(folder))
            .then(|| (branch.to_owned(), tree.map(str::to_owned)))
    })
}

/// Changed paths of `git status --porcelain`, at most ten and a count of the rest.
pub(super) fn changes(status: &str) -> Vec<String> {
    let all: Vec<&str> = status.lines().filter_map(|l| l.get(3..)).filter(|p| !p.is_empty()).collect();
    let mut shown: Vec<String> = all.iter().take(MAX_CHANGES).map(|p| (*p).to_owned()).collect();
    if all.len() > MAX_CHANGES { shown.push(format!("{} more", all.len() - MAX_CHANGES)); }
    shown
}

/// Reads the item's work in the project folder. None when there is no branch with work.
pub(super) async fn facts(cwd: &Path, item: &str) -> Option<Work> {
    tokio::time::timeout(super::git::GIT_TIMEOUT, read(cwd, item)).await.ok().flatten()
}

async fn read(cwd: &Path, item: &str) -> Option<Work> {
    use super::git::{GIT_LISTING_LIMIT, GIT_OUTPUT_LIMIT, git};
    if item.trim().is_empty() { return None; }
    let trees = git(cwd, GIT_LISTING_LIMIT, &["worktree", "list", "--porcelain"]).await.ok()?;
    let branches = git(cwd, GIT_LISTING_LIMIT, &["for-each-ref", "--sort=-committerdate", "--format=%(refname:short)", "refs/heads"]).await.ok()?;
    let (branch, worktree) = pick(item, &trees, &branches)?;
    let ahead = git(cwd, GIT_OUTPUT_LIMIT, &["rev-list", "--count", &format!("HEAD..refs/heads/{branch}")]).await.ok()?;
    let commit = git(cwd, GIT_OUTPUT_LIMIT, &["log", "-1", "--format=%h %s", &format!("refs/heads/{branch}")]).await.ok();
    let changes = match &worktree {
        Some(tree) => changes(&git(Path::new(tree), GIT_LISTING_LIMIT, &["status", "--porcelain", "--untracked-files=all"]).await.unwrap_or_default()),
        None => vec![],
    };
    if ahead.trim() == "0" && changes.is_empty() { return None; }
    let remote = git(cwd, GIT_OUTPUT_LIMIT, &["remote"]).await.unwrap_or_default();
    let pr = if remote.trim().is_empty() { None } else { open_pr(cwd, &branch).await };
    Some(Work { branch, worktree, commit, changes, pr })
}

async fn open_pr(cwd: &Path, branch: &str) -> Option<String> {
    let run = tokio::process::Command::new("gh")
        .args(["pr", "list", "--head", branch, "--state", "open", "--json", "url", "--jq", ".[0].url"])
        .current_dir(cwd).stdin(std::process::Stdio::null()).kill_on_drop(true).output();
    let out = tokio::time::timeout(Duration::from_secs(15), run).await.ok()?.ok()?;
    let url = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (out.status.success() && url.starts_with("https://")).then_some(url)
}

/// Secrets out of worker-written text; where the redactor is not built, the text is left out.
pub(super) fn clean(text: &str) -> String {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    { crate::application::scoped_stop::session_autopilot::judge::redact(text) }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    { let _ = text; "[left out]".into() }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TREES: &str = "worktree /repo\nHEAD 1\nbranch refs/heads/main\n\nworktree /wt-item-x\nHEAD 2\nbranch refs/heads/work\n\nworktree /other\nHEAD 3\nbranch refs/heads/fix/item-y\n";

    #[test]
    fn the_item_is_found_by_branch_or_worktree_name_newest_first() {
        assert_eq!(pick("item-x", TREES, "main\nfix/Item-X-2\nwork"), Some(("fix/Item-X-2".into(), None)));
        assert_eq!(pick("item-x", TREES, "main\nwork"), Some(("work".into(), Some("/wt-item-x".into()))));
        assert_eq!(pick("item-y", TREES, "fix/item-y"), Some(("fix/item-y".into(), Some("/other".into()))));
        assert_eq!(pick("item-z", TREES, "main\nwork\nfix/item-y"), None);
    }

    #[test]
    fn changes_are_named_and_cut_at_ten() {
        assert_eq!(changes(" M a.rs\n?? b/c.rs\n"), ["a.rs", "b/c.rs"]);
        let many: String = (0..12).map(|i| format!("?? f{i}\n")).collect();
        let got = changes(&many);
        assert_eq!((got.len(), got.last().unwrap().as_str()), (11, "2 more"));
    }

    #[test]
    fn without_work_the_note_is_as_before_and_with_work_it_names_it() {
        let id = |t: &str| t.to_owned();
        assert_eq!(note(None, "left a commit", id), format!("{TODAY}left a commit"));
        let work = Work { branch: "fix/x".into(), worktree: Some("/wt".into()), commit: Some("abc half".into()),
            changes: vec!["d.rs".into()], pr: Some("https://github.com/o/r/pull/1".into()) };
        let text = note(Some(&work), "tests are left", id);
        for part in ["Branch: fix/x", "Worktree: /wt", "Last commit: abc half", "Uncommitted changes: d.rs",
            "Open PR: https://github.com/o/r/pull/1", "tests are left", "do not start over"] {
            assert!(text.contains(part), "{part}: {text}");
        }
        assert!(note(Some(&work), " ", id).contains("left no report"));
        let hidden = note(Some(&work), "token=abc123", |t| t.replace("abc123", "[REDACTED]"));
        assert!(!hidden.contains("abc123"));
    }
}
