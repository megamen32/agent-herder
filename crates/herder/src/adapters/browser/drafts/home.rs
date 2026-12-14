use super::*;

// Creation order is not send order. Any unresolved attempt can be the latest send.
fn confirmed_home_input(drafts: Vec<Draft>, binding: &str) -> Option<String> {
    let mut attempts = drafts.into_iter().filter(|d| d.chatgpt_attempt.is_some());
    let draft = attempts.next()?;
    if attempts.any(|d| d.state != DraftState::Admitted) {
        return None;
    }
    let attempt = draft.chatgpt_attempt?;
    (draft.state == DraftState::Admitted
        && attempt.binding == binding
        && draft.target_id.as_ref() == Some(&attempt.target)
        && draft.first_message.is_some()
        && draft.remote_id.is_some()
        && !attempt.input.trim().is_empty()
        && !attempt.text.trim().is_empty())
    .then_some(attempt.text)
}

impl DraftStore {
    pub(in crate::adapters::browser) fn home_proof(&self) -> Option<String> {
        confirmed_home_input(self.list().ok()?, &self.target_binding)
    }
}

#[test]
fn unresolved_attempt_blocks_older_proof() {
    let confirmed = Draft {
        id: "draft".into(),
        title: String::new(),
        state: DraftState::Admitted,
        remote_id: Some("remote".into()),
        target_id: Some("tab".into()),
        first_message: Some("receipt".into()),
        zai_attempt: None,
        chatgpt_attempt: Some(ChatGptAttempt {
            input: "input".into(),
            text: "prior".into(),
            ticket: None,
            remote: None,
            target: "tab".into(),
            boundary: vec![],
            binding: "profile".into(),
        }),
    };
    let unknown = Draft {
        state: DraftState::Uncertain,
        ..confirmed.clone()
    };
    assert_eq!(
        confirmed_home_input(vec![unknown.clone(), confirmed.clone()], "profile"),
        None
    );
    assert_eq!(
        confirmed_home_input(vec![confirmed.clone(), unknown], "profile"),
        None
    );
    assert_eq!(
        confirmed_home_input(vec![confirmed.clone()], "foreign"),
        None
    );
    assert_eq!(
        confirmed_home_input(vec![confirmed], "profile").as_deref(),
        Some("prior")
    );
}

#[test]
fn home_proof_requires_confirmed_input_in_same_profile_after_restart() {
    let root = env::temp_dir().join(new_uuid().unwrap());
    let reopen = |context: &str| {
        let mut store = DraftStore::new(
            &root,
            "chatgpt",
            &"a".repeat(64),
            "endpoint",
            "node",
            "instance",
            context,
        );
        store.root = root.clone();
        store
    };
    let store = reopen("one");
    let id = store.create("home").unwrap().id;
    store.begin(&id).unwrap();
    store
        .arm_chatgpt(&id, "input", "prior\n", "ticket", "tab", vec![])
        .unwrap();
    assert_eq!(reopen("one").home_proof(), None);
    store
        .bind(
            &id,
            "c0010000-0000-4000-8000-000000000001",
            "message",
            "tab",
        )
        .unwrap();
    drop(store);
    assert_eq!(reopen("two").home_proof(), None);
    assert_eq!(reopen("one").home_proof().as_deref(), Some("prior\n"));
    fs::remove_dir_all(root).unwrap();
}
