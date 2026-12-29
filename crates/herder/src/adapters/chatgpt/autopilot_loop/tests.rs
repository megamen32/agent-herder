use super::*;

fn state() -> State { State::new("run".into(), 0) }
fn result(s: State, id: &str, text: &str, at: u64) -> (State, Action) {
    advance(s, Event::ResultCompleted { id: id.into(), fingerprint: text.into(), at })
}
fn verdict(s: State, id: &str, v: Verdict, at: u64) -> (State, Action) {
    advance(s, Event::VerdictReceived { result_id: id.into(), verdict: v, claimed: false, at })
}
fn confirm(s: State, id: &str, at: u64) -> State {
    advance(s, Event::CorrectionConfirmed { result_id: id.into(), at }).0
}

#[test]
fn new_result_requests_review() {
    let (s, a) = result(state(), "1", "a", 1);
    assert_eq!(a, Action::RequestReview { result_id: "1".into() });
    assert_eq!(s.phase, Phase::Reviewing { result_id: "1".into() });
}
#[test]
fn same_id_is_ignored() {
    let (s, _) = result(state(), "1", "a", 1);
    assert_eq!(result(s, "1", "changed", 2).1, Action::Noop);
}
#[test]
fn done_stops() {
    let (s, _) = result(state(), "1", "a", 1);
    assert!(matches!(verdict(s, "1", Verdict::Done, 2).1, Action::Stop { .. }));
}
#[test]
fn blocked_pauses_with_deadline() {
    let (s, _) = result(state(), "1", "a", 1);
    let (s, a) = verdict(s, "1", Verdict::Blocked("help".into()), 2);
    assert_eq!(a, Action::NotifyPaused { reason: "help".into() });
    assert_eq!(s.pause_deadline, Some(2 + PAUSE_SECONDS));
}
#[test]
fn continue_sends_stable_key_and_waits_confirmation() {
    let (s, _) = result(state(), "1", "a", 1);
    let (s, a) = verdict(s, "1", Verdict::Continue("fix".into()), 2);
    assert_eq!(a, Action::SendCorrection { text: "fix".into(), delivery_key: delivery_key("run", "1") });
    assert_eq!(s.correction_count, 0);
    assert_eq!(confirm(s, "1", 3).correction_count, 1);
}
#[test]
fn human_input_discards_old_review() {
    let (s, _) = result(state(), "1", "a", 1);
    let (s, _) = advance(s, Event::HumanInput { at: 2 });
    let (s, a) = verdict(s, "1", Verdict::Done, 3);
    assert_eq!(a, Action::Noop);
    assert!(matches!(result(s, "2", "b", 4).1, Action::RequestReview { .. }));
}
#[test]
fn off_during_review_ignores_late_verdict() {
    let (s, _) = result(state(), "1", "a", 1);
    let (s, a) = advance(s, Event::CommandOff);
    assert!(matches!(a, Action::Stop { .. }));
    assert_eq!(verdict(s, "1", Verdict::Done, 2).1, Action::Noop);
}
#[test]
fn same_correction_on_a_new_result_is_sent_again() {
    let (s, _) = result(state(), "1", "a", 1);
    let (s, _) = verdict(s, "1", Verdict::Continue("fix  it".into()), 2);
    let (s, _) = result(confirm(s, "1", 3), "2", "b", 4);
    let (_, a) = verdict(s, "2", Verdict::Continue(" fix it ".into()), 5);
    assert!(matches!(a, Action::SendCorrection { ref text, .. } if text == " fix it "), "{a:?}");
}
#[test]
fn results_that_change_nothing_pause_on_the_third() {
    let (s, _) = result(state(), "1", "a ", 1);
    let (s, _) = verdict(s, "1", Verdict::Continue("fix".into()), 2);
    let (s, _) = result(confirm(s, "1", 3), "2", "b", 4);
    let (s, _) = verdict(s, "2", Verdict::Continue("fix2".into()), 5);
    // One return to an old text is still reviewed: the leader may correct it.
    let (s, a) = result(confirm(s, "2", 6), "3", " a", 7);
    assert!(matches!(a, Action::RequestReview { .. }), "{a:?}");
    let (s, _) = verdict(s, "3", Verdict::Continue("fix3".into()), 8);
    let (s, a) = result(confirm(s, "3", 9), "4", "b", 10);
    assert!(matches!(a, Action::NotifyPaused { .. }), "{a:?}");
    let (s, _) = advance(s, Event::HumanInput { at: 11 });
    // An answer starts the count again: what was said before it does not count.
    let (s, a) = result(s, "5", "b", 12);
    assert!(matches!(a, Action::RequestReview { .. }), "{a:?}");
    let (s, _) = verdict(s, "5", Verdict::Continue("fix5".into()), 13);
    let (s, a) = result(confirm(s, "5", 14), "6", "b", 15);
    assert!(matches!(a, Action::RequestReview { .. }), "{a:?}");
    let (s, _) = verdict(s, "6", Verdict::Continue("fix6".into()), 16);
    let (s, a) = result(confirm(s, "6", 17), "7", "b", 18);
    assert!(matches!(a, Action::NotifyPaused { .. }), "{a:?}");
    assert_eq!(result(s, "5", "b", 19).1, Action::Noop, "an old id is still known");
}
#[test]
fn scenario_two_corrections_then_done() {
    let (s, _) = result(state(), "1", "a", 1);
    let (s, a) = verdict(s, "1", Verdict::Continue("fix1".into()), 2);
    let (s, _) = result(confirm(s, "1", 3), "2", "b", 4);
    let (s, b) = verdict(s, "2", Verdict::Continue("fix2".into()), 5);
    let (s, _) = result(confirm(s, "2", 6), "3", "c", 7);
    assert!(matches!(a, Action::SendCorrection { .. }) && matches!(b, Action::SendCorrection { .. }));
    assert!(matches!(verdict(s, "3", Verdict::Done, 8).1, Action::Stop { .. }));
}
#[test]
fn scenario_pause_human_review_done() {
    let (s, _) = result(state(), "1", "a", 1);
    let (s, _) = verdict(s, "1", Verdict::Blocked("help".into()), 2);
    let (s, _) = advance(s, Event::HumanInput { at: 12 });
    assert_eq!(s.last_progress_at, 12);
    assert_eq!(s.correction_count, 0);
    let (s, a) = result(s, "2", "b", 13);
    assert!(matches!(a, Action::RequestReview { .. }));
    assert!(matches!(verdict(s, "2", Verdict::Done, 14).1, Action::Stop { .. }));
}
#[test]
fn pause_timeout_and_regular_timeout() {
    let (s, _) = result(state(), "1", "a", 1);
    let (s, _) = verdict(s, "1", Verdict::Blocked("help".into()), 2);
    let (s, a) = advance(s, Event::TimedOut);
    assert_eq!(a, Action::Noop);
    let (s, a) = advance(s, Event::PauseExpired { at: 3 });
    assert_eq!(a, Action::Noop);
    assert!(matches!(advance(s, Event::PauseExpired { at: 2 + PAUSE_SECONDS }).1, Action::Stop { .. }));
}
#[test]
fn failed_turn_stops() { assert!(matches!(advance(state(), Event::TurnFailed).1, Action::Stop { .. })); }
#[test]
fn timed_out_stops() { assert!(matches!(advance(state(), Event::TimedOut).1, Action::Stop { .. })); }
#[test]
fn leader_timeout_stops() { assert!(matches!(advance(state(), Event::LeaderTimedOut).1, Action::Stop { .. })); }
#[test]
fn key_is_unambiguous() { assert_ne!(delivery_key("a", "bc"), delivery_key("ab", "c")); }
#[test]
fn the_correction_limit_pauses_and_an_answer_resets_it() {
    let mut s = state();
    for i in 0..MAX_CORRECTIONS as u64 {
        let id = i.to_string();
        (s, _) = result(s, &id, &id, i * 3 + 1);
        (s, _) = verdict(s, &id, Verdict::Continue(format!("fix{i}")), i * 3 + 2);
        s = confirm(s, &id, i * 3 + 3);
    }
    let (s, a) = result(s, "last", "last", 1_000);
    assert!(matches!(a, Action::RequestReview { .. }));
    let (s, a) = verdict(s, "last", Verdict::Continue("again".into()), 1_001);
    assert!(matches!(a, Action::NotifyPaused { .. }), "{a:?}");
    let (s, _) = advance(s, Event::HumanInput { at: 1_002 });
    assert_eq!(s.correction_count, 0);
    assert!(matches!(result(s, "more", "more", 1_003).1, Action::RequestReview { .. }));
}

/// Live 26.12.2026: a run whose every turn changed something had spent 17 of 20 corrections before the fix of its task began
/// (a red CI run alone took five turns). A run that does nothing ends by the leader's `new_chat` or by `MAX_SAME_RESULTS`.
#[test]
fn a_run_that_makes_progress_goes_on_after_twenty_corrections() {
    let mut s = state();
    for i in 0..40_u64 {
        let id = i.to_string();
        (s, _) = result(s, &id, &format!("step {i} done"), i * 3 + 1);
        let (next, a) = verdict(s, &id, Verdict::Continue(format!("step {}", i + 1)), i * 3 + 2);
        assert!(matches!(a, Action::SendCorrection { .. }), "correction {i}: {a:?}");
        s = confirm(next, &id, i * 3 + 3);
    }
}

#[test]
fn confirmation_during_pause_does_not_double_count_pause_time() {
    let (s, _) = result(state(), "1", "first", 1);
    let (s, _) = verdict(s, "1", Verdict::Continue("fix".into()), 2);
    let (s, _) = result(s, "2", "second", 3);
    let (s, _) = verdict(s, "2", Verdict::Blocked("help".into()), 10);
    let s = confirm(s, "1", 20);
    let (s, _) = advance(s, Event::HumanInput { at: 30 });
    assert_eq!(s.last_progress_at, 30);
    assert_eq!((s.corrections[0].confirmed, s.correction_count), (true, 0), "an answer starts the count again");
}

#[test]
fn start_blocked_resumes_on_human_input() {
    let (s, a) = advance(state(), Event::StartBlocked { reason: "no result".into(), at: 10 });
    assert_eq!(a, Action::NotifyPaused { reason: "no result".into() });
    assert_eq!(s.phase, Phase::Paused { reason: "no result".into() });
    assert_eq!(s.pause_deadline, Some(10 + PAUSE_SECONDS));
    let (s, a) = advance(s, Event::HumanInput { at: 20 });
    assert_eq!(a, Action::Noop);
    assert_eq!(s.phase, Phase::Waiting);
    assert_eq!(s.correction_count, 0);
}

#[test]
fn start_blocked_pause_expires() {
    let (s, _) = advance(state(), Event::StartBlocked { reason: "no goal".into(), at: 10 });
    assert!(matches!(advance(s, Event::PauseExpired { at: 10 + PAUSE_SECONDS }).1, Action::Stop { .. }));
}

#[test]
fn start_blocked_preserves_elapsed_progress_budget() {
    let (s, _) = advance(state(), Event::StartBlocked { reason: "no result".into(), at: 1700 });
    let (s, _) = advance(s, Event::HumanInput { at: 1710 });
    assert_eq!(s.last_progress_at, 10);
}
#[test]
fn a_stop_by_the_owner_needs_the_owners_message() {
    let (s, _) = result(state(), "1", "Owner: стоп", 1);
    let answer = |s: State, owner: usize| advance(s, review_event("1".into(), Verdict::OwnerStop("owner-1".into()), owner, false, 2));
    assert_eq!(answer(s.clone(), 1).1, Action::Stop { reason: OWNER_STOP.into() });
    let (refused, a) = answer(s, 0);
    assert_eq!(a, Action::RequestReview { result_id: "1".into() }, "the leader is asked once more");
    assert!(matches!(verdict(refused.clone(), "1", Verdict::Continue("go on".into()), 3).1, Action::SendCorrection { .. }));
    let (paused, a) = answer(refused, 0);
    assert!(matches!(a, Action::NotifyPaused { .. }), "{a:?}");
    let (s, _) = advance(paused, Event::HumanInput { at: 4 });
    let (s, _) = result(s, "2", "next", 5);
    assert!(!s.owner_stop_refused, "a new result is a new question");
}
#[test]
fn five_returned_claims_ask_the_thread() {
    let returned = |s: State, n: usize, claimed: bool| {
        let id = format!("{n}");
        let (s, _) = result(s, &id, &id, n as u64);
        let (s, a) = advance(s, review_event(id.clone(), Verdict::Continue(format!("fix {n}")), 0, claimed, n as u64));
        (confirm(s, &id, n as u64), a)
    };
    let run = |claimed: bool| (1..=5).fold(state(), |s, n| returned(s, n, claimed).0);
    let (s, a) = returned(run(true), 6, true);
    assert!(matches!(a, Action::NotifyPaused { ref reason } if reason.contains("fix 6")), "{a:?}");
    let (s, _) = advance(s, Event::HumanInput { at: 7 });
    assert!(matches!(returned(s, 8, true).1, Action::SendCorrection { .. }), "an answer starts the count again");
    assert!(matches!(returned(run(false), 6, false).1, Action::SendCorrection { .. }), "without a claim only the common limit counts");
}

#[test]
fn an_outage_is_waited_out_longer_each_time_then_a_person_is_asked() {
    let mut s = state();
    let mut at = 0;
    for (n, minutes) in OUTAGE_WAITS_MIN.into_iter().enumerate() {
        let id = n.to_string();
        // The same words every time: an outage is not "results that change nothing".
        let (held, a) = verdict(result(s, &id, "503", at).0, &id, Verdict::Wait("again".into()), at);
        assert_eq!(a, Action::Noop, "wait {n}: nobody is told");
        let due = at + minutes * 60;
        assert_eq!(advance(held.clone(), Event::TimedOut).1, Action::Noop);
        let (held, early) = advance(held, Event::Tick { at: due - 1 });
        assert_eq!(early, Action::Noop, "wait {n}");
        let (sent, a) = advance(held, Event::Tick { at: due });
        assert_eq!(a, Action::SendCorrection { text: "again".into(), delivery_key: delivery_key("run", &id) }, "wait {n}");
        assert_eq!((sent.last_progress_at, sent.pause_deadline, sent.resume.clone()), (due, None, None));
        s = confirm(sent, &id, due);
        at = due;
    }
    let (s, a) = verdict(result(s, "last", "503", at).0, "last", Verdict::Wait("again".into()), at);
    assert!(matches!(a, Action::NotifyPaused { reason } if reason.contains("again")));
    assert_eq!(advance(s, Event::Tick { at: at + 80_000 }).1, Action::Noop, "a pause for a person has no end of its own");
}
#[test]
fn a_continue_or_a_person_ends_the_count_of_waits() {
    let held = || verdict(result(state(), "1", "503", 0).0, "1", Verdict::Wait("again".into()), 0).0;
    let (s, _) = advance(held(), Event::HumanInput { at: 10 });
    assert_eq!((s.phase.clone(), s.outage_waits, s.resume.clone()), (Phase::Waiting, 0, None));
    assert_eq!(advance(s, Event::Tick { at: 1000 }).1, Action::Noop, "the person's word takes the place of the held text");
    let (s, _) = advance(held(), Event::Tick { at: 120 });
    let (s, _) = verdict(result(s, "2", "works", 130).0, "2", Verdict::Continue("next".into()), 131);
    assert_eq!(s.outage_waits, 0);
}

#[test]
fn a_turn_that_broke_off_goes_on_three_times_in_a_row_and_then_the_run_asks() {
    let mut s = state();
    for turn in 0..MAX_BROKEN_TURNS {
        let input = format!("u{turn}");
        let (next, action) = advance(s, Event::TurnBrokeOff { input: input.clone(), at: 600 });
        assert_eq!(action, Action::SendCorrection { text: GO_ON_AFTER_BREAK.into(), delivery_key: delivery_key("run", &format!("broke-off:{input}")) });
        assert_eq!((next.phase.clone(), next.last_progress_at), (Phase::Waiting, 600));
        s = confirm(next, &format!("broke-off:{input}"), 601);
    }
    let (asks, action) = advance(s.clone(), Event::TurnBrokeOff { input: "u9".into(), at: 700 });
    assert!(matches!(asks.phase, Phase::Paused { .. }) && matches!(action, Action::NotifyPaused { .. }));
    // A finished turn starts the row anew.
    assert_eq!(result(s, "r", "done a step", 700).0.broken_turns, 0);
}

#[test]
fn a_turn_without_a_call_is_told_to_call_and_a_person_starts_the_count_anew() {
    let (s, action) = advance(state(), Event::TurnWithoutCall { id: "a1".into(), at: 60 });
    assert_eq!(action, Action::SendCorrection { text: CALL_NOW.into(), delivery_key: delivery_key("run", "a1") });
    assert_eq!((s.phase.clone(), s.idle_turns, s.last_progress_at), (Phase::Waiting, 1, 60));
    assert_eq!(advance(s, Event::HumanInput { at: 70 }).0.idle_turns, 0);
}

#[test]
fn a_move_to_a_new_chat_happens_at_once_or_after_its_wait() {
    let leave = |s: State, id: &str, wait_s: u64| advance(s, Event::MoveChat { id: id.into(), text: "next".into(), wait_s, at: 100 });
    let reviewing = result(state(), "a1", "nothing", 90).0;
    for s in [state(), reviewing.clone()] {
        assert_eq!(leave(s.clone(), "a1", 0).1, Action::Stop { reason: MOVED.into() });
        let (held, action) = leave(s, "a1", 300);
        assert_eq!((action, held.phase.clone()), (Action::Noop, Phase::Paused { reason: QUIET.into() }), "nobody is told");
        assert_eq!(advance(held.clone(), Event::Tick { at: 399 }).1, Action::Noop);
        assert_eq!(advance(held.clone(), Event::Tick { at: 400 }).1, Action::Stop { reason: MOVED.into() });
        let (s, _) = advance(held, Event::HumanInput { at: 200 });
        assert_eq!((s.phase.clone(), s.resume.clone()), (Phase::Waiting, None), "a person's word keeps the task in this chat");
    }
    // A late verdict is about a result the chat has left.
    assert_eq!(leave(reviewing.clone(), "a0", 0), (reviewing.clone(), Action::Noop));
    let (sent, _) = verdict(reviewing, "a1", Verdict::Continue("go".into()), 95);
    assert_eq!(leave(sent.clone(), "a1", 0), (sent, Action::Noop));
}
