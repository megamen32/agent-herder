use super::*;

const READ: &str = "fn read() {\n    open_file();\n    parse_all_lines();\n}\n";

fn run(root: &Path, args: &[&str]) {
    let done = Command::new("git").arg("-C").arg(root).args(["-c", "user.name=t", "-c", "user.email=t@t"]).args(args).output();
    assert!(done.unwrap().status.success(), "git {args:?}");
}

/// One path through a real checkout: an unrelated edit and a move ask nothing, a change of the fragment
/// asks one question with both texts, and the answer ends it.
#[test]
fn a_changed_fragment_asks_once_and_a_moved_one_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("agent-herder");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("a.rs"), READ).unwrap();
    std::fs::write(root.join("secret.env"), "TOKEN=parse_all_lines();").unwrap();
    run(&root, &["init", "-q"]);
    run(&root, &["add", "a.rs"]);
    run(&root, &["commit", "-qm", "one"]);
    let memory = dir.path().join("memory");
    let context = Context {
        now_ms: 0,
        at: "2026-12-23T00:00:00Z".into(),
        new_id: "m-1".into(),
        new_key: "k".into(),
        via: "test".into(),
        session: None,
        mark: None,
        public_base: String::new(),
        harnesses: Default::default,
    };
    let cwd = root.to_str().unwrap();
    let worktree = dir.path().join("linked");
    run(&root, &["worktree", "add", "--detach", worktree.to_str().unwrap()]);
    assert_eq!(memory_files::project(&worktree).as_deref(), Some("agent-herder"));
    let read = || call_in(&memory, "project_memory_read", json!({"cwd": cwd, "path": "a.rs"}), &context).unwrap()["records"][0].clone();
    let write = |args: Value| call_in(&memory, "project_memory_write", args, &context);

    let anchors = json!([{"file": "a.rs", "fragment": READ}]);
    let written = write(json!({"cwd": cwd, "me": "a", "text": "reads the file twice", "source": "#12", "anchors": anchors})).unwrap();
    assert_eq!(written["record"]["status"], "fresh", "{written}");

    std::fs::write(root.join("a.rs"), format!("use x;\n\n{READ}")).unwrap();
    assert_eq!(read()["status"], "fresh", "another place of the file changed");

    std::fs::write(root.join("b.rs"), READ).unwrap();
    std::fs::write(root.join("a.rs"), "use x;\n").unwrap();
    run(&root, &["add", "b.rs"]);
    let moved = read();
    assert_eq!((&moved["status"], &moved["moved"][0]["to"]), (&json!("fresh"), &json!("b.rs")), "{moved}");
    let there = call_in(&memory, "project_memory_read", json!({"cwd": cwd, "path": "b.rs"}), &context).unwrap();
    assert_eq!(there["records"][0]["id"], "m-1", "found by its new file: {there}");

    std::fs::remove_file(root.join("b.rs")).unwrap();
    let now = READ.replace("open_file", "open_cached");
    std::fs::write(root.join("a.rs"), &now).unwrap();
    let doubted = read();
    assert_eq!((&doubted["status"], &doubted["text"]), (&json!("doubted"), &json!("reads the file twice")));
    assert_eq!(doubted["changed"][0]["was"], READ);
    assert!(doubted["changed"][0]["now"].as_str().unwrap().contains("open_cached"), "{doubted}");

    write(json!({"cwd": cwd, "me": "b", "id": "m-1", "anchors": [{"file": "a.rs", "fragment": now}]})).unwrap();
    assert_eq!(read()["status"], "fresh", "the answer ends the question");
    std::fs::write(root.join("a.rs"), READ).unwrap();
    assert_eq!(read()["status"], "fresh", "another branch with the old text does not ask again");

    // An untracked file is never read, whatever the anchor says.
    let peek = json!([{"file": "secret.env", "fragment": "TOKEN=\nparse_all_lines();"}]);
    let peeked = write(json!({"cwd": cwd, "me": "a", "id": "p", "text": "x", "anchors": peek})).unwrap();
    assert_eq!(peeked["record"]["changed"][0]["now"], Value::Null, "{peeked}");
    // A machine without the checkout says so.
    let away = write(json!({"topic": "other", "me": "a", "text": "x", "anchors": anchors})).unwrap();
    assert_eq!(away["record"]["status"], "unchecked");
    assert!(memory.join("other/m-1.md").is_file());
    let read_topic = call_in(&memory, "project_memory_read", json!({"topic": "other"}), &context).unwrap();
    assert_eq!(read_topic["records"][0]["id"], "m-1");
    fs_write(memory.join("other/manual.md"), "---\nname: Manual\nmetadata:\n  type: project\n---\n\nSynthetic fact.");
    fs_write(memory.join("other/malformed.md"), "No metadata.");
    let read_topic = call_in(&memory, "project_memory_read", json!({"topic": "other", "query": "synthetic"}), &context).unwrap();
    assert_eq!(read_topic["records"][0]["id"], "manual");
    assert_eq!(read_topic["unparseable"], json!(["malformed.md"]));
    write(json!({"topic":"lessons","me":"a","id":"sample","text":"Example lesson","source":"test"})).unwrap();
    assert!(memory.join("common/sample.md").is_file());
    let lesson = call_in(&memory, "project_memory_read", json!({"topic":"lessons"}), &context).unwrap();
    assert_eq!(lesson["records"][0]["kind"], "lesson");
    for id in ["../../escape", ".hidden", "MEMORY", "README", "memory", "readme"] {
        for removed in [false, true] {
            let args = json!({"topic":"other","me":"a","id":id,"text":"x","removed":removed});
            assert_eq!(write(args).unwrap_err().code, "invalid_memory_id");
        }
    }
    assert_eq!(write(json!({"topic":"../../escape","me":"a","text":"x"})).unwrap_err().code, "invalid_topic");
    assert!(!dir.path().join("escape.md").exists());
}

#[test]
fn records_are_found_by_file_folder_and_words() {
    let memory = Memory {
        id: "limits".into(),
        text: "Reads Twice".into(),
        anchors: vec![Bound { file: "src/a.rs".into(), fragments: vec![] }],
        ..Memory::default()
    };
    for (path, query, expected) in [
        (None, None, true),
        (Some("src"), None, true),
        (Some("src/a.rs"), Some("twice"), true),
        (Some("src/a"), None, false),
        (None, Some("LIMITS"), true),
        (None, Some("other"), false),
    ] {
        assert_eq!(wanted(&memory, &[], path, query), expected, "{path:?} {query:?}");
    }
}

fn fs_write(path: impl AsRef<Path>, text: &str) {
    std::fs::write(path, text).unwrap();
}
