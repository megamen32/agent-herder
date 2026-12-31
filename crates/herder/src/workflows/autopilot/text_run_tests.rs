use super::*;
use super::text_runs::KeptAsk;
use crate::application::text_commands::{ask, output};

#[test]
fn saved_records_ignore_the_retired_counters() {
    let (chat, _) = step(record(), &history(), None, 0);
    let mut old = serde_json::to_value(&chat).unwrap();
    old["runtime"]["app"] = true.into();
    old["runtime"]["run"]["state"]["idle_turns"] = 1.into();
    assert_eq!(serde_json::from_value::<ChatRecord>(old).unwrap(), chat);
}

#[test]
fn instructions_and_mentions_stay_out_of_text_tasks() {
    use super::super::super::text_runs::{task, followup};
    for (opening, expected, correction) in [
        ("build", "build", "fix"),
        ("@run h:/a b\nbuild", "build", "@run h:/a b\nfix"),
        ("@run invalid\nbuild", "@run invalid\nbuild", "fix"),
    ] {
        let sent = ask::with_instruction(opening);
        assert_eq!(task(&sent), expected);
        let text = followup(Some(&sent), "fix");
        assert_eq!(text, correction);
        if text.starts_with("@run ") {
            assert_eq!(prompts::with_mention(Some("gptadmin"), &text), text);
        }
    }
}

#[test]
fn reminder_and_truncated_output_are_not_answers() {
    let start = msg("cmd", "/autopilot\n@run h:/w\nbuild");
    let mut page = vec![start, msg("r1", "checking"), msg("hint", output::REMINDER)];
    let (chat, effects) = step(record(), &page, None, 1);
    assert!(effects.is_empty());
    page.push(msg("r2", "finished"));
    // The page lost the start of the turn: the kept ask stands in for it.
    let (_, effects) = step(chat, &page[2..], None, 2);
    assert!(matches!(&effects[..], [Effect::AskSummarizer { result_id, prompt, .. }]
        if result_id == "r2" && !prompt.contains("[Reminder]")));
}

fn page(rows: &[(&str, &str)], tail: Option<&str>) -> ConversationSnapshot {
    let messages = rows.iter().map(|(id, text)| msg(id, text)).collect();
    ConversationSnapshot { messages, omitted: Some(true), contiguous_tail_start: tail.map(Into::into) }
}

#[test]
fn the_kept_ask_table() {
    const ONE: &str = "@run h:/w\none";
    let ask = |id: &str, before: Option<&str>| Some(KeptAsk { message: msg(id, ONE), before: before.map(Into::into), check_wait: None });
    for (name, rows, old, expected) in [
        ("nothing seen", vec![("r1", "hi")], None, None),
        ("the first ask", vec![("u1", ONE), ("r1", "a")], None, ask("u1", None)),
        ("the latest ask", vec![("u1", ONE), ("r1", "a"), ("u2", ONE)], ask("u1", None), ask("u2", Some("r1"))),
        ("the ask left the page", vec![("o1", output::HEAD), ("r2", "a")], ask("u1", Some("r0")), ask("u1", Some("r0"))),
        ("the ask is the first row", vec![("u1", ONE), ("r1", "a")], ask("u1", Some("r0")), ask("u1", Some("r0"))),
        ("an old copy", vec![("u1", ONE), ("r1", "a")], ask("u2", Some("r1")), ask("u2", Some("r1"))),
    ] {
        assert_eq!(text_runs::kept(&page(&rows, None), old), expected, "{name}");
    }
    let old = || ask("u1", None);
    let new = Some(KeptAsk { message: msg("u2", "@run h:/w\ntwo"), before: Some("r1".into()), check_wait: None });
    for (name, old, text, id, expected) in [
        ("a correction", old(), "@run h:/w\ntwo", "u2", new),
        ("the same again", old(), "@run h:/w\ntwo", "u1", old()),
        ("no id", old(), "@run h:/w\ntwo", " ", old()),
        ("no written commands in the text", old(), "two", "u2", old()),
        ("no written commands in the chat", None, "@run h:/w\ntwo", "u2", None),
    ] {
        assert_eq!(text_runs::corrected(old, text, id, "r1"), expected, "{name}");
    }
    for (name, rows, tail, kept, first, tail_after) in [
        ("the page starts later", vec![("o1", output::HEAD), ("r2", "a")], Some("o1"), ask("u1", None), "u1", Some("u1")),
        ("it starts with an answer", vec![("r1", "a"), ("o1", output::HEAD)], Some("o1"), ask("u1", None), "u1", Some("o1")),
        ("the ask is there", vec![("u1", ONE), ("o1", output::HEAD)], Some("u1"), ask("u1", None), "u1", Some("u1")),
        ("a message of a person", vec![("u9", "hi"), ("o1", output::HEAD)], None, ask("u1", None), "u9", None),
        ("an old copy", vec![("o1", output::HEAD), ("r2", "DONE: a")], None, ask("u2", Some("r2")), "o1", None),
        ("nothing kept", vec![("o1", output::HEAD)], None, None, "o1", None),
    ] {
        let short = page(&rows, tail);
        let shown = text_runs::with_ask(&short, kept.as_ref());
        assert_eq!((shown.messages[0].id.as_str(), shown.contiguous_tail_start.as_deref()), (first, tail_after), "{name}");
    }
}

#[test]
fn the_same_check_wait_is_not_a_stall() {
    let mut page = vec![msg("cmd", "/autopilot\n@run h:/w\nbuild"), msg("r0", "DONE: build")];
    let (chat, _) = step(record(), &page, None, 1_000);
    let ack = reply(&chat, "build");
    let (chat, _) = step(chat, &page, ack, 2_000);
    let ack = reply(&chat, FIX);
    let (chat, effects) = step(chat, &page, ack, 3_000);
    let [Effect::SendCorrection { text, .. }] = &effects[..] else { panic!("{effects:?}") };
    let ack = reply(&chat, "sent");
    let (chat, _) = step(chat, &page, ack, 4_000);
    page.extend([msg("sent", text), msg("r1", "WAIT: checks owner/repo#12")]);
    let (chat, _) = step(chat, &page, None, 5_000);
    assert!(text_runs::waiting_on_checks(&chat, 5));
    assert!(!text_runs::waiting_on_checks(&chat, 5 + 3 * 60 * 60));
    let late = PROGRESS_TIMEOUT_S + 20;
    assert_eq!(crate::workflows::autopilot::stale_active::idle_seconds(&chat, late), Some(0));
    assert!(crate::workflows::autopilot::visibility::phase_warning("chat", &chat, late, false).is_none());
    let (mut chat, effects) = tick(chat, Observation::Missing, late * 1_000);
    assert!(effects.is_empty(), "{effects:?}");
    for seconds in [PROGRESS_TIMEOUT_S + 21, 3 * 60 * 60 - 1] {
        let (next, effects) = step(chat, &page, None, seconds * 1_000);
        assert!(effects.is_empty(), "{effects:?}");
        assert_eq!(next.runtime.run.as_ref().unwrap().state.last_progress_at, seconds);
        chat = next;
    }
    page.extend([
        msg("out", "[Output of your block]\nGitHub checks for https://github.com/owner/repo/pull/12:\nall green"),
        msg("r2", "DONE: all green"),
    ]);
    let (_, effects) = step(chat, &page, None, 3 * 60 * 60 * 1_000);
    assert!(matches!(&effects[..], [Effect::AskLeader { result_id, .. }] if result_id == "r2"), "{effects:?}");
}

/// Live 29.12: after a reload the page holds the last ten messages, and the ask is not among them.
#[test]
fn a_page_of_ten_messages_still_reaches_the_leader_in_both_turns() {
    let turn = |ask: &str, text: &str, name: &str| {
        let mut rows = vec![msg(ask, text)];
        for i in 1..=7 {
            rows.extend([msg(&format!("r{name}{i}"), "```run\nls\n```"), msg(&format!("out{name}{i}"), output::HEAD)]);
        }
        rows.push(msg(&format!("r{name}"), "DONE: all"));
        rows
    };
    let last = |rows: &[NormalizedMessage]| rows[rows.len().saturating_sub(10)..].to_vec();
    let first = turn("cmd", "/autopilot\n@run host:/work\nfix tests", "a");
    let (chat, effects) = step(record(), &first[..2], None, 1);
    assert!(effects.is_empty());
    let (chat, effects) = step(chat, &last(&first[..first.len() - 1]), None, 2);
    assert!(effects.is_empty(), "the turn works: {effects:?}");
    let (chat, effects) = step(chat, &last(&first), None, 3);
    assert!(matches!(&effects[..], [Effect::AskSummarizer { result_id, .. }] if result_id == "ra"), "{effects:?}");
    let ack = reply(&chat, "fix tests");
    let (chat, _) = step(chat, &last(&first), ack, 4);
    let ack = reply(&chat, FIX);
    let (chat, effects) = step(chat, &last(&first), ack, 5);
    let [Effect::SendCorrection { text, .. }] = &effects[..] else { panic!("{effects:?}") };
    let second = turn("sent", text, "b");
    let ack = reply(&chat, "sent");
    let (chat, effects) = step(chat, &last(&first), ack, 6);
    assert!(effects.is_empty(), "the old answer is not the answer to the correction: {effects:?}");
    let (chat, effects) = step(chat, &last(&second[..second.len() - 1]), None, 7);
    assert!(effects.is_empty(), "{effects:?}");
    let (_, effects) = step(chat, &last(&second), None, 8);
    assert!(matches!(&effects[..], [Effect::AskLeader { result_id, .. }] if result_id == "rb"), "{effects:?}");
}

#[test]
fn only_two_finished_text_turns_reach_the_leader() {
    let opening = ask::with_instruction("/autopilot\n@run host:/work\nfix tests");
    let mut page = vec![msg("cmd", &opening)];
    let mut chat = record();
    let mut reviews = Vec::new();
    let block = "```run\nls\n```";
    for (at, id, text, receipt) in [
        (1, "r1", block, None),
        (2, "out1", output::HEAD, None),
        (3, "r2", block, None),
        (4, "out2", output::HEAD, None),
        (5, "r3", "DONE: first", None),
        (6, "", "", Some("fix tests")),
        (7, "", "", Some(FIX)),
        (8, "r4", block, Some("sent")),
        (1_700_000, "out3", output::HEAD, None),
        (1_900_000, "r5", "DONE: second", None),
        (1_900_001, "", "", Some(DONE)),
    ] {
        if !id.is_empty() { page.push(msg(id, text)); }
        let ack = receipt.and_then(|body| reply(&chat, body));
        let (next, effects) = step(chat, &page, ack, at);
        chat = next;
        match (at, effects.as_slice()) {
            (5, [Effect::AskSummarizer { prompt, .. }]) => {
                assert!(prompt.contains("fix tests") && !prompt.contains("@run") && !prompt.contains("You work on"));
            }
            (6 | 1_900_000, [Effect::AskLeader { result_id, prompt, .. }]) => {
                assert!(!prompt.contains(output::HEAD) && !prompt.contains("@run"));
                reviews.push(result_id.clone());
            }
            (7, [Effect::SendCorrection { text, .. }]) => {
                assert!(text.starts_with("@run host:/work\n") && text.ends_with("fix"));
                page.push(msg("sent", &ask::with_instruction(text)));
            }
            (1_900_001, [Effect::StopRun { .. }, ..]) => (),
            (1..=4 | 8 | 1_700_000, []) => (),
            _ => panic!("tick {at}: {effects:?}"),
        }
    }
    assert_eq!(reviews, ["r3", "r5"]);
}
