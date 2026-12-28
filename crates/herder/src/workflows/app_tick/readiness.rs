use super::*;

pub(super) fn settle_timers(
    result: &Value,
    pending: &[PendingCall],
    journal: &mut Journal,
    now: u64,
) {
    let deadline = |call: &PendingCall| result["timer_deadlines"][&call.key].as_u64();
    let mut due: Vec<_> = pending
        .iter()
        .filter(|call| {
            (call.kind == "sleep" || (call.kind == "wait" && call.args["kind"] == "timer"))
                && deadline(call).is_none_or(|at| at <= now)
        })
        .collect();
    // Timers expiring between ticks settle in deadline order.
    due.sort_by_key(|call| deadline(call).unwrap_or(u64::MAX));
    for call in due {
        stamp_journal(
            journal,
            call,
            JournalValue::Ok {
                ok: true,
                value: Value::Null,
                rev: 0,
                issued_rev: 0,
            },
        );
    }
}

#[cfg(test)]
thread_local! { static DECODES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

pub(super) fn decode(result: &Value) -> serde_json::Result<Journal> {
    #[cfg(test)]
    DECODES.set(DECODES.get() + 1);
    serde::Deserialize::deserialize(&result["journal"])
}

#[tokio::test]
async fn sleeping_tick_skips_large_journal() {
    let dir = tempfile::tempdir().unwrap();
    let app = WorkflowApplication::open(&dir.path().join("owner.db")).unwrap();
    let job = app.jobs.start("workflow", "sleeping", None).unwrap();
    let saved = app
        .jobs
        .update(&job.id, |job| {
            job.state = JobState::Waiting;
            job.result = Some(
                json!({"source":"async function main() {}", "due_at":u64::MAX,
            "pending":[{"key":"s","kind":"sleep","args":{}}],
            "journal":{"old":{"ok":true,"value":"x".repeat(5_000_000)}}}),
            );
        })
        .unwrap()
        .unwrap();
    assert!(app.owns_job(&saved));
    DECODES.set(0);
    app.tick();
    assert_eq!(DECODES.get(), 0);
}

#[derive(Debug, PartialEq)]
pub(super) enum Action {
    Idle,
    Resume,
    Timer,
    Poll,
    Settled,
}

fn unconfirmed(mut entry: &Value) -> bool {
    while let Some(inner) = entry["settlement"].get("result") {
        entry = inner;
    }
    entry["error"] == workflows_core::journal::UNCONFIRMED_EXTERNAL_EFFECT
}

pub(super) fn action(result: &Value, pending: &[PendingCall], now: u64) -> Action {
    let journal = &result["journal"];
    if result["resume_intent"] == true
        || journal
            .as_object()
            .is_some_and(|entries| entries.values().any(unconfirmed))
        || pending.iter().any(|call| {
            matches!(call.kind.as_str(), "state.set" | "state.delete")
                || (matches!(call.kind.as_str(), "http" | "browser")
                    && result["dispatch"][&call.key]["immediate_intent"] == true)
        })
    {
        return Action::Resume;
    }
    // A due timer must settle before an exec retries admission.
    if result["due_at"].as_u64().is_some_and(|due| due <= now) {
        return Action::Timer;
    }
    if pending.is_empty() || pending.iter().any(|call| journal.get(&call.key).is_some()) {
        return Action::Settled;
    }
    if pending.iter().any(|call| {
        matches!(call.kind.as_str(), "agent.ask" | "exec") || (call.kind == "wait" && call.args["kind"] == "mcpResource")
    }) {
        Action::Poll
    } else {
        Action::Idle
    }
}

#[test]
fn waiting_actions() {
    use Action::*;
    let effect = json!({"ok":false,"error":workflows_core::journal::UNCONFIRMED_EXTERNAL_EFFECT});
    for (kind, args, extra, expected) in [
        ("sleep", json!({}), json!({"due_at":11}), Idle),
        ("wait", json!({"kind":"timer"}), json!({"due_at":10}), Timer),
        ("sleep", json!({}), json!({"resume_intent":true}), Resume),
        (
            "sleep",
            json!({}),
            json!({"journal":{"old":effect}}),
            Resume,
        ),
        (
            "sleep",
            json!({}),
            json!({"journal":{"old":{"settlement":{"order":1,"result":effect}}}}),
            Resume,
        ),
        (
            "sleep",
            json!({}),
            json!({"journal":{"old":{"ok":true,"value":effect}}}),
            Idle,
        ),
        (
            "sleep",
            json!({}),
            json!({"journal":{"k":{"ok":true,"value":null}}}),
            Settled,
        ),
        ("wait", json!({"kind":"mcpResource"}), json!({}), Poll),
        ("agent.ask", json!({}), json!({}), Poll),
        ("exec", json!({}), json!({}), Poll),
        ("exec", json!({}), json!({"due_at":9}), Timer),
        ("state.set", json!({}), json!({}), Resume),
        (
            "browser",
            json!({}),
            json!({"dispatch":{"k":{"immediate_intent":true}}}),
            Resume,
        ),
    ] {
        let pending = [PendingCall {
            key: "k".into(),
            kind: kind.into(),
            args,
            issued_rev: 0,
        }];
        assert_eq!(action(&extra, &pending, 10), expected, "{kind}: {extra}");
    }
}
