use super::*;
use crate::workflows::autopilot::{
    ask_run, production_edges::run_request_key, unknown_ask::RECORDED_UNKNOWN,
};

#[test]
fn recorded_receipt_deadline_recovers_the_summarizer_on_the_executor_path() {
    let now = T0;
    for case in ["reask", "already there", "give up"] {
        let directory = tempfile::tempdir().unwrap();
        let herder = Arc::new(Herder::default());
        let callbacks = Arc::new(Callbacks::default());
        let app = application(directory.path(), &herder, &callbacks);
        let role = if case == "give up" {
            LEADER
        } else {
            SUMMARIZER
        };
        let result = "DONE: PR #1931";
        herder.legacy_role_page.store(true, Ordering::SeqCst);
        herder.put(
            SUMMARIZER,
            "user",
            "earlier question",
            now - 1_000,
            false,
            "idle",
        );
        tick(&app, &herder, now);
        herder.put(WORK, "user", COMMAND, now + 1_000, false, "idle");
        herder.put(WORK, "assistant", result, now + 2_000, true, "idle");
        tick(&app, &herder, now + 3_000);
        if role == LEADER {
            answer_asks(
                &app,
                &mut VecDeque::from([GOAL.to_owned()]),
                &mut VecDeque::new(),
                &mut vec![],
            );
            tick(&app, &herder, now + 4_000);
        }
        let job = |attempt| {
            app.jobs.list().unwrap().into_iter().find(|job| {
                job.metadata.as_ref().is_some_and(|meta| {
                    meta["args"]["session"] == role && meta["args"]["autopilot_attempt"] == attempt
                })
            })
        };
        let first = job(1).expect("the role's first attempt");
        let args = &first.metadata.as_ref().unwrap()["args"];
        let key = args["autopilot_ask"].as_str().unwrap();
        let prompt = args["prompt"].as_str().unwrap();
        let failed = now + 5_000;
        let wire = format!("{prompt}\\n\\nWire suffix");
        let dispatch = json!({"dispatch":{"ask":{"awaiting_receipt":true,"failed_at":failed,
            "last_error":RECORDED_UNKNOWN, "sent_prompt":{"digest":crate::workflows::digest(wire.as_bytes())}}}});
        app.jobs
            .update(&first.id, |saved| {
                // Recovery uses creation as the lower bound for transcript matches.
                // Keep it on the fixture clock: a slow admission must not put the
                // scripted question before the ask was created.
                saved.created_at_ms = now + if role == LEADER { 4_000 } else { 3_000 };
                saved.state = JobState::Failed;
                saved.result = Some(dispatch.clone());
            })
            .unwrap();
        let load = || {
            edge::load_chat(&app.workflows, tick_edge::WORKFLOW, "oc", WORK, None)
                .unwrap()
                .0
        };

        match case {
            "reask" => {
                for elapsed in [59_999, 60_000, 240_000, 719_999] {
                    tick(&app, &herder, failed + elapsed);
                    assert!(job(2).is_none(), "must not re-ask at {elapsed}ms");
                }
                tick(&app, &herder, failed + 720_000);
                let second = job(2).expect("the recorded ambiguity must get a second attempt");
                assert_eq!(
                    second.request_key,
                    run_request_key(ask_run::ASK_WORKFLOW, &ask_run::run_key(key, 2))
                );
                assert_ne!(second.request_key, first.request_key);
                assert_eq!(load().runtime.run.unwrap().result, result);
            }
            "already there" => {
                herder.put(SUMMARIZER, "user", &wire, failed + 1_000, false, "running");
                tick(&app, &herder, failed + 60_000);
                assert_eq!(ask_count(&app), 1);
                herder.put(SUMMARIZER, "assistant", GOAL, failed + 61_000, true, "idle");
                tick(&app, &herder, failed + 120_000);
                assert!(job(2).is_none());
                assert_eq!(load().runtime.run.unwrap().goal.as_deref(), Some(GOAL));
            }
            "give up" => {
                // Both role reads lack a trustworthy result until the role's own clock runs out.
                // The first missing read must not turn into executor standstill.
                herder.put(LEADER, "user", "old question", now, false, "idle");
                herder.page_size.store(1, Ordering::SeqCst);
                for i in 1..=12 {
                    herder.put(
                        LEADER,
                        "assistant",
                        "older reply",
                        now - 100 + i,
                        true,
                        "idle",
                    );
                }
                for elapsed in [60_000, 1_800_000] {
                    tick(&app, &herder, failed + elapsed);
                    if elapsed == 60_000 {
                        assert!(load().active.is_some());
                    }
                }
                let record = load();
                assert_eq!(
                    record.last_stop.unwrap().reason,
                    "the leader could not be asked"
                );
                assert!(callbacks
                    .attempts
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|(_, text, _)| text.contains(result)
                        && text.contains("the leader could not be asked")));
            }
            _ => unreachable!(),
        }
        let saved = app.jobs.get(&first.id).unwrap().unwrap();
        assert_eq!(saved.state, JobState::Failed);
        assert_eq!(
            saved.result,
            Some(dispatch),
            "the failed workflow journal stays intact"
        );
    }
}
