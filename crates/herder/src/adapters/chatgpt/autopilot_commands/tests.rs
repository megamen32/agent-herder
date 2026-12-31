use super::*;

fn message(id: &str, role: Role, text: &str) -> NormalizedMessage {
    NormalizedMessage { question: None,
        id: id.into(),
        role,
        text: text.into(),
        attachments: vec![],
        create_time: None,
        model: None,
        phase: None,
        completion_status: None,
        end_turn: None, tools: None, effort: None,
    }
}
fn answer(id: &str) -> NormalizedMessage {
    let mut m = message(id, Role::Assistant, "result");
    m.end_turn = Some(true);
    m.completion_status = Some("finished_successfully".into());
    m
}
fn detect(
    messages: &[NormalizedMessage],
    cursor: Option<&str>,
    own: &HashSet<String>,
) -> (
    Option<String>,
    Vec<DetectedCommand>,
    Option<NormalizedMessage>,
) {
    detect_commands(messages, cursor, own, None).unwrap()
}
fn user(id: &str, text: &str) -> NormalizedMessage {
    message(id, Role::User, text)
}
fn command(id: &str, command: Command) -> DetectedCommand {
    DetectedCommand {
        id: id.into(),
        command,
    }
}
fn context(
    messages: &[NormalizedMessage],
    own: &HashSet<String>,
    saved: Option<&NormalizedMessage>,
) -> Result<InitialContext, DetectionError> {
    initial_context(messages, "cmd", None, own, saved)
}

#[test]
fn first_observation_only_records_boundary() {
    let (cursor, commands, _) = detect(&[user("old", "/autopilot")], None, &HashSet::new());
    assert_eq!(cursor.as_deref(), Some("old"));
    assert!(commands.is_empty());
}
#[test]
fn old_command_before_boundary_is_ignored() {
    let (_, commands, _) = detect(
        &[user("old", "/autopilot"), user("boundary", "hello")],
        Some("boundary"),
        &HashSet::new(),
    );
    assert!(commands.is_empty());
}
#[test]
fn quotes_and_commands_inside_long_text_are_ignored() {
    let (_, commands, _) = detect(
        &[
            user("a", "> /autopilot"),
            user("b", "please use /autopilot"),
            user("c", "notes\n/autopilot"),
        ],
        Some(""),
        &HashSet::new(),
    );
    assert!(commands.is_empty());
}
#[test]
fn exact_start_after_trim() {
    assert_eq!(
        detect(&[user("a", " \t/autopilot\n")], Some(""), &HashSet::new()).1,
        vec![command("a", Command::Start(None))]
    );
}
#[test]
fn command_word_alone_on_its_first_line_starts_with_the_task_below() {
    // The task pasted under the command word is the body of the same message: the command is still a start.
    for text in ["/autopilot\nЗадача из трёх шагов\n1. красный", "/autopilot\r\nзадача", "/autopilot\n\nзадача"] {
        assert_eq!(
            detect(&[user("a", text)], Some(""), &HashSet::new()).1,
            vec![command("a", Command::Start(None))],
            "{text:?}"
        );
    }
    assert!(detect(&[user("a", "/autopilotoff\nx")], Some(""), &HashSet::new()).1.is_empty());
}
#[test]
fn text_that_begins_on_the_command_line_may_take_several_lines() {
    // Only a bare `off` turns the autopilot off: a task that begins with that word is a task.
    for (text, hint) in [
        ("/autopilot fix\nmore", "fix\nmore"),
        ("/autopilot fix\r\n\r\nmore\n", "fix\r\n\r\nmore"),
        ("/autopilot off\nthe alarm", "off\nthe alarm"),
    ] {
        assert_eq!(
            detect(&[user("a", text)], Some(""), &HashSet::new()).1,
            vec![command("a", Command::Start(Some(hint.into())))],
            "{text:?}"
        );
    }
}
#[test]
fn a_longer_word_is_not_the_command() {
    assert!(detect(&[user("a", "/autopilotoff\nx")], Some(""), &HashSet::new()).1.is_empty());
}
#[test]
fn exact_off_after_trim() {
    assert_eq!(
        detect(
            &[user("a", "  /autopilot off  ")],
            Some(""),
            &HashSet::new()
        )
        .1,
        vec![command("a", Command::Off)]
    );
}
#[test]
fn start_with_hint() {
    assert_eq!(
        detect(
            &[user("a", "/autopilot fix this")],
            Some(""),
            &HashSet::new()
        )
        .1,
        vec![command("a", Command::Start(Some("fix this".into())))]
    );
}
#[test]
fn case_and_extra_spaces_are_not_normalized_as_off() {
    let (_, commands, _) = detect(
        &[
            user("a", "/Autopilot"),
            user("b", "/autopilot  off"),
            user("c", "/autopilot OFF"),
        ],
        Some(""),
        &HashSet::new(),
    );
    assert_eq!(
        commands,
        vec![
            command("b", Command::Start(Some("off".into()))),
            command("c", Command::Start(Some("OFF".into())))
        ]
    );
}
#[test]
fn own_receipted_messages_are_ignored() {
    assert!(detect(
        &[user("own", "/autopilot")],
        Some(""),
        &HashSet::from(["own".into()])
    )
    .1
    .is_empty());
}
#[test]
fn start_then_off_keeps_order() {
    assert_eq!(
        detect(
            &[user("a", "/autopilot"), user("b", "/autopilot off")],
            Some(""),
            &HashSet::new()
        )
        .1,
        vec![
            command("a", Command::Start(None)),
            command("b", Command::Off)
        ]
    );
}
#[test]
fn off_then_start_keeps_order() {
    assert_eq!(
        detect(
            &[user("a", "/autopilot off"), user("b", "/autopilot")],
            Some(""),
            &HashSet::new()
        )
        .1,
        vec![
            command("a", Command::Off),
            command("b", Command::Start(None))
        ]
    );
}
#[test]
fn assistant_reply_is_not_a_command() {
    assert!(detect(
        &[message("a", Role::Assistant, "/autopilot")],
        Some(""),
        &HashSet::new()
    )
    .1
    .is_empty());
}
#[test]
fn persisted_cursor_prevents_replay_after_restart() {
    let messages = [user("a", "/autopilot")];
    let (cursor, commands, _) = detect(&messages, Some(""), &HashSet::new());
    assert_eq!(commands.len(), 1);
    assert!(detect(&messages, cursor.as_deref(), &HashSet::new())
        .1
        .is_empty());
}
#[test]
fn lost_cursor_stops_without_guessing() {
    assert_eq!(
        detect_commands(
            &[user("new", "/autopilot")],
            Some("lost"),
            &HashSet::new(),
            None
        ),
        Err(DetectionError::BoundaryLost)
    );
}
#[test]
fn empty_first_observation_allows_new_commands() {
    let cursor = detect(&[], None, &HashSet::new()).0;
    assert_eq!(
        detect(
            &[user("a", "/autopilot")],
            cursor.as_deref(),
            &HashSet::new()
        )
        .1
        .len(),
        1
    );
}
#[test]
fn retains_previous_result_after_tail_eviction() {
    let result = answer("answer");
    let (_, _, saved) = detect_commands(
        &[user("boundary", "goal"), result.clone()],
        None,
        &HashSet::new(),
        None,
    )
    .unwrap();
    assert_eq!(saved, Some(result.clone()));
    let (_, _, saved) = detect_commands(
        &[user("boundary", "goal"), user("cmd", "/autopilot")],
        Some("boundary"),
        &HashSet::new(),
        saved.as_ref(),
    )
    .unwrap();
    assert_eq!(saved, Some(result));
}
#[test]
fn goal_is_last_meaningful_non_own_user_message() {
    let messages = [
        user("goal", "real goal"),
        user("blank", "  "),
        user("own", "herder text"),
        answer("result"),
        user("cmd", "/autopilot"),
    ];
    let ctx = context(&messages, &HashSet::from(["own".into()]), None).unwrap();
    assert_eq!(ctx.goal.as_ref().map(|m| m.id.as_str()), Some("goal"));
    assert_eq!(ctx.blocked_reason, None);
}
#[test]
fn last_finished_answer_before_command_is_result() {
    let mut unfinished = answer("unfinished");
    unfinished.end_turn = Some(false);
    let messages = [
        user("goal", "goal"),
        answer("old"),
        answer("new"),
        unfinished,
        user("cmd", "/autopilot"),
    ];
    assert_eq!(
        context(&messages, &HashSet::new(), None)
            .unwrap()
            .result
            .unwrap()
            .id,
        "new"
    );
}
#[test]
fn attachment_only_message_is_goal() {
    let mut goal = user("goal", " ");
    goal.attachments
        .push(crate::domain::attachment::AttachmentMetadata {
            id: "file".into(),
            name: "task.md".into(),
            mime_type: "text/markdown".into(),
            image: false,
        });
    let ctx = context(
        &[goal, answer("result"), user("cmd", "/autopilot")],
        &HashSet::new(),
        None,
    )
    .unwrap();
    let goal = ctx.goal.unwrap();
    assert_eq!(goal.id, "goal");
    assert!(goal.text.contains("task.md"));
    assert_eq!(ctx.blocked_reason, None);
}
#[test]
fn missing_goal_is_blocked_with_reason() {
    let ctx = context(
        &[user("blank", "  "), answer("result"), user("cmd", "/autopilot")],
        &HashSet::new(),
        None,
    )
    .unwrap();
    assert!(ctx.goal.is_none());
    assert!(ctx.blocked_reason.unwrap().contains("goal"));
}
#[test]
fn missing_result_is_blocked_with_reason() {
    let ctx = context(
        &[user("goal", "goal"), user("cmd", "/autopilot")],
        &HashSet::new(),
        None,
    )
    .unwrap();
    assert!(ctx.result.is_none());
    assert!(ctx.blocked_reason.unwrap().contains("result"));
}
#[test]
fn reply_to_command_is_not_result() {
    let ctx = context(
        &[
            user("goal", "goal"),
            user("cmd", "/autopilot"),
            answer("reply"),
        ],
        &HashSet::new(),
        None,
    )
    .unwrap();
    assert!(ctx.result.is_none());
    assert!(ctx.blocked_reason.is_some());
}

#[test]
fn detection_does_not_save_reply_after_new_command() {
    let before = answer("before");
    let messages = [
        user("goal", "goal"),
        before.clone(),
        user("cmd", "/autopilot"),
        answer("reply"),
    ];
    let (_, _, saved) = detect(&messages, Some("goal"), &HashSet::new());
    assert_eq!(saved, Some(before));
}
#[test]
fn saved_result_is_used_when_evicted() {
    let result = answer("saved");
    let ctx = context(
        &[user("goal", "goal"), user("cmd", "/autopilot")],
        &HashSet::new(),
        Some(&result),
    )
    .unwrap();
    assert_eq!(ctx.result, Some(result));
}
#[test]
fn missing_command_boundary_is_error() {
    assert_eq!(
        context(&[user("goal", "goal")], &HashSet::new(), None),
        Err(DetectionError::BoundaryLost)
    );
}

#[test]
fn command_opening_the_chat_takes_the_task_below_as_goal() {
    let messages = [user("cmd", "/autopilot\nзадача\n1. шаг"), answer("result")];
    let ctx = context(&messages, &HashSet::new(), None).unwrap();
    assert_eq!(ctx.goal.as_ref().map(|m| m.id.as_str()), Some("cmd"));
    assert_eq!(ctx.goal.as_ref().map(|m| m.text.as_str()), Some("задача\n1. шаг"));
    assert_eq!(ctx.result.as_ref().map(|m| m.id.as_str()), Some("result"));
    assert_eq!(ctx.blocked_reason, None);
    assert_eq!(ctx.preceding.len(), 1, "the summarizer history is the task body alone");
}
#[test]
fn command_opening_the_chat_takes_the_hint_on_its_line_as_goal() {
    let messages = [user("cmd", "/autopilot fix this"), answer("result")];
    let ctx = context(&messages, &HashSet::new(), None).unwrap();
    assert_eq!(ctx.goal.as_ref().map(|m| m.text.as_str()), Some("fix this"));
    assert_eq!(ctx.blocked_reason, None);
}
#[test]
fn command_opening_the_chat_waits_while_its_answer_runs() {
    let mut running = answer("running");
    running.end_turn = Some(false);
    running.completion_status = None;
    let ctx = context(
        &[user("cmd", "/autopilot\nзадача"), running],
        &HashSet::new(),
        None,
    )
    .unwrap();
    assert!(ctx.goal.is_some());
    assert!(ctx.result.is_none());
    assert_eq!(ctx.blocked_reason, None, "a running answer is a wait, not a block");
}
#[test]
fn command_opening_the_chat_without_task_stays_blocked() {
    let ctx = context(
        &[user("cmd", "/autopilot"), answer("result")],
        &HashSet::new(),
        None,
    )
    .unwrap();
    assert!(ctx.goal.is_none());
    assert_eq!(ctx.blocked_reason.unwrap(), "Missing goal and result");
}
#[test]
fn command_later_in_chat_keeps_goal_and_result_rules() {
    let ctx = context(
        &[user("goal", "goal"), user("cmd", "/autopilot\nзадача"), answer("reply")],
        &HashSet::new(),
        None,
    )
    .unwrap();
    assert_eq!(ctx.goal.as_ref().map(|m| m.id.as_str()), Some("goal"));
    assert!(ctx.result.is_none(), "a reply to a command issued mid-chat is not the result");
    assert!(ctx.blocked_reason.unwrap().contains("result"));
}
#[test]
fn opening_command_is_not_opening_after_an_earlier_user_message() {
    let ctx = context(
        &[user("hello", "  "), user("cmd", "/autopilot\nзадача"), answer("reply")],
        &HashSet::new(),
        None,
    )
    .unwrap();
    assert!(ctx.result.is_none());
    assert!(ctx.blocked_reason.is_some());
}

#[test]
fn goal_command_table() {
    let cases = [
        ("/goal ship it", Some(Command::Goal("ship it".into()))),
        ("/goal\nship it\nand test", Some(Command::Goal("ship it\nand test".into()))),
        ("/goal ship it\nand test", Some(Command::Goal("ship it\nand test".into()))),
        ("/goal off", Some(Command::Off)),
        ("/goal", None),
        ("/goals", None),
        ("text /goal ship", None),
    ];
    for (text, expected) in cases {
        let (_, commands, _) = detect(&[user("b", "hi"), user("cmd", text)], Some("b"), &HashSet::new());
        assert_eq!(commands.into_iter().next().map(|c| c.command), expected, "{text}");
    }
}

#[test]
fn a_turn_names_its_level_only_when_all_its_replies_agree() {
    let reply = |id: &str, model: &str, effort: &str| {
        let mut m = message(id, Role::Assistant, "text");
        (m.model, m.effort) = (Some(model.into()), Some(effort.into()));
        m
    };
    let end = |model: &str, effort: &str| NormalizedMessage { model: Some(model.into()), effort: Some(effort.into()), ..answer("end") };
    let medium = "gpt-6-2-thinking-wm";
    let chosen = |model: &str| NormalizedMessage { model: Some(model.into()), ..user("u", "go") };
    for (person, replies, expected) in [
        (user("u", "go"), vec![reply("c1", medium, "standard"), reply("c2", medium, "standard"), end(medium, "standard")], Some("6.2 Sol Medium")),
        (user("u", "go"), vec![reply("c1", medium, "extended"), end(medium, "standard")], None),
        (user("u", "go"), vec![reply("c1", "gpt-6-2", "standard"), end(medium, "standard")], None),
        (user("u", "go"), vec![message("c1", Role::Assistant, "text"), end(medium, "standard")], None),
        (user("u", "go"), vec![reply("c1", medium, "standard")], None),
        (user("u", "go"), vec![], None),
        (chosen("gpt-6-2"), vec![end(medium, "standard")], None),
        (chosen(medium), vec![end(medium, "extended")], Some("6.2 Sol High")),
    ] {
        assert_eq!(turn_model(&person, &replies), expected, "{replies:?}");
    }
}
