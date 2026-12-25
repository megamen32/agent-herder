//! A real git server side (a bare repository on disk) and the real check.

use leak_watch::fingerprint::{make, Matcher};
use leak_watch::git::{Account, Checker};
use leak_watch::plan::Repo;
use leak_watch::report::text;
use leak_watch::shape::Shapes;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

const SECRET: &str = "Zx9-fake/TOKEN_4417abQ";

fn git(dir: &Path, args: &[&str]) {
    let ok = Command::new("git").arg("-C").arg(dir).args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "init.defaultBranch=main"]).args(args).output().unwrap();
    assert!(ok.status.success(), "{args:?} {}", String::from_utf8_lossy(&ok.stderr));
}

fn place(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("leakwatch-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("work")).unwrap();
    std::fs::create_dir_all(dir.join("cache")).unwrap();
    dir
}

#[test]
fn a_pushed_secret_is_found_once_even_when_the_next_commit_removes_it() {
    let dir = place("push");
    let (work, bare) = (dir.join("work"), dir.join("bare"));
    let url = format!("file://{}", bare.display());
    std::fs::create_dir(&bare).unwrap();
    git(&bare, &["init", "-q", "--bare"]);
    git(&bare, &["config", "uploadpack.allowFilter", "true"]);
    git(&bare, &["config", "uploadpack.allowAnySHA1InWant", "true"]);
    let commit = |file: &str, body: &str, message: &str| {
        std::fs::write(work.join(file), body).unwrap();
        git(&work, &["add", "."]);
        git(&work, &["commit", "-qm", message]);
        git(&work, &["push", "-q", &url, "HEAD:main"]);
    };
    git(&work, &["init", "-q"]);
    commit("a b.txt", "clean\n", "one");

    let prints = make(&BTreeMap::from([("bot".to_string(), SECRET.to_string())]), "key");
    let checker = Checker { matcher: Matcher::new(&prints), shapes: Shapes::default(), key: "key", cache: &dir.join("cache") };
    let account = Account(dir.join("no-gh"));
    let repo = Repo { name: "me/x".into(), public: true, pushed: "1".into(), fork: false };

    let (found, tips) = checker.check(&account, &repo, &url, &BTreeSet::new()).unwrap();
    assert!(found.is_empty() && tips.len() == 1);

    commit("a b.txt", &format!("K={SECRET}\n"), "two");
    commit("a b.txt", "clean again\n", "three");
    let (found, later) = checker.check(&account, &repo, &url, &tips).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!((found[0].what.as_str(), found[0].path.as_str(), found[0].commit.len()), ("bot", "a b.txt", 40));
    assert!(!text(&found[0]).contains(SECRET));

    let (found, _) = checker.check(&account, &repo, &url, &later).unwrap();
    assert!(found.is_empty());

    // A repository known only by its tips, one of them on a branch that never moved.
    git(&work, &["push", "-q", &url, "HEAD:refs/heads/still"]);
    let seeded = checker.tips_only(&account, &url).unwrap();
    commit("b.txt", &format!("{SECRET}\n"), "four");
    let empty = Checker { cache: &dir.join("cache2"), matcher: Matcher::new(&prints), shapes: Shapes::default(), key: "key" };
    std::fs::create_dir(empty.cache).unwrap();
    let (found, later) = empty.check(&account, &repo, &url, &seeded).unwrap();
    assert_eq!(found.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["b.txt"]);

    // The old tip is gone after a force-push; the secret in a commit message is still seen.
    git(&work, &["commit", "-q", "--amend", "-m", &format!("oops {SECRET}")]);
    git(&work, &["push", "-qf", &url, "HEAD:main"]);
    let (found, _) = empty.check(&account, &repo, &url, &later).unwrap();
    assert_eq!(found.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["(описание коммита)"]);
    std::fs::remove_dir_all(dir).unwrap();
}
