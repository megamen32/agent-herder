use super::super::tree::{Need, OWNER_SAID, need};
use super::super::fold;
use super::super::task::{Clock, TaskDecision, decide_task};
use super::*;

const CLOCK: Clock<'static> = Clock { now_ms: 5, at: "t5", new_id: "m-1" };

const PLAN: &str = concat!(
    r#"{"type":"join","from":"dot","areas":["*"]}"#,
    "\n",
    r#"{"type":"task","id":"g","level":"goal","from":"a","text":"Grow","lead":"dot","at":"2026-01-01"}"#,
    "\n",
    r#"{"type":"task","id":"d","level":"direction","parent":"g","from":"a","text":"Reach","at":"2026-01-01"}"#,
    "\n",
    r#"{"type":"task","id":"x","parent":"d","from":"a","text":"try","size":"S","at":"2026-01-01"}"#,
    "\n",
);

fn says(from: &str, id: &str, words: &str) -> TaskLine {
    TaskLine {
        id: id.into(),
        owner_said: Some(words.into()),
        goal: GoalLine { from: from.into(), ..GoalLine::default() },
        ..TaskLine::default()
    }
}

fn after(content: &str, line: TaskLine) -> Result<(String, TaskDecision), Code> {
    let decision = decide_task(&fold(content), "plan", line, &CLOCK)?;
    let written = decision.line.clone().map_or(String::new(), |l| l + "\n");
    Ok((format!("{content}{written}"), decision))
}

#[test]
fn the_owners_word_makes_the_branch_decide_and_reaches_its_lead() {
    let (file, said) = after(PLAN, says("owner", "G", "  Скорость важнее всего  ")).unwrap();
    assert_eq!(said.task.owner_said.as_deref(), Some("Скорость важнее всего"));
    assert_eq!(said.task.goal.note.as_deref(), Some("The owner's own words: Скорость важнее всего"));
    let channel = fold(&file);
    assert!(channel.skipped.is_empty(), "{file}");
    assert_eq!(need(&channel, &channel.tasks["g"], 0), Need::Decide { reason: OWNER_SAID });
    let letter = channel.posts.iter().find(|post| post.to == ["dot"]).expect("a letter to the lead");
    for part in ["owner's own words", "Скорость важнее всего", "\"g\"", "goal_set"] {
        assert!(letter.text.contains(part), "{part}: {}", letter.text);
    }

    // The decision of the lead is its note, and the words are settled with it.
    let mut decided = says("dot", "g", "");
    decided.owner_said = None;
    decided.goal.note = Some("Decided: speed first".into());
    let (file, _) = after(&file, decided).unwrap();
    let channel = fold(&file);
    assert_eq!(channel.tasks["g"].owner_said, None);
    assert_ne!(need(&channel, &channel.tasks["g"], 0), Need::Decide { reason: OWNER_SAID });
}

#[test]
fn a_branch_without_a_lead_tells_the_coordinator() {
    let (file, _) = after(PLAN, says("owner", "d", "Остановить это")).unwrap();
    let channel = fold(&file);
    assert_eq!(need(&channel, &channel.tasks["d"], 0), Need::Decide { reason: OWNER_SAID });
    let to: Vec<_> = channel.posts.iter().flat_map(|post| post.to.clone()).collect();
    assert!(to.iter().any(|who| who.starts_with("coordinator")), "{to:?}");
}

#[test]
fn only_the_owner_says_and_only_to_a_branch() {
    assert_eq!(after(PLAN, says("dot", "g", "мои слова")).err(), Some("say_owner_only"));
    assert_eq!(after(PLAN, says("owner", "x", "слова")).err(), Some("say_branch_only"));
    assert_eq!(after(PLAN, says("owner", "nothing", "слова")).err(), Some("say_branch_only"));
    assert_eq!(after(PLAN, says("owner", "g", "  ")).err(), Some("invalid_say"));
    assert_eq!(after(PLAN, says("owner", "g", &"я".repeat(MAX_SAY_BYTES))).err(), Some("invalid_say"));
}
