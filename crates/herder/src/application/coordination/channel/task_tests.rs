use super::super::model::MAX_TEXT_BYTES;
use super::super::{Channel, fold};
use super::*;

const CLOCK: Clock<'static> = Clock {
    now_ms: 5,
    at: "t5",
    new_id: "m-1",
};

fn line(from: &str, id: &str, state: Option<GoalState>) -> TaskLine {
    TaskLine {
        id: id.into(),
        goal: GoalLine {
            from: from.into(),
            state,
            ..GoalLine::default()
        },
        ..TaskLine::default()
    }
}

fn filed(from: &str, text: &str, area: Option<&str>) -> TaskLine {
    let mut filed = line(from, "", Some(GoalState::Open));
    filed.goal.text = Some(text.into());
    filed.area = area.map(Into::into);
    filed
}

fn done(from: &str, id: &str) -> TaskLine {
    let mut done = line(from, id, Some(GoalState::Done));
    done.goal.note = Some("PR 1".into());
    done
}

fn decide(channel: &Channel, line: TaskLine) -> TaskDecision {
    decide_task(channel, "roadmap", line, &CLOCK).unwrap()
}

/// The file content after each step, as the store would write it.
fn after(content: &str, line: TaskLine) -> (String, TaskDecision) {
    let decision = decide(&fold(content), line);
    let written = decision.line.clone().map_or(String::new(), |l| l + "\n");
    (format!("{content}{written}"), decision)
}

const TEAM: &str = concat!(
    r#"{"type":"join","from":"dot","areas":["*"]}"#,
    "\n",
    r#"{"type":"join","from":"phone","areas":["UserIO","telegram"]}"#,
    "\n",
);

#[test]
fn an_item_goes_to_the_member_of_its_area_and_the_rest_to_the_default_one() {
    let asked = |area| after(TEAM, filed("chat", "broken", area)).1.asked;
    assert_eq!(asked(Some("userio")).as_deref(), Some("phone"));
    assert_eq!(asked(Some("vpn")).as_deref(), Some("dot"));
    assert_eq!(asked(None).as_deref(), Some("dot"));
    let nobody = after("", filed("chat", "broken", None)).1;
    assert_eq!((nobody.asked, nobody.task.assignee), (None, None));
    let own = after(TEAM, filed("dot", "broken", None)).1;
    assert_eq!(own.asked, None, "no letter to oneself");
}

#[test]
fn a_filed_item_is_taken_ticked_and_closed() {
    let (file, new) = after(TEAM, filed("chat", "Calls do not ring", Some("userio")));
    let id = new.task.id.clone();
    assert_eq!(new.task.goal.state, GoalState::Open);
    let channel = fold(&file);
    assert!(channel.skipped.is_empty(), "{file}");
    assert_eq!(channel.tasks[&id], new.task);
    let letter = &channel.posts[0];
    assert_eq!(letter.to, ["phone"]);
    for part in ["Calls do not ring", id.as_str(), "\"state\":\"active\""] {
        assert!(letter.text.contains(part), "{part}: {}", letter.text);
    }

    let (file, taken) = after(&file, line("dot", &id, Some(GoalState::Active)));
    assert_eq!(taken.task.assignee.as_deref(), Some("dot"), "offered is not held");
    let (file, closed) = after(&file, done("dot", &id.to_uppercase()));
    assert_eq!(closed.task.assignee.as_deref(), Some("dot"));
    assert_eq!(closed.task.goal.from, "chat", "who filed it stays");
    assert_eq!(fold(&file).tasks[&id].goal.note.as_deref(), Some("PR 1"));
    assert_eq!(fold(&file).tasks.len(), 1);
}

#[test]
fn a_held_item_is_not_taken_by_accident() {
    let (file, _) = after("", TaskLine {
        id: "X-1".into(),
        ..filed("chat", "one", None)
    });
    let (file, _) = after(&file, line("a", "x-1", Some(GoalState::Active)));
    let (file, second) = after(&file, line("b", "X-1", Some(GoalState::Active)));
    assert_eq!(second.held_by.as_deref(), Some("a"));
    assert_eq!(second.line, None);
    let (file, freed) = after(&file, line("b", "x-1", Some(GoalState::Open)));
    assert_eq!(freed.held_by.as_deref(), Some("a"), "nor freed to be taken next");
    assert_eq!(freed.line, None);
    let (file, moved) = after(&file, TaskLine {
        assignee: Some("b".into()),
        ..line("lead", "x-1", None)
    });
    assert_eq!(moved.asked.as_deref(), Some("b"), "handed over with a letter");
    let (_, released) = after(&file, line("b", "x-1", Some(GoalState::Open)));
    assert_eq!(released.task.assignee, None);
}

#[test]
fn explicit_self_assignment_activates_but_an_offer_does_not() {
    let (file, _) = after("", TaskLine { id: "x".into(), ..filed("lead", "one", None) });
    let (file, _) = after(&file, line("herder-hands-r", "x", Some(GoalState::Active)));
    let (file, offered) = after(&file, TaskLine {
        assignee: Some("pro100-dot".into()),
        ..line("herder-hands-r", "x", Some(GoalState::Open))
    });
    assert_eq!((offered.task.goal.state, offered.asked), (GoalState::Open, None));
    for (state, wanted) in [
        (None, GoalState::Active),
        (Some(GoalState::Open), GoalState::Active),
        (Some(GoalState::Active), GoalState::Active),
        (Some(GoalState::Blocked), GoalState::Blocked),
        (Some(GoalState::Done), GoalState::Done),
        (Some(GoalState::Cancelled), GoalState::Cancelled),
    ] {
        let (taken_file, taken) = after(&file, TaskLine {
            assignee: Some("pro100-dot".into()),
            ..if wanted == GoalState::Done { done("pro100-dot", "x") } else { line("pro100-dot", "x", state) }
        });
        assert_eq!(taken.task.goal.state, wanted, "{state:?}");
        assert_eq!(fold(&taken_file).tasks["x"], taken.task);
    }
}

#[test]
fn a_late_answer_does_not_touch_an_item_the_hand_out_took_back() {
    let (file, _) = after("", TaskLine { id: "x".into(), ..filed("lead", "one", None) });
    let (file, _) = after(&file, line("herder-hands-r", "x", Some(GoalState::Active)));
    let given = TaskLine { assignee: Some("pro100-dot".into()), ..line("herder-hands-r", "x", Some(GoalState::Open)) };
    let (file, given) = after(&file, given);
    assert_eq!((given.task.assignee.as_deref(), given.asked.as_deref()), (Some("pro100-dot"), None), "given without a letter of its own");
    let back = TaskLine { assignee: Some("herder-hands-r".into()), ..line("herder-hands-r", "x", Some(GoalState::Active)) };
    let (file, back) = after(&file, back);
    assert_eq!(back.task.assignee.as_deref(), Some("herder-hands-r"), "taken back while the member holds it");
    let mut said = line("pro100-dot", "x", None);
    said.goal.note = Some("half".into());
    let reclaim = TaskLine { assignee: Some("pro100-dot".into()), ..line("pro100-dot", "x", Some(GoalState::Open)) };
    for late in [done("pro100-dot", "x"), line("pro100-dot", "x", Some(GoalState::Blocked)), said, reclaim] {
        let (_, late) = after(&file, late);
        assert_eq!((late.held_by.as_deref(), late.line), (Some("herder-hands-r"), None));
    }
    let moved = TaskLine { assignee: Some("owner".into()), ..line("lead", "x", Some(GoalState::Active)) };
    assert_eq!(after(&file, moved).1.task.assignee.as_deref(), Some("owner"), "an explicit assignee still moves it");
}

#[test]
fn the_next_mailed_member_keeps_the_offer_when_the_previous_one_answers_late() {
    for legacy in [false, true] {
        let (file, _) = after("", TaskLine { id: "x".into(), ..filed("lead", "one", None) });
        let give = |file: &str, member: &str| {
            let from = if legacy { member } else { "herder-hands-r" };
            let mut offer = line(from, "x", Some(GoalState::Open));
            offer.assignee = Some(member.into());
            offer.goal.at = Some("1970-01-01T00:00:00Z".into());
            let file = if legacy {
                // Older hand-outs wrote in the member's name. Replay that
                // journal line rather than submitting it as a new claim.
                format!("{file}{}\n", render_entry(&Entry::Task(offer)))
            } else {
                let (file, offered) = after(file, offer);
                assert_eq!(offered.held_by, None);
                assert_eq!(offered.asked, None, "only the workflow sends the offer");
                file
            };
            let channel = fold(&file);
            let task = &channel.tasks["x"];
            assert_eq!(task.assignee.as_deref(), Some(member));
            assert_eq!(task.goal.state, GoalState::Open);
            assert!(task.member_reservation);
            assert_eq!(task.self_assigned, legacy, "a current offer is not an acceptance");
            file
        };
        let (file, _) = after(&file, line("herder-hands-r", "x", Some(GoalState::Active)));
        let file = give(&file, "first");
        let (file, _) = after(&file, TaskLine {
            assignee: Some("herder-hands-r".into()),
            ..line("herder-hands-r", "x", Some(GoalState::Active))
        });
        let file = give(&file, "second");
        // Reload after the ordinary one-hour offer window: a letter reply
        // could have taken the job without setting active.
        let channel = fold(&file);
        let clock = Clock { now_ms: ANSWER_MS + 1, ..CLOCK };
        for late in [
            line("first", "x", Some(GoalState::Active)),
            line("first", "x", Some(GoalState::Blocked)),
            done("first", "x"),
            TaskLine {
                assignee: Some("first".into()),
                ..line("first", "x", Some(GoalState::Open))
            },
            TaskLine {
                assignee: Some("third".into()),
                ..line("herder-hands-other", "x", Some(GoalState::Open))
            },
        ] {
            let late = decide_task(&channel, "roadmap", late, &clock).unwrap();
            assert_eq!((late.held_by.as_deref(), late.line), (Some("second"), None));
            assert_eq!(late.task.goal.state, GoalState::Open);
        }
        let (_, taken) = after(&file, line("second", "x", Some(GoalState::Active)));
        assert_eq!(taken.task.assignee.as_deref(), Some("second"));
        assert_eq!(taken.task.goal.state, GoalState::Active);
        let (file, handed_back) = after(&file, TaskLine {
            assignee: Some("herder-hands-r".into()),
            ..line("herder-hands-r", "x", Some(GoalState::Active))
        });
        assert_eq!(handed_back.task.assignee.as_deref(), Some("herder-hands-r"));
        assert_eq!(fold(&file).tasks["x"], handed_back.task);
    }
}

#[test]
fn filing_the_same_words_twice_keeps_the_work_and_reopens_a_closed_item() {
    let (file, new) = after("", filed("chat", "one", None));
    let (file, _) = after(&file, line("a", &new.task.id, Some(GoalState::Active)));
    let (file, again) = after(&file, filed("chat", "one", None));
    assert_eq!(again.line, None);
    assert_eq!(again.task.assignee.as_deref(), Some("a"));
    let (file, _) = after(&file, done("a", &new.task.id));
    let (_, broken) = after(&file, filed("chat", "one", None));
    assert_eq!(broken.task.goal.state, GoalState::Open);
    let (_, broken) = after(&format!("{TEAM}{file}"), filed("chat", "one", None));
    assert_eq!(broken.asked.as_deref(), Some("dot"), "it broke again: a new letter");
}

#[test]
fn new_words_keep_the_item_and_the_same_call_writes_once() {
    let item = TaskLine {
        id: "x".into(),
        ..filed("chat", "one", None)
    };
    let (file, _) = after("", item);
    let mut words = line("chat", "x", None);
    words.goal.text = Some("one, on Android".into());
    let (file, renamed) = after(&file, words.clone());
    assert_eq!(renamed.task.goal.text, "one, on Android");
    assert_eq!(fold(&file).tasks.len(), 1);
    words.goal.at = Some("later".into());
    assert_eq!(after(&file, words).1.line, None);
}

#[test]
fn edited_words_clear_a_router_kind_but_keep_a_filers_kind() {
    for (judged, expected) in [(true, None), (false, Some("security"))] {
        let mut first = filed("chat", "one", None);
        first.kind = Some("security".into());
        first.kind_by = judged.then(|| "free-model".into());
        first.kind_reason = judged.then(|| "keys are involved".into());
        let (file, _) = after("", first);
        let id = fold(&file).tasks.keys().next().unwrap().clone();
        let mut changed = line("chat", &id, None);
        changed.goal.text = Some("one, on Android".into());
        let next = after(&file, changed).1.task;
        assert_eq!(next.kind.as_deref(), expected, "judged={judged}");
        assert_eq!(next.kind_by.is_some(), judged && expected.is_some());
    }
}

#[test]
fn waiting_for_the_owner_ends_when_work_goes_on() {
    let item = TaskLine {
        id: "x".into(),
        needs_owner: Some(true),
        ..filed("a", "one", None)
    };
    let (file, waiting) = after("", item);
    assert!(waiting.task.needs_owner);
    let (_, on) = after(&file, line("a", "x", Some(GoalState::Active)));
    assert!(!on.task.needs_owner);
    let (_, closed) = after(&file, done("a", "x"));
    assert!(!closed.task.needs_owner);
}

#[test]
fn refusals_name_the_reason() {
    let code = |line| decide_task(&Channel::default(), "t", line, &CLOCK).unwrap_err();
    assert_eq!(code(line("a", "x", Some(GoalState::Done))), "task_not_found");
    assert_eq!(code(line("a", "", Some(GoalState::Open))), "empty_text");
    assert_eq!(code(line("a", "x y", None)), "invalid_task_id");
    assert_eq!(code(filed("a", "x", Some(&"y".repeat(65)))), "invalid_areas");
}

#[test]
fn an_item_is_closed_only_with_a_proof_given_at_that_moment() {
    let (file, _) = after("", TaskLine {
        id: "x".into(),
        ..filed("a", "one", None)
    });
    let mut looking = line("a", "x", Some(GoalState::Active));
    looking.goal.note = Some("looking".into());
    let (file, _) = after(&file, looking);
    for note in [None, Some("  ".to_string())] {
        let mut bare = line("a", "x", Some(GoalState::Done));
        bare.goal.note = note;
        let refused = decide_task(&fold(&file), "t", bare, &CLOCK);
        assert_eq!(refused.unwrap_err(), "proof_required_in_note");
    }
    let (file, _) = after(&file, done("a", "x"));
    let again = after(&file, line("a", "x", Some(GoalState::Done))).1;
    assert_eq!(again.line, None, "closed already");
    let dropped = after(&file, line("a", "x", Some(GoalState::Cancelled))).1;
    assert_eq!(dropped.task.goal.state, GoalState::Cancelled);
}

#[test]
fn the_longest_item_still_wakes_its_member() {
    let mut long = filed("chat", &"ж".repeat(MAX_TEXT_BYTES / 2), None);
    long.goal.check = Some("ж".repeat(MAX_TEXT_BYTES / 2));
    let (file, new) = after(TEAM, long);
    assert_eq!(new.asked.as_deref(), Some("dot"));
    let channel = fold(&file);
    assert!(channel.posts[0].text.contains("goal_list"), "where the rest is");
    assert_eq!(channel.tasks[&new.task.id].goal.text.len(), MAX_TEXT_BYTES);
}

#[test]
fn hand_written_items_fold() {
    let channel = fold(r#"{"type":"task","id":"x","from":"a","text":"fix"}"#);
    assert!(channel.skipped.is_empty());
    assert_eq!(channel.tasks["x"].goal.state, GoalState::Open);
    assert!(channel.goals.is_empty(), "not a's own goal");
}

/// The closing letter is a notice: id, the result with the PR, and the one way
/// back. It assigns no checking task.
#[test]
fn an_item_closed_by_another_agent_tells_its_author_with_no_task() {
    let mut item = filed("chat", "admin is broken", None);
    item.goal.check = Some("the page opens".into());
    let (file, _) = after(TEAM, item);
    let id = fold(&file).tasks.values().next().unwrap().id.clone();
    let (file, closed) = after(&file, done("dot", &id));
    assert_eq!(closed.task.goal.state, GoalState::Done);
    let channel = fold(&file);
    let letter = channel.posts.last().unwrap();
    assert_eq!((letter.from.as_str(), letter.to.as_slice()), ("dot", ["chat".to_owned()].as_slice()));
    for part in ["PR 1", "the page opens", "check it yourself", "\"state\":\"open\"", "\"assignee\":\"dot\""] {
        assert!(letter.text.contains(part), "lacks {part}: {}", letter.text);
    }
    let (_, again) = after(&file, done("dot", &id));
    assert_eq!(again.line, None, "one letter for one close");

    let mut back = line("chat", &id, Some(GoalState::Open));
    back.assignee = Some("dot".into());
    back.goal.note = Some("still 502".into());
    assert_eq!(after(&file, back).1.asked.as_deref(), Some("dot"));
}

#[test]
fn an_author_who_closes_its_own_item_gets_no_letter() {
    let (file, _) = after(TEAM, filed("chat", "broken", None));
    let id = fold(&file).tasks.values().next().unwrap().id.clone();
    let letters = fold(&file).posts.len();
    assert_eq!(fold(&after(&file, done("chat", &id)).0).posts.len(), letters);
}

/// `reached` names everyone the change wrote to, as its letters name them.
#[test]
fn the_decision_names_everyone_the_change_wrote_to() {
    let (file, asked) = after(TEAM, filed("chat", "admin is broken", None));
    assert_eq!(asked.reached, ["dot"], "the member of the area is asked");
    let id = fold(&file).tasks.values().next().unwrap().id.clone();
    let (file, closed) = after(&file, done("dot", &id));
    assert_eq!(closed.reached, ["chat"], "the author gets the letter for a check");
    assert_eq!(after(&file, done("dot", &id)).1.reached, Vec::<String>::new(), "nothing is written, so nobody is reached");
}

#[test]
fn title_is_optional_and_one_line_of_at_most_eighty_characters() {
    for (title, valid) in [
        (None, true),
        (Some("Починить доску".into()), true),
        (Some("я".repeat(80)), true),
        (Some("я".repeat(81)), false),
        (Some("".into()), false),
        (Some("   ".into()), false),
        (Some("два\nслова".into()), false),
        (Some("два\rслова".into()), false),
        (Some("два\u{2028}слова".into()), false),
    ] {
        let line = TaskLine { id: "x".into(), title, ..filed("lead", "Worker text", None) };
        assert_eq!(check_task_line(&line), if valid { Ok(()) } else { Err("invalid_title") });
    }
}

#[test]
fn title_survives_folding_and_updates_without_changing_worker_text() {
    let (file, _) = after("", TaskLine {
        id: "x".into(), title: Some("Починить доску".into()), ..filed("lead", "Worker text", None)
    });
    let (file, _) = after(&file, line("lead", "x", Some(GoalState::Active)));
    let channel = fold(&file);
    assert_eq!(channel.tasks["x"].title.as_deref(), Some("Починить доску"));
    assert_eq!(channel.tasks["x"].goal.text, "Worker text");
}

#[test]
fn a_new_name_is_no_news_of_the_work() {
    let (file, _) = after("", TaskLine { id: "x".into(), ..filed("lead", "Worker text", None) });
    let (file, _) = after(&file, line("worker", "x", Some(GoalState::Active)));
    let before = fold(&file).tasks["x"].clone();
    let mut named = line("someone", "x", None);
    named.title = Some("Починить доску".into());
    named.goal.at = Some("2030-01-01T00:00:00Z".into());
    let next = next_task(Some(&before), named).unwrap();
    assert_eq!(next, Task { title: Some("Починить доску".into()), ..before });
}

#[test]
fn only_an_explicit_release_without_a_due_clears_the_hand_out_timer() {
    for (automatic, state, assignee, due, expected) in [
        (true, Some(GoalState::Open), Some(""), None, true),
        (false, Some(GoalState::Open), Some(""), None, false),
        (true, Some(GoalState::Open), Some(""), Some("2027-01-02"), false),
        (true, Some(GoalState::Open), None, None, false),
        (true, Some(GoalState::Open), Some("dot"), None, false),
        (true, Some(GoalState::Active), Some(""), None, false),
        (true, None, Some(""), None, false),
    ] {
        let task = Task { due_for_hand_out: automatic, ..Task::default() };
        let line = TaskLine {
            assignee: assignee.map(str::to_owned),
            due: due.map(str::to_owned),
            goal: GoalLine { state, ..GoalLine::default() },
            ..TaskLine::default()
        };
        assert_eq!(clears_hand_out_due(Some(&task), &line), expected, "{line:?}");
    }
}

#[test]
fn an_author_release_does_not_reassign_the_item_to_that_author() {
    let (file, created) = after("", filed("coordinator", "old work", None));
    let (file, _) = after(&file, TaskLine { assignee: Some("coordinator".into()), ..line("coordinator", &created.task.id, Some(GoalState::Active)) });
    let mut release = line("coordinator", &created.task.id, Some(GoalState::Open));
    release.goal.note = Some("give it to a worker, not to me".into());
    let (file, released) = after(&file, release);
    assert_eq!(released.task.assignee, None);
    assert_eq!(released.task.returned_by.as_deref(), Some("coordinator"));
    assert_eq!(released.asked, None);

    let (_, claimed) = after(&file, line("herder-hands-r", &created.task.id, Some(GoalState::Active)));
    assert_eq!(claimed.task.assignee.as_deref(), Some("herder-hands-r"));
    assert_eq!(claimed.task.returned_by.as_deref(), Some("coordinator"));
}

#[test]
fn an_author_postponement_with_due_keeps_the_author() {
    let (file, created) = after("", filed("coordinator", "old work", None));
    let (file, _) = after(&file, TaskLine { assignee: Some("coordinator".into()), ..line("coordinator", &created.task.id, Some(GoalState::Active)) });
    let mut postpone = line("coordinator", &created.task.id, Some(GoalState::Open));
    postpone.due = Some("2030-01-02T00:00:00Z".into());
    postpone.goal.note = Some("напомнить позже".into());
    let postponed = after(&file, postpone).1;
    assert_eq!(postponed.task.assignee.as_deref(), Some("coordinator"));
    assert_eq!(postponed.task.returned_by, None);
}
