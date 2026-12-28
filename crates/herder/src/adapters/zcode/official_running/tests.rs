use super::*;
use serde_json::json;

fn task(id: &str, path: &str) -> Task {
    Task {
        session_id: id.into(),
        workspace_path: path.into(),
        workspace_identity: None,
    }
}

fn lineage(id: &str, parent: Option<&str>, dir: Option<&str>) -> Lineage {
    Lineage {
        session_id: id.into(),
        parent_id: parent.map(Into::into),
        directory: dir.map(Into::into),
    }
}

#[test]
fn ready_requires_ready_state_positive_pid_and_safe_integers() {
    let cases = [
        (
            json!({"state":"ready","pid":12,"generation":3}),
            Ok(Proof {
                pid: 12,
                generation: 3,
            }),
        ),
        (
            json!({"state":"ready","pid":12,"generation":0}),
            Ok(Proof {
                pid: 12,
                generation: 0,
            }),
        ),
        (
            json!({"state":"starting","pid":12,"generation":3}),
            Err(Unavailable::NotReady),
        ),
        (
            json!({"state":"ready","pid":0,"generation":3}),
            Err(Unavailable::NotReady),
        ),
        (
            json!({"state":"ready","pid":1.5,"generation":3}),
            Err(Unavailable::NotReady),
        ),
        (
            json!({"state":"ready","pid":12}),
            Err(Unavailable::NotReady),
        ),
        (
            json!({"state":"ready","pid":12,"generation":9007199254740993i64}),
            Err(Unavailable::NotReady),
        ),
        (
            json!({"state":"ready","pid":12,"generation":i64::MIN}),
            Err(Unavailable::NotReady),
        ),
        (
            json!({"state":"ready","pid":i64::MIN,"generation":3}),
            Err(Unavailable::NotReady),
        ),
        (
            json!({"state":"ready","pid":12,"generation":-9007199254740991i64}),
            Ok(Proof {
                pid: 12,
                generation: -9007199254740991,
            }),
        ),
        (json!(null), Err(Unavailable::NotReady)),
    ];
    for (input, expected) in cases {
        assert_eq!(ready(&input), expected, "{input}");
    }
}

#[test]
fn reply_accepts_only_the_matching_ok_answer() {
    let cases = [
        (
            json!({"id":"a","ok":true,"result":[1]}),
            "a",
            Ok(json!([1])),
        ),
        (
            json!({"id":"b","ok":true,"result":[1]}),
            "a",
            Err(Unavailable::Rejected),
        ),
        (
            json!({"id":"a","ok":false,"result":[1]}),
            "a",
            Err(Unavailable::Rejected),
        ),
        (
            json!({"id":"a","ok":"true"}),
            "a",
            Err(Unavailable::Rejected),
        ),
    ];
    for (input, id, expected) in cases {
        assert_eq!(reply(&input, id), expected, "{input}");
    }
}

#[test]
fn tasks_validate_every_row_or_reject_the_answer() {
    let ok = json!([{"sessionId":"s1","workspacePath":"/repo"}]);
    assert_eq!(tasks(&ok), Ok(vec![task("s1", "/repo")]));
    let identity = json!([{"sessionId":"s1","workspacePath":"/repo","workspaceIdentity":"dev:1"}]);
    assert_eq!(
        tasks(&identity),
        Ok(vec![Task {
            session_id: "s1".into(),
            workspace_path: "/repo".into(),
            workspace_identity: Some("dev:1".into()),
        }])
    );
    let bad = [
        json!({"sessionId":"s1","workspacePath":"/repo"}),
        json!([{"sessionId":"","workspacePath":"/repo"}]),
        json!([{"sessionId":"s1","workspacePath":"repo"}]),
        json!([{"sessionId":"s1"}]),
        json!([{"sessionId":"s1","workspacePath":"/repo","workspaceIdentity":null}]),
        json!([{"sessionId":"s1","workspacePath":"/repo","workspaceIdentity":3}]),
        json!([null]),
        json!([{"sessionId":"s1","workspacePath":"/repo"}, {"sessionId":2,"workspacePath":"/x"}]),
    ];
    for input in bad {
        assert_eq!(tasks(&input), Err(Unavailable::InvalidTasks), "{input}");
    }
}

#[test]
fn normalize_resolves_dot_segments_and_trailing_slashes() {
    let cases = [
        ("/a/b/../c/", "/a/c"),
        ("/a/./b", "/a/b"),
        ("/a/b/", "/a/b"),
        ("/", "/"),
    ];
    for (input, expected) in cases {
        assert_eq!(normalize(input), PathBuf::from(expected), "{input}");
    }
}

#[test]
fn parent_is_known_only_when_lineage_directory_matches_the_workspace() {
    let tasks = vec![task("s1", "/repo/")];
    let cases: Vec<(Vec<Lineage>, Parent)> = vec![
        (vec![], Parent::Unknown),
        (
            vec![lineage("s1", Some("p"), Some("/repo"))],
            Parent::Known(Some("p".into())),
        ),
        (
            vec![lineage("s1", Some(""), Some("/repo/x/.."))],
            Parent::Known(None),
        ),
        (
            vec![lineage("s1", None, Some("/repo"))],
            Parent::Known(None),
        ),
        (
            vec![lineage("s1", Some("p"), Some("/other"))],
            Parent::Unknown,
        ),
        (vec![lineage("s1", Some("p"), None)], Parent::Unknown),
        (
            vec![lineage("s2", Some("p"), Some("/repo"))],
            Parent::Unknown,
        ),
    ];
    for (rows, expected) in cases {
        let got = entries(tasks.clone(), &rows);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].parent, expected, "{rows:?}");
    }
}

#[test]
fn decide_proves_every_listed_task_for_the_unchanged_generation() {
    let proof = Proof {
        pid: 7,
        generation: 2,
    };
    let after = json!({"state":"ready","pid":7,"generation":2});
    let running = decide(proof, vec![task("s1", "/repo")], &after, &[], 1_000).unwrap();
    assert_eq!(running.observed_at_ms, 1_000);
    assert_eq!(running.expires_at_ms, 1_000 + EXPIRY_MS);
    assert_eq!(running.proof, proof);
    assert_eq!(running.entries.len(), 1);
    assert_eq!(running.entries[0].parent, Parent::Unknown);
}

#[test]
fn decide_proves_nothing_when_the_generation_moved_or_the_runtime_stopped() {
    let proof = Proof {
        pid: 7,
        generation: 2,
    };
    let cases = [
        json!({"state":"ready","pid":8,"generation":2}),
        json!({"state":"ready","pid":7,"generation":3}),
        json!({"state":"stopping","pid":7,"generation":2}),
        json!(null),
    ];
    for after in cases {
        assert_eq!(
            decide(proof, vec![task("s1", "/repo")], &after, &[], 1_000),
            Err(Unavailable::GenerationChanged),
            "{after}"
        );
    }
}
