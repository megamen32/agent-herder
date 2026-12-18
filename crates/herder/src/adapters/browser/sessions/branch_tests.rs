use super::*;
#[test]
fn chatgpt_recovery_accepts_all_provider_draft_id_forms() {
    let suffix = "11111111-1111-4111-8111-111111111111";
    for id in [
        format!("chatgpt::draft%3A{suffix}"),
        format!("draft:{suffix}"),
        format!("chatgpt::draft:{suffix}"),
    ] {
        assert!(matches!(
            Provider::ChatGpt.parse_id(&id).unwrap(),
            SessionId::Draft(key) if key == format!("draft:{suffix}")
        ));
    }
}
#[test]
fn chatgpt_recovery_without_an_attempt_is_empty() {
    let draft = Draft {
        id: "draft:11111111-1111-4111-8111-111111111111".into(),
        title: "test".into(),
        state: DraftState::Uncertain,
        remote_id: None,
        target_id: None,
        first_message: None,
        zai_attempt: None,
        chatgpt_attempt: None,
    };
    assert!(Sessions::recovery_attempt(&draft, "input").is_none());
}
#[test]
fn chatgpt_recovery_requires_the_exact_attempt_input() {
    let draft = Draft {
        id: "draft:11111111-1111-4111-8111-111111111111".into(),
        title: "test".into(),
        state: DraftState::Uncertain,
        remote_id: None,
        target_id: None,
        first_message: None,
        zai_attempt: None,
        chatgpt_attempt: Some(ChatGptAttempt {
            input: "input-1".into(),
            text: "same text".into(),
            ticket: Some("ticket-1".into()),
            remote: Some("11111111-1111-4111-8111-111111111111".into()),
            target: "bezbrowser-tab-1".into(),
            boundary: vec!["before-message".into()],
            binding: "a".repeat(64),
        }),
    };
    assert!(Sessions::recovery_attempt(&draft, "input-1").is_some());
    assert!(Sessions::recovery_attempt(&draft, "input-2").is_none());
}
#[test]
fn chatgpt_recovery_keeps_target_and_witness_ticket_without_a_route() {
    let draft = Draft {
        id: "draft:11111111-1111-4111-8111-111111111111".into(),
        title: "late route".into(),
        state: DraftState::Uncertain,
        remote_id: None,
        target_id: None,
        first_message: None,
        zai_attempt: None,
        chatgpt_attempt: Some(ChatGptAttempt {
            input: "input-1".into(),
            text: "same text".into(),
            ticket: Some("ticket-1".into()),
            remote: None,
            target: "bezbrowser-tab-1".into(),
            boundary: vec![],
            binding: "a".repeat(64),
        }),
    };
    let attempt = Sessions::recovery_attempt(&draft, "input-1").unwrap();
    assert_eq!(attempt.target, "bezbrowser-tab-1");
    assert_eq!(attempt.ticket.as_deref(), Some("ticket-1"));
    assert_eq!(attempt.remote, None);
}
#[test]
fn chatgpt_recovery_keeps_polling_after_a_stale_successful_read() {
    let boundary = vec!["old".into()];
    let stale = json!([{"id":"old","role":"user","text":"same"}]);
    let present = json!([
        {"id":"old","role":"user","text":"same"},
        {"id":"new","role":"user","text":"same"}
    ]);
    assert!(Sessions::exact_chatgpt_row(&stale, "same", &boundary).is_none());
    assert_eq!(
        Sessions::exact_chatgpt_row(&present, "same", &boundary).unwrap()["id"],
        "new"
    );
}

#[test]
fn chatgpt_recovery_normalizes_readback_and_accepts_image_only_rows() {
    let boundary = Vec::new();
    let rows = json!([
        {"id":"text","role":"user","text":"  same  "},
        {"id":"image","role":"user","text":"[Изображение]",
         "attachments":[{"id":"file","image":true}]}
    ]);
    assert_eq!(
        Sessions::exact_chatgpt_row(&rows, "same\n", &boundary).unwrap()["id"],
        "text"
    );
    assert_eq!(
        Sessions::exact_chatgpt_row(&rows, "", &boundary).unwrap()["id"],
        "image"
    );
}

#[test]
fn unknown_cleanup_closes_chatgpt_but_keeps_zai_target() {
    assert!(should_close_unknown_target(Provider::ChatGpt));
    assert!(!should_close_unknown_target(Provider::Zai));
}

#[test]
fn uncertain_first_send_releases_the_previous_writer_before_replacement() {
    let source = include_str!("first_send.rs");
    assert!(source.contains(
        "timeout_at(deadline + CLEANUP_BUDGET, self.release_writer()).await;\n                    self.writer = Some((remote, fresh));"
    ));
}

#[test]
fn refused_chatgpt_send_cleans_only_an_armed_draft_without_leaking_its_tab() {
    assert!(should_clear_home_draft(Provider::ChatGpt, true));
    assert!(!should_clear_home_draft(Provider::ChatGpt, false));
    assert!(!should_clear_home_draft(Provider::Zai, true));
}

#[test]
fn draft_cleanup_reserves_close_time_within_one_deadline() {
    let now = Instant::now();
    let cleanup = now + Duration::from_secs(5);
    assert_eq!(
        draft_cleanup_deadlines(now, cleanup),
        Some((cleanup - DRAFT_CLOSE_RESERVE, cleanup))
    );
    assert_eq!(
        draft_cleanup_deadlines(cleanup - DRAFT_CLOSE_RESERVE, cleanup),
        None
    );
    assert_eq!(draft_cleanup_deadlines(cleanup, cleanup), None);
}

#[test]
fn message_reads_follow_the_bound_writer_route() {
    assert!(writer_owns_route(Some("chat"), "chat"));
    assert!(!writer_owns_route(Some("other"), "chat"));
    assert!(!writer_owns_route(None, "chat"));
}
