use super::*;
use workflows_core::{
    journal::{stamp_journal, Journal, JournalValue},
    model::{PendingCall, StepResult},
};

const FIRST: &str = "https://github.com/team/project/pull/8";
const REPLACEMENT: &str = "https://github.com/team/project/pull/9";

fn settle(journal: &mut Journal, call: &PendingCall, answer: Result<Value, &str>) {
    let entry = match answer {
        Ok(value) => JournalValue::Ok {
            ok: true,
            value,
            rev: 0,
            issued_rev: 0,
        },
        Err(error) => JournalValue::Err {
            ok: false,
            error: error.to_owned(),
            rev: 0,
            issued_rev: 0,
        },
    };
    stamp_journal(journal, call, entry);
}

fn pending(source: &str, journal: &Journal) -> Vec<PendingCall> {
    let StepResult::Suspended(calls) = super::super::run_step(source, journal, &Value::Null) else {
        panic!("expected a suspended hand-out");
    };
    calls
}

#[test]
fn hand_out_journals_pr_evidence_and_applies_decision_or_retry() {
    let source =
        super::super::compile_workflow(include_str!("../../../workflows/hand-out.ts")).unwrap();
    let schema = json!({"type": "object"});
    let item = json!({"topic": "p", "id": "stuck", "me": "herder-review-run"});
    for offline in [false, true] {
        let mut journal = Journal::new();
        let list = &pending(&source, &journal)[0];
        assert_eq!(list.args["tool"], "goal_list");
        let mut start = item.clone();
        start["revision"] = json!("initial");
        start["route"] = json!([{"instance":"strong", "model":"L"}]);
        start["folder"] = json!("/checkout");
        start["repository"] = json!("team/project");
        settle(
            &mut journal,
            list,
            Ok(json!({"start": [], "reviews": [start]})),
        );

        let claim = &pending(&source, &journal)[0];
        assert_eq!(claim.args["tool"], "goal_set");
        assert_eq!(
            claim.args["args"]["blockedReview"],
            json!({"revision":"initial", "repository":"team/project"})
        );
        let identity =
            json!({"topic": "p", "id": "stuck", "reviewer": "herder-review-run", "models": ["L"]});
        assert_eq!(claim.args["blocked_review_dispatch"], identity);
        settle(
            &mut journal,
            claim,
            Ok(json!({"review": {
                "revision": "held", "prompt": "decide this one", "pulls": [FIRST, REPLACEMENT], "schema": schema,
            }})),
        );

        let calls = pending(&source, &journal);
        assert_eq!(calls.len(), 2);
        for (call, url) in calls.iter().zip([FIRST, REPLACEMENT]) {
            assert_eq!(call.kind, "git");
            assert_eq!(call.args["op"], "pull");
            assert_eq!(call.args["url"], url);
            assert_eq!(call.args["blocked_review_dispatch"], identity);
        }
        settle(
            &mut journal,
            &calls[0],
            Ok(json!({"url": FIRST, "state": "MERGED"})),
        );
        assert_eq!(
            pending(&source, &journal),
            vec![PendingCall {
                issued_rev: 3,
                ..calls[1].clone()
            }]
        );
        settle(&mut journal, &calls[1], Err("offline"));

        let ask = &pending(&source, &journal)[0];
        assert_eq!(ask.kind, "agent.ask");
        assert_eq!(ask.args["schema"], schema);
        assert_eq!(ask.args["questions"], false);
        assert_eq!(ask.args["max_ms"], 150_000);
        assert_eq!(ask.args["retries"], 0);
        assert_eq!(ask.args["cwd"], "/checkout");
        assert_eq!(ask.args["blocked_review_dispatch"], identity);
        let facts =
            json!([{"url": FIRST, "state": "MERGED"}, {"url": REPLACEMENT, "state": "unknown"}]);
        assert_eq!(
            ask.args["prompt"],
            format!("decide this one\n\nGitHub observations:\n{facts}")
        );
        let close = json!({"action": "close", "note": format!("GitHub reports {FIRST} merged")});
        settle(
            &mut journal,
            ask,
            if offline {
                Err("model offline")
            } else {
                Ok(close.clone())
            },
        );
        if offline {
            let logged = &pending(&source, &journal)[0];
            assert_eq!(logged.kind, "log");
            assert!(logged.args["value"]
                .as_str()
                .unwrap()
                .contains("model offline"));
            settle(&mut journal, logged, Ok(Value::Null));
        }
        let apply = &pending(&source, &journal)[0];
        assert_eq!(apply.args["tool"], "goal_set");
        let mut expected = item.clone();
        let answer = if offline {
            json!({"action":"retry", "note":"Не удалось получить решение от модели. Herder проверит дело снова."})
        } else {
            close
        };
        expected["blockedReview"] = json!({"revision":"held", "answer":answer});
        assert_eq!(apply.args["args"], expected);
        settle(&mut journal, apply, Ok(json!({"reviewed": true})));
        assert_eq!(
            super::super::run_step(&source, &journal, &Value::Null),
            StepResult::Completed(json!([]))
        );
    }
}

#[test]
fn ask_failure_preserves_dispatcher_retry_and_fallback_policy() {
    for (error, model, expected) in [
        ("offline", None, Failure::Stop),
        ("schema mismatch", None, Failure::Fallback),
        (
            r#"workflow_ask:{"action":"retry"}"#,
            None,
            Failure::RetryPlace,
        ),
        (
            r#"workflow_ask:{"action":"fallback"}"#,
            None,
            Failure::Fallback,
        ),
        (
            r#"workflow_ask:{"action":"fail"}"#,
            Some("gpt-example"),
            Failure::Stop,
        ),
        (
            r#"workflow_ask:{"action":"model_fallback"}"#,
            Some("GPT-example"),
            Failure::Fallback,
        ),
        (
            r#"workflow_ask:{"action":"model_fallback"}"#,
            Some("other"),
            Failure::Stop,
        ),
    ] {
        assert_eq!(after_failure(&json!(error), model), expected);
    }
}
