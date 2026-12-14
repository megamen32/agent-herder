use super::*;

const ORDER: &str = "chatGptArmOrder";

fn attempts(dir: &Path, provider: Provider) -> io::Result<Vec<(u64, Record)>> {
    let mut rows = Vec::new();
    for entry in fs::read_dir(dir)? {
        let name = entry?.file_name();
        let Some(id) = name
            .to_str()
            .and_then(|s| s.strip_suffix(".json"))
            .filter(|s| uuid(s))
        else {
            continue;
        };
        let record = read_record(dir, provider, &format!("draft:{id}"))?;
        if record.chatgpt_attempt.is_some() {
            let order = match record.extra.get(ORDER) {
                Some(n) => n.as_u64().ok_or_else(invalid_record)?,
                None => 0,
            };
            rows.push((order, record));
        }
    }
    Ok(rows)
}

// The account lock serializes arming. An incomplete scan disables cleanup, not sending.
pub(super) fn save_transition(
    dir: &Path,
    guard: &File,
    provider: Provider,
    record: Record,
    change: Transition<'_>,
) -> io::Result<()> {
    let arming = matches!(change, Transition::ArmChatGpt(..));
    let mut next = record.transition(provider, change)?;
    if next.chatgpt_attempt.is_none() {
        next.extra.remove(ORDER);
    }
    if !arming {
        return save(dir, guard, &next);
    }
    let order = attempts(dir, provider).ok().and_then(|rows| {
        rows.into_iter()
            .map(|(n, _)| n)
            .max()
            .unwrap_or(0)
            .checked_add(1)
    });
    next.extra.insert(ORDER.into(), order.unwrap_or(0).into());
    save(dir, guard, &next)
}

fn confirmed_home_input(drafts: Vec<(u64, Draft)>, binding: &str) -> Option<String> {
    let mut latest = None;
    let mut seen = std::collections::BTreeSet::new();
    for (order, draft) in drafts {
        if draft.chatgpt_attempt.is_none() {
            continue;
        }
        if draft.state != DraftState::Admitted || order == 0 || !seen.insert(order) {
            return None;
        }
        if latest.as_ref().is_none_or(|(n, _)| order > *n) {
            latest = Some((order, draft));
        }
    }
    let (_, draft) = latest?;
    let attempt = draft.chatgpt_attempt?;
    (attempt.binding == binding
        && draft.target_id.is_some()
        && !attempt.target.is_empty()
        && draft.first_message.is_some()
        && draft.remote_id.is_some()
        && !attempt.input.trim().is_empty()
        && !attempt.text.trim().is_empty())
    .then_some(attempt.text)
}

impl DraftStore {
    pub(in crate::adapters::browser) fn home_proof(&self) -> Option<String> {
        let (provider, dir, guard) = self.directory(false).ok()?;
        guard.lock_shared().ok()?;
        let drafts = attempts(&dir, provider)
            .ok()?
            .into_iter()
            .map(|(n, r)| {
                (
                    n,
                    r.into_draft(
                        provider,
                        &self.target_binding,
                        self.legacy_target_binding.as_deref(),
                    ),
                )
            })
            .collect();
        confirmed_home_input(drafts, &self.target_binding)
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
        confirmed_home_input(
            vec![(0, unknown.clone()), (1, confirmed.clone())],
            "profile"
        ),
        None
    );
    assert_eq!(
        confirmed_home_input(vec![(1, confirmed.clone()), (2, unknown)], "profile"),
        None
    );
    assert_eq!(
        confirmed_home_input(vec![(1, confirmed.clone())], "foreign"),
        None
    );
    assert_eq!(
        confirmed_home_input(vec![(0, confirmed.clone())], "profile"),
        None
    );
    assert_eq!(
        confirmed_home_input(
            vec![(1, confirmed.clone()), (1, confirmed.clone())],
            "profile"
        ),
        None
    );
    assert_eq!(
        confirmed_home_input(vec![(1, confirmed)], "profile").as_deref(),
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
        .arm_chatgpt(&id, "cancelled", "cancelled", "ticket0", "tab0", vec![])
        .unwrap();
    store.reset(&id).unwrap();
    let (provider, dir, _guard) = store.directory(false).unwrap();
    assert!(
        !read_record(&dir, provider, &id)
            .unwrap()
            .extra
            .contains_key(ORDER)
    );
    let other = store.create("second").unwrap().id;
    store.begin(&other).unwrap();
    store
        .arm_chatgpt(&other, "other", "older", "ticket2", "tab2", vec![])
        .unwrap();
    store
        .bind(
            &other,
            "c0010000-0000-4000-8000-000000000002",
            "message2",
            "tab2",
        )
        .unwrap();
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
    assert_eq!(store.home_proof().as_deref(), Some("prior\n"));
    store.retarget(&id, "tab", "reopened").unwrap();
    drop(store);
    assert_eq!(reopen("two").home_proof(), None);
    assert_eq!(reopen("one").home_proof().as_deref(), Some("prior\n"));
    let store = reopen("one");
    let fresh = store.create("fresh").unwrap().id;
    store.begin(&fresh).unwrap();
    let broken = store
        .directory(false)
        .unwrap()
        .1
        .join(format!("{}.json", new_uuid().unwrap()));
    fs::write(&broken, b"{").unwrap();
    store
        .arm_chatgpt(&fresh, "fresh", "latest", "ticket3", "tab3", vec![])
        .unwrap();
    assert_eq!(store.home_proof(), None);
    fs::remove_file(broken).unwrap();
    store
        .bind(
            &fresh,
            "c0010000-0000-4000-8000-000000000003",
            "message3",
            "tab3",
        )
        .unwrap();
    assert_eq!(store.home_proof(), None);
    fs::remove_dir_all(root).unwrap();
}
