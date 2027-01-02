use super::*;

#[test]
fn effort_defaults_precedence_and_aliases_are_pure() {
    assert_eq!(
        effective_effort(Some("gpt-6.1-terra"), None, None).unwrap(),
        Some("high".into())
    );
    assert_eq!(
        effective_effort(Some("gpt-6.2-sol"), None, None).unwrap(),
        Some("medium".into())
    );
    assert_eq!(
        effective_effort(Some("astra-mini"), None, None).unwrap(),
        Some("low".into())
    );
    assert_eq!(
        effective_effort(Some("sol"), Some("light"), Some("high")).unwrap(),
        Some("low".into())
    );
    assert_eq!(
        effective_effort(Some("sol"), Some("low"), Some("bogus")).unwrap(),
        Some("low".into())
    );
    assert_eq!(
        effective_effort(Some("sol"), None, Some("high")).unwrap(),
        Some("high".into())
    );
    assert_eq!(effective_effort(Some("other"), None, None).unwrap(), None);
    assert!(
        effective_effort(Some("sol"), Some("invalid"), None)
            .unwrap_err()
            .contains("invalid workflow reasoning effort")
    );
    assert!(native_dispatch(None, false));
    assert!(!native_dispatch(None, true));
    assert!(!native_dispatch(Some("opencode"), false));
    assert!(native_dispatch(Some("CoDeX"), true));
    let forward = !manifest::caps("custom-reader").model_at_create;
    assert_eq!(model_for_create(false, forward, Some("remote-model")), Some("remote-model".into()));
    assert_eq!(model_for_create(false, false, Some("local-model")), None);
}

#[tokio::test]
async fn string_workflow_arguments_keep_the_original_request_key_digest() {
    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let raw = r#"{"first":"decoded"}"#;
    let job = application
        .start_run(
            "workflow-name".into(),
            "export default async function main() { return 1; }".into(),
            Value::String(raw.into()),
        )
        .unwrap();
    assert_eq!(
        job.request_key,
        format!(
            "workflow-name:revision:0:default:{}",
            digest(Value::String(raw.into()).to_string().as_bytes())
        )
    );
    let retry = application
        .start_run(
            "workflow-name".into(),
            "export default async function main() { return 1; }".into(),
            Value::String(raw.into()),
        )
        .unwrap();
    assert_eq!(retry.id, job.id);
}

#[test]
fn string_workflow_arguments_reuse_a_legacy_normalized_run() {
    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let raw = r#"{"first":"decoded"}"#;
    let legacy_key = format!(
        "workflow-name:{}",
        digest(json!({"first":"decoded"}).to_string().as_bytes())
    );
    let legacy = application
        .jobs
        .start("workflow", legacy_key, None)
        .unwrap();
    let retry = application
        .start_run(
            "workflow-name".into(),
            "export default async function main() { return 1; }".into(),
            Value::String(raw.into()),
        )
        .unwrap();
    assert_eq!(retry.id, legacy.id);
}

#[tokio::test]
async fn string_workflow_arguments_prefer_exact_run_over_normalized_run() {
    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let raw = r#"{"first":"decoded"}"#;
    let string_run = application
        .start_run(
            "workflow-name".into(),
            "export default async function main() { return 1; }".into(),
            Value::String(raw.into()),
        )
        .unwrap();
    let object_run = application
        .start_run(
            "workflow-name".into(),
            "export default async function main() { return 1; }".into(),
            json!({"first":"decoded"}),
        )
        .unwrap();
    assert_ne!(string_run.id, object_run.id);
    let retry = application
        .start_run(
            "workflow-name".into(),
            "export default async function main() { return 1; }".into(),
            Value::String(raw.into()),
        )
        .unwrap();
    assert_eq!(retry.id, string_run.id);
}

#[test]
fn structured_answers_are_extracted_and_validated() {
    let schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["ok"],
        "properties": {"ok": {"type": "boolean"}}
    });
    for answer in [
        r#"{"ok":true}"#,
        "```json\n{\"ok\":true}\n```",
        "The result is {\"ok\":true}.",
    ] {
        assert_eq!(
            parse_structured(answer, &schema).unwrap(),
            json!({"ok": true})
        );
    }
    assert!(parse_structured("VERDICT : OK", &schema).is_err());
    let errors = parse_structured(r#"{"ok":"yes"}"#, &schema).unwrap_err();
    assert!(!errors.is_empty());
}

#[test]
fn completion_reader_does_not_repeat_the_same_assistant_message() {
    assert_eq!(
        take_unseen_completion(None, "answer-1", Some(r#"{"wrong":true}"#.into()),),
        Some(WorkflowCompletion {
            message_id: "answer-1".into(),
            text: r#"{"wrong":true}"#.into(),
        })
    );
    assert_eq!(
        take_unseen_completion(
            Some("answer-1"),
            "answer-1",
            Some(r#"{"wrong":true}"#.into()),
        ),
        None
    );
    assert_eq!(
        take_unseen_completion(Some("answer-1"), "answer-2", Some(r#"{"ok":true}"#.into()),),
        Some(WorkflowCompletion {
            message_id: "answer-2".into(),
            text: r#"{"ok":true}"#.into(),
        })
    );
    assert_eq!(
        take_unseen_completion(Some("answer-2"), "answer-2", Some(r#"{"ok":true}"#.into()),),
        None,
        "the message cursor must survive an owner restart"
    );
}

#[tokio::test]
async fn completion_cursor_is_forwarded_after_schema_correction() {
    let directory = tempfile::tempdir().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let cursors = Arc::new(Mutex::new(Vec::new()));
    let child = Arc::new(RecordingChild(Arc::clone(&requests)));
    let application = Arc::new(
        WorkflowApplication::open(&directory.path().join("owner.db"))
            .unwrap()
            .with_host(WorkflowHost {
                identity: principal(),
                create: child.clone(),
                create_resolver: None,
                deliver: child,
                mcp: RelayLink::off(RelayOffReason::NoPin),
                callback: None,
                reader: Arc::new(CursorAwareCompletion(Arc::clone(&cursors))),
                instance_ref: "test-instance".into(),
                cwd: directory.path().to_string_lossy().into_owned(),
                reads: OnceLock::new(),
            }),
    );
    let job = application
        .start_run(
            "completion-cursor".into(),
            r#"export default async function main() {
                    return await ask("return json", { schema: {
                        type: "object", additionalProperties: false, required: ["ok"],
                        properties: { ok: { type: "boolean" } }
                    }, route: [{ model: "gpt-6.1-terra", harness: "codex" }] });
                }"#
            .into(),
            Value::Null,
        )
        .unwrap();
    let done = terminal_with_ticks(&application, &job.id).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    assert_eq!(done.result, Some(json!({"ok": true})));
    assert_eq!(
        *cursors.lock().unwrap(),
        vec![None, Some("answer-1".into())]
    );
    assert_eq!(
        done.metadata.unwrap()["dispatch"]["0:agent.ask"]["last_message_id"],
        json!("answer-2")
    );
}

#[test]
fn review_schema_is_available_to_workflows() {
    assert_eq!(
        run_step(
            "async function main() { return REVIEW_SCHEMA; }",
            &Journal::new(),
            &Value::Null,
        ),
        StepResult::Completed(json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["verdict", "findings"],
            "properties": {
                "verdict": {"enum": ["approve", "request_changes"]},
                "findings": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["file", "line", "severity", "message", "fix"],
                        "properties": {
                            "file": {"type": "string"},
                            "line": {"type": "integer"},
                            "severity": {"enum": ["blocker", "major", "minor"]},
                            "message": {"type": "string"},
                            "fix": {"type": "string"}
                        }
                    }
                }
            }
        }))
    );
}

#[test]
fn custom_review_schema_preserves_mandatory_fields() {
    let source = r#"async function main() {
            return await review({
                path: 'repo', base: 'main', head: 'head', focus: 'bugs', acceptance: 'safe',
                schema: {
                    required: ['verdict'],
                    properties: { verdict: { $ref: '#/$defs/approve' } },
                    $defs: { approve: { const: 'approve' } }
                }
            });
        }"#;
    let mut journal = Journal::new();
    add(
        &mut journal,
        "0:git",
        json!({
            "files": [{"path": "file.txt"}], "diff": "complete", "truncated": false,
        }),
    );
    let StepResult::Suspended(pending) = run_step(source, &journal, &Value::Null) else {
        panic!("expected a review ask");
    };
    let args = &pending[0].args;
    let parse_answer = |answer| {
        parse_structured_with_constraint(answer, &args["schema"], args.get("schema_constraint"))
    };
    assert!(parse_answer(r#"{"verdict":"approve"}"#).is_err());
    assert!(parse_answer(r#"{"verdict":"request_changes","findings":[]}"#).is_err());
    let answer = parse_answer(r#"{"verdict":"approve","findings":[]}"#).unwrap();
    add(&mut journal, &pending[0].key, answer.clone());
    assert_eq!(
        run_step(source, &journal, &Value::Null),
        StepResult::Completed(answer)
    );
}

#[test]
fn full_review_refuses_a_truncated_file() {
    let report = json!({
        "files": [{"path": "large.rs", "status": "M", "additions": 1, "deletions": 0}],
        "diff": "partial",
        "truncated": true,
        "omitted": ["large.rs"]
    });
    let mut journal = Journal::new();
    journal.insert(
        "0:git".into(),
        JournalValue::Ok {
            ok: true,
            value: report.clone(),
            rev: 0,
            issued_rev: 0,
        },
    );
    journal.insert(
        "1:git".into(),
        JournalValue::Ok {
            ok: true,
            value: report,
            rev: 0,
            issued_rev: 0,
        },
    );
    let result = run_step(
        "async function main() { return await review({ path: 'repo', base: 'main', head: 'head', focus: 'bugs', acceptance: 'safe', mode: 'full' }); }",
        &journal,
        &Value::Null,
    );
    assert!(
        matches!(result, StepResult::Failed(ref error) if error.contains("full review input is truncated")),
        "{result:?}"
    );
}

#[test]
fn review_run_step_dispatches_agent_for_an_untruncated_diff() {
    let report = json!({
        "files": [{"path": "src/lib.rs", "status": "M", "additions": 1, "deletions": 0}],
        "diff": "@@ -1 +1 @@\n-old\n+new\n",
        "truncated": false,
        "omitted": []
    });
    let mut journal = Journal::new();
    journal.insert(
        "0:git".into(),
        JournalValue::Ok {
            ok: true,
            value: report,
            rev: 0,
            issued_rev: 0,
        },
    );
    let result = run_step(
        "async function main() { return await review({ path: '/tmp/worktree', base: 'main', head: 'head', focus: 'bugs', acceptance: 'safe' }); }",
        &journal,
        &Value::Null,
    );
    let StepResult::Suspended(pending) = result else {
        panic!("review should suspend for the model: {result:?}");
    };
    assert_eq!(pending[0].kind, "agent.ask");
    assert_eq!(pending[0].args["cwd"], "/tmp/worktree");
    assert!(
        pending[0].args["prompt"]
            .as_str()
            .unwrap()
            .contains("/tmp/worktree")
    );
}

#[test]
fn bounded_review_refuses_a_truncated_file() {
    let report = json!({
        "files": [{"path": "large.rs", "status": "M", "additions": 1, "deletions": 0}],
        "diff": "partial",
        "truncated": true,
        "omitted": ["large.rs"]
    });
    let mut journal = Journal::new();
    journal.insert(
        "0:git".into(),
        JournalValue::Ok {
            ok: true,
            value: report.clone(),
            rev: 0,
            issued_rev: 0,
        },
    );
    journal.insert(
        "1:git".into(),
        JournalValue::Ok {
            ok: true,
            value: report,
            rev: 0,
            issued_rev: 0,
        },
    );
    let result = run_step(
        "async function main() { return await review({ path: 'repo', base: 'main', head: 'head', focus: 'bugs', acceptance: 'safe' }); }",
        &journal,
        &Value::Null,
    );
    assert!(
        matches!(result, StepResult::Failed(ref error) if error.contains("bounded review input is truncated")),
        "{result:?}"
    );
}

#[test]
fn review_preserves_request_changes_without_findings() {
    let report = json!({
        "files": [{"path": "src/lib.rs", "status": "M", "additions": 1, "deletions": 0}],
        "diff": "complete",
        "truncated": false,
        "omitted": []
    });
    let mut journal = Journal::new();
    journal.insert(
        "0:git".into(),
        JournalValue::Ok {
            ok: true,
            value: report,
            rev: 0,
            issued_rev: 0,
        },
    );
    let source = "async function main() { return await review({ path: 'repo', base: 'main', head: 'head', focus: 'bugs', acceptance: 'safe' }); }";
    let StepResult::Suspended(pending) = run_step(source, &journal, &Value::Null) else {
        panic!("review should suspend for the model");
    };
    journal.insert(
        pending[0].key.clone(),
        JournalValue::Ok {
            ok: true,
            value: json!({"verdict":"request_changes","findings":[]}),
            rev: 0,
            issued_rev: 0,
        },
    );
    assert_eq!(
        run_step(source, &journal, &Value::Null),
        StepResult::Completed(json!({"verdict":"request_changes","findings":[]}))
    );
}
