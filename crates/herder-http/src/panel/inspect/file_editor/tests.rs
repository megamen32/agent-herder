use super::*;
use std::process::Command;

fn git(cwd: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args([
            "-c",
            "user.name=Fixture agent",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn event(cwd: &str, path: &str, content: &str) -> Value {
    json!({"role":"assistant","id":"fixture-edit","parts":[
        {"type":"tool_call","name":"apply_patch","call_id":"c","cwd":cwd,
         "input":format!("*** Begin Patch\n*** Add File: {path}\n+{content}\n*** End Patch")},
        {"type":"tool_result","name":"apply_patch","call_id":"c","timestamp":"2027-01-02T00:00:00Z",
         "output":format!("Success. Updated the following files:\nA {path}")},
    ]})
}

#[test]
fn literal_checkout_path_and_receipt_parsers() {
    for (raw, expected) in [
        ("./a.txt", Some("a.txt")),
        ("/fixture/a.txt", Some("a.txt")),
        ("x/[a].txt", Some("x/[a].txt")),
        ("../a.txt", None),
        ("/other/a.txt", None),
        (".git/config", None),
        ("a/../b", None),
        ("", None),
    ] {
        assert_eq!(
            relative("/fixture", raw)
                .as_ref()
                .and_then(|path| path.to_str()),
            expected,
            "{raw}"
        );
    }
    assert!(bound_path(
        "/fixture",
        "a.txt",
        Some("/fixture"),
        Path::new("a.txt")
    ));
    assert!(!bound_path("/fixture", "a.txt", None, Path::new("a.txt")));
    assert!(bound_path(
        "/fixture",
        "/fixture/a.txt",
        None,
        Path::new("a.txt")
    ));
    assert_eq!(dirty_status(""), Some(false));
    assert_eq!(dirty_status(" M a.txt\0"), Some(true));
    assert_eq!(dirty_status("?? a.txt\0?? b.txt\0"), None);
    assert_eq!(dirty_status("malformed"), None);
    let valid = format!(
        "{}\0Fixture agent\02026-12-30T00:00:00Z\02026-12-30T00:01:00Z\n",
        "a".repeat(40)
    );
    let fact = commit(&valid).unwrap();
    assert_eq!(fact.author, "Fixture agent");
    assert!(commit("no history").is_none());
    assert!(commit(&valid.replace("Fixture agent", "bad\nname")).is_none());
    assert!(stamp("nonsense").is_none());
    assert_eq!(
        add_patch("*** Begin Patch\n*** Add File: a\n+one\n+\n*** End Patch"),
        Some(("a", b"one\n\n".to_vec()))
    );
    assert!(add_patch("*** Begin Patch\n*** Update File: a\n+one\n*** End Patch").is_none());
    assert!(
        add_patch("*** Begin Patch\n*** Add File: a\n+one\n*** Add File: b\n+two\n*** End Patch")
            .is_none()
    );
}

#[test]
fn only_linked_successful_whole_write_is_evidence() {
    let wanted = Path::new("local.txt");
    let edit = event("/fixture", "local.txt", "actual content");
    let expected = recorded_edit(&[edit.clone()], true, "/fixture", wanted).unwrap();
    assert_eq!(expected.bytes, b"actual content\n");
    assert_eq!(call_id(&edit["parts"][0]), Some("c"));
    assert!(write_mentions(&edit["parts"][0], "/fixture", wanted));
    assert!(recorded_edit(&[edit.clone()], false, "/fixture", wanted).is_none());
    for (part, key, wrong) in [
        (0, "cwd", json!("/other")),
        (1, "call_id", json!("different")),
        (1, "error", json!(true)),
        (
            1,
            "output",
            json!("Success. Updated the following files:\nA other.txt"),
        ),
        (1, "timestamp", json!("bad")),
        (0, "name", json!("read")),
    ] {
        let mut bad = edit.clone();
        bad["parts"][part][key] = wrong;
        assert!(
            recorded_edit(&[bad], true, "/fixture", wanted).is_none(),
            "{key}"
        );
    }
    let later = json!({"role":"assistant","parts":[{"type":"tool_call","name":"Edit",
        "input":{"file_path":"/fixture/local.txt","new_string":"uncertain"}}]});
    assert!(recorded_edit(&[edit.clone(), later], true, "/fixture", wanted).is_none());
    let read = json!({"role":"assistant","parts":[{"type":"tool_call","name":"read",
        "input":{"file_path":"/fixture/local.txt"}}]});
    assert!(recorded_edit(&[edit, read], true, "/fixture", wanted).is_some());
}

#[test]
fn attribution_never_uses_an_old_or_mismatched_edit() {
    let c = || Commit {
        id: "a".repeat(40),
        author: "Fixture agent".into(),
        authored_at: "2026-12-30T00:00:00Z".into(),
        committed_at: "2026-12-30T00:01:00Z".into(),
    };
    let edit = |at: &str| RecordedEdit {
        at: at.into(),
        bytes: b"actual".to_vec(),
    };
    let got = answer(
        "a",
        Some(false),
        Some(c()),
        None,
        None,
        "session",
        "unknown",
    );
    assert_eq!(got["lastEditor"]["kind"], "commit");
    let got = answer(
        "a",
        Some(true),
        Some(c()),
        Some(edit("2026-12-29T00:00:00Z")),
        Some(b"actual".to_vec()),
        "session",
        "unknown",
    );
    assert_eq!(got["lastEditor"]["kind"], "unknown");
    let got = answer(
        "a",
        Some(true),
        Some(c()),
        Some(edit("2027-01-01T00:00:00Z")),
        Some(b"changed by person".to_vec()),
        "session",
        "unknown",
    );
    assert_eq!(got["lastEditor"]["kind"], "unknown");
    assert_eq!(got["committed"]["author"], "Fixture agent");
    let got = answer(
        "a",
        Some(true),
        Some(c()),
        Some(edit("2027-01-01T00:00:00Z")),
        Some(b"actual".to_vec()),
        "session",
        "unknown",
    );
    assert_eq!(got["lastEditor"]["kind"], "session");
}

#[tokio::test]
async fn actual_git_file_attribution_distinguishes_three_cases_and_remote() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path();
    git(repo, &["init", "--quiet"]);
    std::fs::write(repo.join("committed[1].txt"), "first\n").unwrap();
    std::fs::write(repo.join("person.txt"), "before\n").unwrap();
    git(repo, &["add", "--", "committed[1].txt", "person.txt"]);
    git(repo, &["commit", "--quiet", "-m", "fixture"]);
    let head = git(repo, &["rev-parse", "HEAD"]);
    std::fs::write(repo.join("local.txt"), "actual content\n").unwrap();
    std::fs::write(repo.join("person.txt"), "changed outside record\n").unwrap();
    let cwd = repo.to_str().unwrap();
    let session =
        json!({"id":"fixture-session","harness":"codex","hostId":"fixture-local","cwd":cwd});
    let messages = [event(cwd, "local.txt", "actual content")];
    let committed = inspect(
        &session,
        &messages,
        true,
        "fixture-local",
        "committed[1].txt",
    )
    .await;
    assert_eq!(committed["lastEditor"]["kind"], "commit", "{committed}");
    assert_eq!(committed["lastEditor"]["author"], "Fixture agent");
    assert_eq!(committed["lastEditor"]["commit"], head);
    let local = inspect(&session, &messages, true, "fixture-local", "local.txt").await;
    assert_eq!(local["lastEditor"]["kind"], "session", "{local}");
    assert_eq!(local["lastEditor"]["sessionId"], "fixture-session");
    let person = inspect(&session, &messages, true, "fixture-local", "person.txt").await;
    assert_eq!(person["lastEditor"]["kind"], "unknown");
    assert_eq!(person["committed"]["author"], "Fixture agent");
    std::fs::write(repo.join("local.txt"), "another writer\n").unwrap();
    let changed = inspect(&session, &messages, true, "fixture-local", "local.txt").await;
    assert_eq!(changed["lastEditor"]["kind"], "unknown");
    assert_eq!(
        inspect(&session, &messages, true, "wrong-host", "person.txt").await["lastEditor"]["reason"],
        "nonlocal_checkout"
    );
    assert_eq!(
        inspect(&session, &messages, true, "fixture-local", "../escape").await["lastEditor"]["reason"],
        "invalid_path"
    );
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(repo.join("person.txt"), repo.join("link.txt")).unwrap();
        assert_eq!(
            inspect(&session, &messages, true, "fixture-local", "link.txt").await["lastEditor"]["reason"],
            "file_unavailable"
        );
    }
}
