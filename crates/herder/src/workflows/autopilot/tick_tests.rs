use super::super::{MISSING_ANSWER, stop_receipt};
use super::*;

#[test]
fn autopilot_leader_expiry_at_progress_boundary() {
    let h = history();
    let (c, _) = step(record(), &h, None, 0);
    let ack = reply(&c, "goal");
    let (mut c, _) = step(c, &h, ack, 11);
    let deadline = c.runtime.run.as_ref().unwrap().state.last_progress_at + PROGRESS_TIMEOUT_S;
    assert!(expiry(&mut c, deadline - 1).is_none());
    let effects = expiry(&mut c, deadline).unwrap();
    assert!(matches!(
        effects.as_slice(),
        [Effect::StopRun { reason, .. }, Effect::CallbackFinish { .. }] if reason == "leader timed out"
    ));
}

#[test]
fn autopilot_deferred_receipts_survive_busy_tab_and_429() {
    let h = history();
    let snapshot = ConversationSnapshot {
        messages: h.clone(),
        omitted: Some(false),
        contiguous_tail_start: None,
    };
    for limited in [false, true] {
        let (mut c, _) = step(record(), &h, None, 0);
        if limited {
            (c, _) = tick(
                c,
                Observation::RateLimited {
                    base_ms: 10,
                    cap_ms: 10,
                    jitter_ms: 0,
                },
                1,
            );
        }
        let ack = reply(&c, "goal");
        let (c, e) = tick(
            c,
            Observation::View {
                snapshot: &snapshot,
                status: if limited { Status::Ended } else { Status::Running },
                roles: &roles(),
                others: &[],
                callback: None,
                receipt: ack,
                 entry_cursor: None, declared: None,
            },
            2,
        );
        assert!(e.is_empty());
        let (c, e) = step(c, &h, None, 11);
        assert!(matches!(e.as_slice(), [Effect::AskLeader { .. }]));
        let (mut c, e) = tick(c, Observation::Missing, 1_799_999);
        assert!(e.is_empty());
        c.active.as_mut().unwrap().off_requested = true;
        let (c, e) = tick(c, Observation::Missing, 1_800_000);
        assert!(matches!(e.as_slice(),[Effect::StopRun{reason,..}] if reason=="disabled by human"));
        assert!(c.roles.is_some(), "roles stay reserved until the stop receipt");
    }
}

#[test]
fn autopilot_busy_start_and_stale_review() {
    let h = history();
    let snapshot = ConversationSnapshot {
        messages: h.clone(),
        omitted: Some(false),
        contiguous_tail_start: None,
    };
    let (c, e) = tick(
        record(),
        Observation::View {
            snapshot: &snapshot,
            status: Status::Running,
            roles: &roles(),
            others: &[],
            callback: None,
            receipt: None,
             entry_cursor: None, declared: None,
        },
        0,
    );
    assert!(e.is_empty());
    let (c, _) = step(c, &h, None, 10);
    let (c, _) = step(c.clone(), &h, reply(&c, "goal"), 20);
    for verdict in [DONE, FIX] {
        let mut branch = h.clone();
        branch.push(msg("manual", "new input"));
        let (next, e) = step(c.clone(), &branch, reply(&c, verdict), 30);
        assert!(e.is_empty() && next.runtime.pending.is_empty());
        branch.push(msg("r3", "fresh"));
        let (_, e) = step(next, &branch, reply(&c, verdict), 40);
        assert!(matches!(e.as_slice(),[Effect::AskLeader{result_id,..}] if result_id=="r3"));
    }
}

fn msg(id: &str, text: &str) -> NormalizedMessage {
    let answer = id.starts_with('r');
    NormalizedMessage {
        id: id.into(),
        text: text.into(),
        role: if answer { Role::Assistant } else { Role::User },
        attachments: vec![],
        create_time: None,
        model: None,
        phase: None,
        completion_status: answer.then(|| "finished_successfully".into()),
        end_turn: answer.then_some(true), tools: None,
    }
}
fn roles() -> Reservation {
    Reservation {
        worker: "p/c".into(),
        summarizer: "s".into(),
        leader: "l".into(),
    }
}
fn record() -> ChatRecord {
    let mut c = ChatRecord::new("p", "c");
    c.cursor = Some(String::new());
    c
}
fn history() -> Vec<NormalizedMessage> {
    vec![
        msg("r", "original"),
        msg("a", "/autopilot hint"),
        msg("reply", "ignored"),
    ]
}
fn step(
    c: ChatRecord,
    messages: &[NormalizedMessage],
    receipt: Option<Receipt>,
    now: u64,
) -> (ChatRecord, Vec<Effect>) {
    let snapshot = ConversationSnapshot {
        messages: messages.to_vec(),
        omitted: Some(false),
        contiguous_tail_start: None,
    };
    let (next, effects) = tick(
        c,
        Observation::View {
            snapshot: &snapshot,
            status: Status::Ended,
            roles: &roles(),
            others: &[],
            callback: Some("thread"),
            receipt,
             entry_cursor: None, declared: None,
        },
        now,
    );
    let restored = serde_json::from_slice(&serde_json::to_vec(&next).unwrap()).unwrap();
    assert_eq!(next, restored);
    (restored, effects)
}
fn reply(c: &ChatRecord, body: &str) -> Option<Receipt> {
    Some(Receipt {
        key: c.runtime.pending[0].key.clone(),
        body: body.into(),
    })
}
const BLOCK: &str = r#"{"verdict":"blocked","next_prompt":null,"reason":"clarify"}"#;
const FIX: &str = r#"{"verdict":"continue","next_prompt":"fix","reason":null}"#;
const DONE: &str = r#"{"verdict":"done","next_prompt":null,"reason":null}"#;

fn after_verdict(body: &str) -> ChatRecord {
    let h = history();
    let (c, _) = step(record(), &h, None, 0);
    let (c, _) = step(c.clone(), &h, reply(&c, "goal"), 0);
    step(c.clone(), &h, reply(&c, body), 0).0
}

#[test]
fn autopilot_correction_receipt_order_preserves_count_and_latest_input() {
    for late in [false, true] {
        let mut c = after_verdict(FIX);
        let ack = reply(&c, "u");
        let mut h = history();
        h.extend([
            msg("u", "fix"),
            msg("r1", "old"),
            msg("manual", "clarification"),
            msg("r2", "fresh"),
        ]);
        if late {
            let (next, e) = step(c.clone(), &h, None, 10);
            assert!(e.is_empty());
            assert_eq!(next.runtime.pending, c.runtime.pending);
            assert_eq!(next.runtime.run.as_ref().unwrap().cursor, "reply");
            c = next;
        }
        let (c, e) = step(c, &h, ack.clone(), 20);
        assert!(matches!(&e[..], [Effect::AskLeader{result_id,..}] if result_id == "r2"));
        let run = c.runtime.run.as_ref().unwrap();
        assert_eq!(run.human, ["clarification"]);
        assert_eq!((run.state.corrections[0].confirmed, run.state.correction_count), (true, 0));
        assert!(
            matches!(&e[..], [Effect::AskLeader{prompt,..}] if prompt.contains(r#""sent_corrections":["fix"]"#))
        );
        let (_, e) = step(c, &h, ack, 30);
        assert!(e.is_empty());
    }
}

#[test]
fn autopilot_pending_notice_cannot_resume_pause() {
    let c = after_verdict(BLOCK);
    let mut h = history();
    h.extend([
        msg("notice", "Автопилот на паузе: clarify"),
        msg("r1", "reply to notice"),
    ]);
    let (next, e) = step(c.clone(), &h, None, 10);
    assert!(e.is_empty());
    assert_eq!(next.runtime.pending, c.runtime.pending);
    assert!(matches!(
        next.runtime.run.as_ref().unwrap().state.phase,
        Phase::Paused { .. }
    ));
    let (next, e) = step(next, &h, reply(&c, "notice"), 20);
    assert!(e.is_empty());
    assert!(matches!(
        next.runtime.run.as_ref().unwrap().state.phase,
        Phase::Paused { .. }
    ));
    h.extend([msg("human", "answer"), msg("r2", "real result")]);
    let (next, e) = step(next, &h, None, 30);
    assert!(matches!(&e[..],[Effect::AskLeader{result_id,..}] if result_id=="r2"));
    assert_eq!(next.runtime.run.unwrap().human, ["answer"]);
}

#[test]
fn autopilot_queued_command_fences_turn_across_snapshots() {
    for completed in [false, true] {
        let c = after_verdict(FIX);
        let mut h = history();
        h.push(msg("u", "fix"));
        if completed {
            h.push(msg("r1", "result A"));
        }
        h.push(msg("b", "/autopilot another"));
        let (c, e) = step(c.clone(), &h, reply(&c, "u"), 10);
        if completed {
            assert!(matches!(&e[..],[Effect::AskLeader{result_id,..}] if result_id=="r1"));
        } else {
            assert!(e.is_empty());
        }
        h.push(msg("rb", "result B"));
        let (c, e) = step(c, &h, None, 2000);
        assert!(e.is_empty());
        assert_eq!(c.queue[0].command_id, "b");
        assert_eq!(c.active.unwrap().start.command_id, "a");
        let run = c.runtime.run.unwrap();
        assert_eq!(run.state.correction_count, 1);
        assert_eq!(run.state.last_progress_at, 0);
        assert_eq!(run.result, if completed { "result A" } else { "original" });
    }
}

#[test]
fn autopilot_pause_preserves_remaining_turn_budget() {
    let mut h = vec![msg("a", "/autopilot")];
    let snapshot = ConversationSnapshot {
        messages: h.clone(),
        omitted: Some(false),
        contiguous_tail_start: None,
    };
    let (c, _) = tick(
        record(),
        Observation::View {
            snapshot: &snapshot,
            status: Status::Running,
            roles: &roles(),
            others: &[],
            callback: None,
            receipt: None,
             entry_cursor: None, declared: None,
        },
        0,
    );
    let (c, _) = step(c, &h, None, 1_790_000);
    h.extend([msg("notice", "paused"), msg("manual", "resume")]);
    let (c, _) = step(c.clone(), &h, reply(&c, "notice"), 3_600_000);
    assert_eq!(c.runtime.run.as_ref().unwrap().state.last_progress_at, 1810);
    let (c, e) = tick(c, Observation::Missing, 3_609_999);
    assert!(e.is_empty());
    let (_, e) = tick(c, Observation::Missing, 3_610_000);
    assert!(matches!(&e[..],[Effect::StopRun{reason,..}] if reason=="progress timed out"));
}

#[test]
fn autopilot_recovery_roundtrip_and_two_corrections() {
    let mut h = history();
    let (mut c, mut effects) = step(record(), &h, None, 0);
    for (i, id, text) in [(0, "r", "original"), (1, "r1", "second"), (2, "r2", "third")] {
        // Only the first review asks for the goal; the later ones go straight to the leader.
        if i == 0 {
            assert!(matches!(&effects[..],[Effect::AskSummarizer{result_id,..}] if result_id==id));
        }
        let asked = effects;
        let pending = c.runtime.pending.clone();
        (c, effects) = step(c, &h, None, 1 + i * 10);
        assert!(effects.is_empty());
        assert_eq!(c.runtime.pending, pending);
        if i == 0 {
            let summary = reply(&c, "goal");
            (c, effects) = step(c, &h, summary, 2 + i * 10);
        } else {
            effects = asked;
        }
        assert!(
            matches!(&effects[..],[Effect::AskLeader{prompt,..}] if prompt.contains(text) && prompt.contains("hint"))
        );
        let body = match i {
            0 => FIX,
            1 => r#"{"verdict":"continue","next_prompt":"again","reason":null}"#,
            _ => DONE,
        };
        let verdict = reply(&c, body);
        (c, effects) = step(c, &h, verdict.clone(), 3 + i * 10);
        if i == 2 {
            break;
        }
        let key = autopilot_loop::delivery_key(&c.active.as_ref().unwrap().start.manual_key, id);
        assert!(matches!(&effects[..],[Effect::SendCorrection{delivery_key,..}] if delivery_key==&key));
        let pending = c.runtime.pending.clone();
        (c, effects) = step(c, &h, verdict, 4 + i * 10);
        assert!(effects.is_empty());
        assert_eq!(pending, c.runtime.pending);
        let uid = format!("u{i}");
        let receipt = reply(&c, &uid);
        h.push(msg(&uid, if i == 0 { "fix" } else { "again" }));
        h.push(msg(
            if i == 0 { "r1" } else { "r2" },
            if i == 0 { "second" } else { "third" },
        ));
        (c, effects) = step(c, &h, receipt, 5 + i * 10);
        assert_eq!(
            c.runtime.run.as_ref().unwrap().state.correction_count,
            i as usize + 1
        );
    }
    assert!(matches!(&effects[..],[Effect::StopRun{reason,..}, Effect::CallbackFinish{..}] if reason=="done"));
    assert!(c.active.is_none() && c.roles.is_some());
    let run_key = c.runtime.pending.iter().find_map(|p| match &p.effect {
        Effect::StopRun { run_key, .. } => Some(run_key.clone()),
        _ => None,
    });
    let released = stop_receipt::record_stops(&c, &[run_key.unwrap()]).unwrap();
    assert!(released.roles.is_none());
}

#[test]
fn autopilot_tick_pause_deadline_and_manual_resume() {
    for (now, expired) in [(86_399_999, false), (86_400_000, true)] {
        let mut h = history();
        let (c, _) = step(record(), &h, None, 0);
        let (c, _) = step(c.clone(), &h, reply(&c, "goal"), 0);
        let (c, e) = step(c.clone(), &h, reply(&c, BLOCK), 0);
        assert!(matches!(
            &e[..],
            [Effect::NotifyPaused(_), Effect::CallbackClaude { .. }]
        ));
        h.push(msg("own", "notice"));
        h.push(msg("reply2", "ignore"));
        let (c, e) = step(c.clone(), &h, reply(&c, "own"), 10);
        assert!(e.is_empty());
        assert!(c.runtime.pending.is_empty());
        assert_eq!(c.runtime.callbacks.len(), 1, "the pause callback stays owed until it is confirmed");
        h.extend([msg("h1", "one"), msg("h2", "two"), msg("r2", "new")]);
        let (c, e) = step(c, &h, None, now);
        if expired {
            assert!(matches!(&e[..],[Effect::StopRun{reason,..}, Effect::CallbackFinish{..}] if reason=="pause expired"));
        } else {
            assert!(matches!(&e[..],[Effect::AskLeader{result_id,..}] if result_id=="r2"));
            assert_eq!(c.runtime.run.unwrap().human, ["one", "two"]);
        }
    }
}

#[test]
fn autopilot_tick_off_cancels_b_and_fences_old_verdict() {
    for second in [false, true] {
        let mut h = history();
        let (c, _) = step(record(), &h, None, 0);
        let (c, _) = step(c.clone(), &h, reply(&c, "goal"), 1);
        h.extend([msg("off", "/autopilot off"), msg("b", "/autopilot")]);
        if second {
            h.push(msg("off2", "/autopilot off"));
        }
        let (c, e) = step(c.clone(), &h, reply(&c, FIX), 2);
        assert!(
            matches!(&e[..],[Effect::StopRun{run_key,..}] if run_key==&super::super::manual_key("p","c","a"))
        );
        assert_eq!(c.queue.len(), usize::from(!second));
        // The next start waits for the stop receipt that releases the roles of A.
        let a_key = super::super::manual_key("p", "c", "a");
        let c = stop_receipt::record_stops(&c, &[a_key]).expect("stop confirmed");
        let (c, _) = step(c.clone(), &h, None, 3);
        assert_eq!(
            c.active.map(|a| a.start.command_id),
            (!second).then(|| "b".into())
        );
    }
}

#[test]
fn autopilot_tick_rate_limited() {
    let h = history();
    let (c, _) = step(record(), &h, None, 0);
    let (mut c, e) = tick(
        c,
        Observation::RateLimited {
            base_ms: 1000,
            cap_ms: 2000,
            jitter_ms: 0,
        },
        10,
    );
    assert_eq!(e, [Effect::Backoff { until: 1010 }]);
    for now in [11, 1009, 1010] {
        let (next, e) = step(c.clone(), &h, reply(&c, "goal"), now);
        if now < 1010 {
            assert!(e.is_empty());
            assert_eq!(next.runtime.pending[0].key, c.runtime.pending[0].key);
            assert_eq!(next.runtime.pending[0].receipt.as_deref(), Some("goal"));
        } else {
            assert!(matches!(e.as_slice(), [Effect::AskLeader { .. }]));
        }
        c = next;
    }
}

#[test]
fn autopilot_tick_missing_answer_and_role_conflicts() {
    // A goal comes first, so this command is not the chat's opening task and still needs an answer.
    let h = &[msg("goal", "goal"), msg("a", "/autopilot hint"), msg("reply", "ignored")];
    let (_, e) = step(record(), h, None, 0);
    assert!(matches!(&e[..],[Effect::NotifyPaused(reason),..] if reason==MISSING_ANSWER));
    for (s, l, other, ok) in [
        ("s", "s", "w", false),
        ("p/c", "l", "w", false),
        ("s", "p/c", "w", false),
        ("s", "l", "s", false),
        ("s", "l", "l", false),
        ("s", "l", "p/c", false),
        ("s", "l", "w", true),
    ] {
        let candidate = Reservation {
            summarizer: s.into(),
            leader: l.into(),
            ..roles()
        };
        let other = Reservation {
            worker: other.into(),
            ..roles()
        };
        let snapshot = ConversationSnapshot {
            messages: history(),
            omitted: Some(false),
            contiguous_tail_start: None,
        };
        let (c, e) = tick(
            record(),
            Observation::View {
                snapshot: &snapshot,
                status: Status::Ended,
                roles: &candidate,
                others: &[other],
                callback: None,
                receipt: None,
                 entry_cursor: None, declared: None,
            },
            0,
        );
        assert_eq!(c.roles.is_some(), ok);
        assert_eq!(!e.is_empty(), ok);
        assert_eq!(c.queue.len(), usize::from(!ok));
    }
}

#[test]
fn autopilot_manual_input_outside_pause_resets_progress_clock() {
    let state = autopilot_loop::State::new("rk".into(), 100);
    let mut paused = state.clone();
    paused.pause_started_at = Some(500);
    for (state, at, expected) in [(state.clone(), 1200, 1200), (paused, 1200, 100)] {
        assert_eq!(human_input_progress(&state, at), expected);
    }
}

fn view_of<'a>(
    snapshot: &'a ConversationSnapshot,
    reservation: &'a Reservation,
    entry_cursor: Option<String>,
) -> Observation<'a> {
    Observation::View {
        snapshot,
        status: Status::Ended,
        roles: reservation,
        others: &[],
        callback: None,
        receipt: None,
        entry_cursor, declared: None,
    }
}

#[test]
fn autopilot_chat_first_seen_after_baseline_starts_on_its_own_command() {
    let snapshot = |messages: Vec<NormalizedMessage>| ConversationSnapshot {
        messages,
        omitted: Some(false),
        contiguous_tail_start: None,
    };
    let queued = |c: &ChatRecord, id: &str| {
        c.queue.iter().any(|start| start.command_id == id)
            || c.active.as_ref().is_some_and(|active| active.start.command_id == id)
    };
    let reservation = roles();
    let history = snapshot(history());
    // Chat in the baseline (old history, no entry cursor): the first-observation exemption holds.
    let (old, _) = tick(ChatRecord::new("p", "c"), view_of(&history, &reservation, None), 0);
    assert!(!queued(&old, "a"), "old history must stay exempt: {old:?}");
    // Chat first seen after the baseline: read from its start, so its /autopilot is honoured.
    let (new, _) = tick(ChatRecord::new("p", "c"), view_of(&history, &reservation, Some(String::new())), 0);
    assert!(queued(&new, "a"), "new chat's /autopilot must be honoured: {new:?}");
    // A later /autopilot off in the same new history still wins over the start.
    let off = snapshot(vec![msg("a", "/autopilot task"), msg("b", "/autopilot off")]);
    let (stopped, _) = tick(ChatRecord::new("p", "c"), view_of(&off, &reservation, Some(String::new())), 0);
    assert!(stopped.queue.is_empty() && stopped.active.is_none(), "off later in history wins: {stopped:?}");
}

#[test]
fn autopilot_new_chat_command_starts_when_omitted_is_unknown_or_truncated_but_visible() {
    let reservation = roles();
    let command = |omitted| ConversationSnapshot {
        messages: vec![msg("a", "/autopilot task")],
        omitted,
        contiguous_tail_start: None,
    };
    for omitted in [None, Some(true)] {
        let snapshot = command(omitted);
        let (c, e) = tick(ChatRecord::new("p", "c"), view_of(&snapshot, &reservation, Some(String::new())), 0);
        assert!(!e.iter().any(|effect| matches!(effect, Effect::StopRun { reason, .. } if reason == "turn failed")), "omitted={omitted:?}: {e:?}");
        assert_eq!(c.cursor.as_deref(), Some("a"), "omitted={omitted:?}: {c:?}");
        let queued = c.queue.iter().any(|start| start.command_id == "a")
            || c.active.as_ref().is_some_and(|active| active.start.command_id == "a");
        assert!(queued, "omitted={omitted:?}: {c:?}");
    }
    let whole = ConversationSnapshot { messages: history(), omitted: None, contiguous_tail_start: None };
    let (c, _) = tick(ChatRecord::new("p", "c"), view_of(&whole, &reservation, Some(String::new())), 0);
    assert_eq!(c.cursor.as_deref(), Some("reply"), "{c:?}");
}

#[test]
fn autopilot_new_chat_with_truncated_history_keeps_its_entry_until_visible() {
    let reservation = roles();
    let plain = ConversationSnapshot {
        messages: vec![msg("old", "plain text")],
        omitted: Some(true),
        contiguous_tail_start: Some("old".into()),
    };
    let mut c = ChatRecord::new("p", "c");
    for now in 0..2 {
        let (next, effects) = tick(c, view_of(&plain, &reservation, Some(String::new())), now);
        assert!(effects.is_empty(), "{effects:?}");
        assert_eq!(next.cursor.as_deref(), Some(""), "entry kept on failure: {next:?}");
        assert!(next.queue.is_empty() && next.active.is_none());
        c = next;
    }
}

#[test]
fn autopilot_new_chat_command_with_task_below_its_word_is_not_skipped() {
    // The first message of a new chat: the command word on its own line, the task below it, then the
    // assistant's answer. The read window starts at the chat's beginning (fresh entry).
    let reservation = roles();
    let task = "/autopilot\nЗадача из трёх шагов\n1. красный";
    let snapshot = ConversationSnapshot {
        messages: vec![msg("cmd", task), msg("r1", "Красный. ШАГ 1 ГОТОВ")],
        omitted: Some(false),
        contiguous_tail_start: None,
    };
    let (c, _) = tick(ChatRecord::new("p", "c"), view_of(&snapshot, &reservation, Some(String::new())), 0);
    assert_eq!(c.cursor.as_deref(), Some("r1"), "{c:?}");
    let queued = c.queue.iter().any(|start| start.command_id == "cmd")
        || c.active.as_ref().is_some_and(|active| active.start.command_id == "cmd");
    assert!(queued, "the command on the first line must not be dropped: {c:?}");
}

#[test]
fn autopilot_command_opening_the_chat_starts_once_its_first_answer_finished() {
    let command = msg("cmd", "/autopilot\nсделать X");
    let mut partial = msg("r1", "часть");
    (partial.end_turn, partial.completion_status) = (Some(false), None);
    let (c, e) = step(record(), &[command.clone(), partial], None, 10);
    // A running first answer is a wait: no block, no claimed run.
    assert!(e.is_empty() && c.active.is_none() && c.runtime.run.is_none());
    assert_eq!((c.queue.len(), c.queue[0].blocked_reason.clone()), (1, None));
    let (c, e) = step(c, &[command, msg("r1", "ответ")], None, 20);
    assert!(
        matches!(e.as_slice(), [Effect::AskSummarizer { result_id, prompt, .. }]
            if result_id == "r1" && prompt.contains("сделать X") && prompt.contains("ответ")),
        "{e:?}"
    );
    assert_eq!(c.runtime.run.as_ref().unwrap().result, "ответ");
    assert_eq!(c.active.as_ref().unwrap().start.preceding[0].text, "сделать X");
}
