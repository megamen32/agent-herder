use super::*;
use crate::application::coordination::channel::{fold, standing, Standing};
use serde_json::{json, Value};

fn clock(now_ms: i64) -> Clock<'static> {
    Clock {
        now_ms,
        at: "2027-01-02T05:52:00Z",
        new_id: "blocked-test",
    }
}

fn channel(id: &str, text: &str, note: &str) -> Channel {
    fold(&[
        json!({"type":"task","id":"prerequisite","from":"author","text":"Repair the prerequisite","state":"open","size":"M"}),
        json!({"type":"task","id":id,"from":"author","text":text,"note":note,"state":"blocked","size":"L","at":"2026-12-31T05:46:00Z"}),
    ].iter().map(Value::to_string).collect::<Vec<_>>().join("\n"))
}

#[test]
fn recorded_stuck_items_all_get_a_review_and_a_concrete_transition() {
    // Read-only reconstruction at 02 Jan 08:52 MSK from the topic journals.
    // These are example structured decisions on the saved evidence, not hardcoded rules
    // about a repository or a model's expected wording.
    let cases = [
        ("gptadmin-oauth-503", "Investigate the intermittent OAuth 503", "24h monitoring completed; one real 503, root cause not proven",
            json!({"action":"split","note":"Keep the monitoring result; isolate the remaining investigation.","children":[{"text":"Correlate the single 503 with hub logs","title":"Сверить ошибку с журналом","size":"M"},{"text":"Document which evidence to retain on recurrence","title":"Сохранять данные об ошибках","size":"S"}]}), GoalState::Open),
        ("ci-gptadmin-haos-addons-398384127-52492711875.1", "Repair the standby image publisher", "Exact source pin PR https://github.com/megamen32/gptadmin-haos-addons/pull/3 merged; immutable historical source evidence remains missing",
            json!({"action":"defer","note":"The source pin landed; verify on the next official publisher run.","condition":"Next official publisher run produces fresh source evidence"}), GoalState::Open),
        ("pr-agent-herder-2098", "Repair the conflict in https://github.com/megamen32/agent-herder/pull/2098", "glm-max returned failed; GitHub now reports MERGED",
            json!({"action":"close","note":"GitHub reports #2098 merged as 86a7faa30f298; there is no conflict to fix."}), GoalState::Done),
        ("pr-grepmesh-246", "Repair the red checks on #246", "#248 merged as 016fc17fc and explicitly supersedes #246",
            json!({"action":"close","note":"The merged replacement #248 at 016fc17fc supersedes #246; no repair remains."}), GoalState::Done),
        ("np-whisper-fair-queue", "Roll out the fairness fix", "PR 15 merged; build and rollout prohibited until clearance in the k3s topic",
            json!({"action":"defer","note":"PR 15 is merged; do not build or roll out before clearance.","condition":"K3s coordinator clears the rollout in k3s"}), GoalState::Open),
        ("userio-poll-results-kept", "Keep read-only poll observations", "No authorized producer for the read-only poll observation; #234 only changed packaging",
            json!({"action":"after","note":"Resume with an authorized observation source once the prerequisite is ready.","dependency":"prerequisite"}), GoalState::Open),
        ("rust-server-replaces-node", "Finish the Rust migration", "PRs #107 and #110 are merged; browser bridge and rollout acceptance remain",
            json!({"action":"free","note":"Continue with the browser bridge acceptance on the existing Rust preview; do not reopen #107 or #110."}), GoalState::Open),
        ("dec30-deploy-status", "Deploy the delivered-status fix", "PR #216 already deployed; rollout complete, live image 1681757fc549",
            json!({"action":"close","note":"Live receipt: image 1681757fc549 became ready without restarts; don't redeploy."}), GoalState::Done),
        ("session-copies-live-and-gaps", "Check session copies live and cover the gaps", "#1968 was delivered, but no live TRAZ read proof",
            json!({"action":"free","note":"Verify a completed session nobody exported is readable through TRAZ before planning the remaining gaps."}), GoalState::Open),
    ];
    for (id, text, note, answer, expected) in cases {
        let c = channel(id, text, note);
        assert!(c.addresses.is_empty());
        let task = &c.tasks[id];
        assert!(eligible(&c, task, 0), "{id}");
        let decision: Decision = serde_json::from_value(answer.clone()).unwrap();
        let lines = decide(&c, task, decision, "herder-review-job", &clock(0)).unwrap();
        let line = &lines[0];
        assert_eq!(line.goal.state, Some(expected), "{id}");
        assert_eq!(line.goal.note.as_deref(), answer["note"].as_str(), "{id}");
        match answer["action"].as_str().unwrap() {
            "defer" => {
                assert_eq!(line.until.as_deref(), answer["condition"].as_str());
                assert!(line.due.as_ref().is_some_and(|date| !date.is_empty()));
            }
            "after" => assert_eq!(line.after.as_deref().unwrap(), ["prerequisite"]),
            "split" => {
                assert_eq!(lines.len(), 3);
                assert_eq!(lines[1].parent.as_deref(), Some(id));
            }
            _ => {}
        }
    }
}

#[test]
fn leases_retries_and_owner_questions_survive_folding_without_a_letter() {
    let c = channel("item", "Do the item", "Original reason");
    let task = &c.tasks["item"];
    let claim = claim(&c, task, "herder-review-job", &revision(task), 0).unwrap();
    let task = super::super::task::next_task(Some(task), claim).unwrap();
    assert_eq!(task.goal.note.as_deref(), Some("Original reason"));
    assert!(!eligible(&c, &task, 0));
    assert!(eligible(&c, &task, LEASE_MS + backoff(1)));
    assert!(can_answer(
        &c,
        &task,
        "herder-review-job",
        &revision(&task),
        0
    ));
    let edited = Task {
        goal: super::super::Goal {
            note: Some("New human finding".into()),
            ..task.goal.clone()
        },
        ..task.clone()
    };
    assert!(!can_answer(
        &c,
        &edited,
        "herder-review-job",
        &revision(&task),
        0
    ));
    assert!(!can_answer(
        &c,
        &task,
        "herder-review-job",
        &revision(&task),
        LEASE_MS
    ));
    for n in 1..5 {
        assert!(backoff(n + 1) > backoff(n));
    }
    assert_eq!(backoff(u32::MAX), backoff(7));

    let retry = decide(
        &c,
        &task,
        Decision::Retry {
            note: "Evidence unavailable".into(),
        },
        "herder-review-job",
        &clock(0),
    )
    .unwrap()
    .remove(0);
    let waited = super::super::task::next_task(Some(&task), retry).unwrap();
    assert!(!eligible(&c, &waited, backoff(1) - 1));
    assert!(eligible(&c, &waited, backoff(1)));
    assert!(!can_answer(
        &c,
        &waited,
        "herder-review-job",
        &revision(&waited),
        0
    ));
    let answer = Decision::Ask {
        note: "Only the owner can pick a scope".into(),
        question: "Какой вариант оставить?".into(),
        options: vec!["Первый".into(), "Второй".into()],
    };
    let asked = decide(&c, &task, answer, "herder-review-job", &clock(0))
        .unwrap()
        .remove(0);
    // The usual task fold uses the owner mark written by decide_task.
    let applied = super::super::decide_task(&c, "topic", asked, &clock(0)).unwrap();
    assert_eq!(applied.task.goal.state, GoalState::Blocked);
    assert!(!eligible(&c, &applied.task, i64::MAX));
    assert_eq!(standing(&c, &applied.task, 0), Standing::Waits);
    assert!(applied.reached.is_empty());
}

#[test]
fn rejects_stale_dependency_and_empty_proof() {
    let c = channel("item", "Work", "Old reason");
    let item = &c.tasks["item"];
    for answer in [
        Decision::After {
            note: "wait".into(),
            dependency: "item".into(),
        },
        Decision::After {
            note: "wait".into(),
            dependency: "not-in-the-topic".into(),
        },
        Decision::Close { note: " ".into() },
    ] {
        assert!(decide(&c, item, answer, "herder-review-job", &clock(0)).is_err());
    }
}

#[test]
fn a_split_is_folded_as_one_transition_and_does_not_replay_over_children() {
    let source = r#"{"type":"task","id":"item","from":"author","text":"Repair diagnostics","state":"blocked"}"#;
    let c = fold(source);
    let task = &c.tasks["item"];
    let answer = serde_json::from_value(
        json!({"action":"split","note":"Two independent next steps","children":[
            {"text":"Repair intake","title":"Починить приём","size":"M"},
            {"text":"Repair reporting","title":"Починить отчёт","size":"M"}
        ]}),
    )
    .unwrap();
    let mut changes = decide(&c, task, answer, "herder-review-job", &clock(0))
        .unwrap()
        .into_iter();
    let mut parent = changes.next().unwrap();
    parent.split = changes.collect();
    let update = super::super::decide_task(&c, "topic", parent, &clock(0))
        .unwrap()
        .line
        .unwrap();
    let full = format!("{source}\n{update}");
    let next = fold(&full);
    assert_eq!(next.tasks["item"].goal.state, GoalState::Open);
    assert_eq!(next.children["item"].len(), 2);
    assert_eq!(fold(&format!("{full}\n{update}")).tasks, next.tasks);
    let partial = update.floor_char_boundary(update.len() / 2);
    assert_eq!(
        fold(&format!("{source}\n{}", &update[..partial])).tasks,
        c.tasks
    );
}
