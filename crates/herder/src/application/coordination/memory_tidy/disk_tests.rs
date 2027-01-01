use super::super::policy_tests::{evidence, proposal, record};
use super::*;
use serde_json::json;

#[test]
fn digest_uses_two_lowercase_hex_digits_per_byte() {
    assert_eq!(
        hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

fn make_proposal(repo: &Repo, project: &str, at: u64, changes: serde_json::Value) -> Proposal {
    let snapshot = repo.snapshot(project, at).unwrap();
    Proposal {
        project: project.to_owned(),
        fingerprint: snapshot.fingerprint,
        evidence: evidence(),
        changes: proposal(changes),
        scan_through: at,
        seen: BTreeMap::new(),
        can_tidy: snapshot.can_tidy,
    }
}

#[test]
fn two_runs_and_one_revert_preserve_unrelated_work_and_restore_the_preimage() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    checked(git(root, &["init", "-q"]).unwrap()).unwrap();
    checked(git(root, &["config", "user.name", "Memory fixture"]).unwrap()).unwrap();
    checked(git(root, &["config", "user.email", "fixture@example.test"]).unwrap()).unwrap();
    for project in ["one", "two"] {
        fs::create_dir(root.join(project)).unwrap();
        fs::write(root.join(project).join(INDEX), "# Memory\n").unwrap();
    }
    fs::write(root.join("README.md"), "# Test\n").unwrap();
    checked(git(root, &["add", "--all"]).unwrap()).unwrap();
    let commit = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["commit", "-qm", "Old index"])
        .env("GIT_AUTHOR_DATE", "2026-12-27T00:00:00Z")
        .env("GIT_COMMITTER_DATE", "2026-12-27T00:00:00Z")
        .output()
        .unwrap();
    checked(commit).unwrap();
    for project in ["one", "two"] {
        let mut index = "# Memory\n".to_owned();
        for n in 0..10 {
            let name = format!("fixture-{n}");
            fs::write(
                root.join(project).join(format!("{name}.md")),
                record(&name, &format!("temporary record {n}"), false),
            )
            .unwrap();
            index.push_str(&format!("- [{name}]({name}.md): temporary\n"));
        }
        fs::write(root.join(project).join(INDEX), index).unwrap();
    }
    fs::write(root.join("README.md"), "Another agent's staged edit\n").unwrap();
    checked(git(root, &["add", "--", "README.md"]).unwrap()).unwrap();

    let repo = Repo::open(root.to_owned()).unwrap();
    let at = chrono::DateTime::parse_from_rfc3339("2026-12-30T00:00:00Z")
        .unwrap()
        .timestamp_millis() as u64;
    let before = repo.snapshot("one", at).unwrap();
    assert!(before.can_tidy);
    let add_and_delete = json!([
        {"op":"add","file":"lesson.md","reason":"generalizable trap","fact":{
            "title":"One trap","description":"summary","body":"Avoid the old route","kind":"trap","source":0}},
        {"op":"delete","file":"fixture-1.md","reason":"work verified complete"}
    ]);
    let first = repo
        .apply(
            "first",
            vec![
                make_proposal(&repo, "one", at, add_and_delete.clone()),
                make_proposal(&repo, "two", at, add_and_delete),
            ],
            at,
            Report::default(),
        )
        .unwrap();
    assert_eq!(
        first.projects["one"],
        Counts {
            added: 1,
            rewritten: 0,
            deleted: 1
        }
    );
    assert_eq!(first.projects["one"], first.projects["two"]);
    let undo = first.undo.unwrap();
    let diff = checked(git(root, &["show", "--format=", "--name-status", &undo]).unwrap()).unwrap();
    let diff = String::from_utf8(diff).unwrap();
    assert!(diff.contains("A\tone/lesson.md") && diff.contains("D\ttwo/fixture-1.md"));
    assert!(!diff.contains("README.md"));
    let replay = repo.apply("first", vec![], at, Report::default()).unwrap();
    assert_eq!(replay.undo.as_deref(), Some(undo.as_str()));
    assert_eq!(replay.projects, first.projects);

    let second = repo.snapshot("one", at + 1).unwrap();
    assert!(!second.can_tidy);
    let second = repo
        .apply(
            "second",
            vec![make_proposal(&repo, "one", at + 1, json!([]))],
            at + 1,
            Report::default(),
        )
        .unwrap();
    assert_eq!(second.projects["one"], Counts::default());
    assert!(second.undo.is_none());
    let head = checked(git(root, &["rev-parse", "HEAD"]).unwrap()).unwrap();
    assert_eq!(String::from_utf8(head).unwrap().trim(), undo);

    // Revert itself requires a clean index; the workflow had left the other edit staged.
    let staged = checked(git(root, &["diff", "--cached", "--name-only"]).unwrap()).unwrap();
    assert_eq!(staged, b"README.md\n");
    checked(git(root, &["restore", "--staged", "--", "README.md"]).unwrap()).unwrap();
    checked(git(root, &["revert", "--no-edit", &undo]).unwrap()).unwrap();
    let after_undo = repo.snapshot("one", at + 2).unwrap();
    assert!(!after_undo.files.contains_key("lesson.md"));
    assert_eq!(
        after_undo.files["fixture-1.md"],
        before.files["fixture-1.md"]
    );
    assert_eq!(after_undo.files[INDEX], before.files[INDEX]);
    assert_eq!(
        fs::read_to_string(root.join("README.md")).unwrap(),
        "Another agent's staged edit\n"
    );
}
