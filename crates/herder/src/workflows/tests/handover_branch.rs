use super::*;
use std::path::PathBuf;
use std::process::Command;

fn git(repo: &Path, args: &[&str]) {
    let out = Command::new("git").current_dir(repo)
        .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
        .args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

/// A provider whose first worker commits half of the item on its own branch before it
/// is cut off by a used-up limit; the reader below reports that limit.
struct CommittingChild(Arc<RetryingChild>, Option<PathBuf>);

impl ApplicationPort for CommittingChild {
    fn call<'a>(&'a self, identity: &'a ConnectionIdentity, request: catalog::Request) -> ApplicationFuture<'a> {
        if let (Some(repo), catalog::Request::Deliver(_)) = (&self.1, &request)
            && !self.0.0.lock().unwrap().iter().any(|e| e["op"] == "deliver")
        {
            let tree = repo.with_file_name("wt-item-x");
            git(repo, &["worktree", "add", "-q", "-b", "fix/item-x", tree.to_str().unwrap()]);
            fs::write(tree.join("half.txt"), "half").unwrap();
            git(&tree, &["add", "half.txt"]);
            git(&tree, &["commit", "-q", "-m", "half of item-x"]);
            fs::write(tree.join("draft.rs"), "token=sk-abcdefgh12345678").unwrap();
        }
        self.0.call(identity, request)
    }
}

const PROMPT: &str = "item-x: you do this one item of the shared list \"proj\".\n\nDo it.";

async fn second_prompt(commit: bool) -> (String, PathBuf) {
    let directory = tempfile::tempdir().unwrap();
    let repo = directory.path().join("repo");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
    let child = Arc::new(RetryingChild::default());
    let port = Arc::new(CommittingChild(child.clone(), commit.then(|| repo.clone())));
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap().with_host(WorkflowHost {
        identity: principal(), create: port.clone(), create_resolver: None, deliver: port,
        mcp: RelayLink::off(RelayOffReason::NoPin), callback: None,
        reader: Arc::new(RetryObservation { events: child.clone(), error: "usage limit reached", terminal: true }),
        instance_ref: "test-instance".into(), cwd: directory.path().to_string_lossy().into_owned(), reads: OnceLock::new(),
    });
    let route = json!([{"model":"sol","cwd":repo},{"model":"terra","cwd":repo}]);
    let source = format!("async function main() {{ return await ask({}, {{ route: {route} }}); }}", json!(PROMPT));
    let run = application.start_run("hand-out".into(), source, Value::Null).unwrap();
    let done = terminal_with_ticks(&application, &run.id).await;
    assert_eq!(done.result, Some(json!("done")), "{done:?}");
    let events = child.0.lock().unwrap().clone();
    let delivered: Vec<_> = events.iter().filter(|e| e["op"] == "deliver").collect();
    assert_eq!(events.iter().filter(|e| e["op"] == "create").nth(1).unwrap()["model"], "terra");
    (delivered[1]["text"].as_str().unwrap().to_owned(), directory.keep())
}

#[tokio::test]
async fn the_next_model_gets_the_branch_commit_and_what_is_left() {
    let (prompt, root) = second_prompt(true).await;
    let tree = root.join("wt-item-x");
    for part in ["fix/item-x", "half of item-x", "left a commit", tree.to_str().unwrap(), "draft.rs", PROMPT] {
        assert!(prompt.contains(part), "{part}: {prompt}");
    }
    assert!(!prompt.contains("sk-abcdefgh12345678"), "{prompt}");
    let _ = fs::remove_dir_all(root);
}

#[tokio::test]
async fn without_a_branch_the_prompt_is_as_today() {
    let (prompt, root) = second_prompt(false).await;
    assert_eq!(prompt, format!("{PROMPT}\n\nPrevious worker handoff. The previous worker may have left commits; check git log.\nleft a commit"));
    let _ = fs::remove_dir_all(root);
}
