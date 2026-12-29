use super::*;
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
fn table_with_ask_restores_a_shortened_turn() {
    let ask = msg("ask", "/autopilot\n@run h:/w\nseven");
    let output = msg("out", output::HEAD);
    let answer = msg("answer", "DONE: finished");
    for (rows, expected) in [
        (vec![ask.clone(), output.clone(), answer.clone()], false),
        (vec![output.clone(), answer.clone()], true),
    ] {
        let snapshot = crate::adapters::chatgpt::passive::ConversationSnapshot { messages: rows, omitted: Some(true), contiguous_tail_start: Some("out".into()) };
        let restored = with_ask(&snapshot, Some(&ask));
        assert_eq!(restored.messages.first().map(|m| m.id.as_str()), Some(if expected { "ask" } else { "ask" }));
        assert_eq!(restored.contiguous_tail_start.as_deref(), Some(if expected { "ask" } else { "out" }));
    }
}

#[test]
fn latest_visible_ask_is_the_one_saved() {
    let old = msg("old", "@run h:/w\nold");
    let output = msg("out", output::HEAD);
    let new = msg("new", "@run h:/w\nnew");
    assert_eq!(latest_ask(&crate::adapters::chatgpt::passive::ConversationSnapshot { messages: vec![old, output, new], omitted: None, contiguous_tail_start: None }).unwrap().id, "new");
}

#[test]
fn reminder_and_truncated_output_are_not_answers() {
    let start = msg("cmd", "/autopilot\n@run h:/w\nbuild");
    let mut page = vec![start, msg("r1", "checking"), msg("hint", output::REMINDER)];
    let (chat, effects) = step(record(), &page, None, 1);
    assert!(effects.is_empty());
    page.push(msg("r2", "finished"));
    let (chat, effects) = step(chat, &page[2..], None, 2);
    assert!(effects.is_empty());
    let (_, effects) = step(chat, &page, None, 3);
    assert!(matches!(&effects[..], [Effect::AskSummarizer { result_id, prompt, .. }]
        if result_id == "r2" && !prompt.contains("[Reminder]")));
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
