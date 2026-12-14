use super::*;

const ORDER: &str = "chatGptArmOrder";
const PRIOR: &str = "chatGptPriorUnordered";
const DEFERRED: &str = "chatGptDeferredCleanup";

fn unordered(rows: &[(u64, Record)]) -> serde_json::Value {
    let mut ids: Vec<_> = rows
        .iter()
        .filter(|(n, r)| *n == 0 && r.state == DraftState::Admitted)
        .map(|(_, r)| {
            (
                &r.id,
                r.chatgpt_attempt.as_ref().and_then(|a| a.ticket.as_ref()),
            )
        })
        .collect();
    ids.sort();
    serde_json::json!(ids)
}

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
        next.extra.remove(PRIOR);
    }
    if !arming {
        return save(dir, guard, &next);
    }
    next.extra.remove(DEFERRED);
    let order = attempts(dir, provider).ok().and_then(|rows| {
        next.extra.insert(PRIOR.into(), unordered(&rows));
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
    pub(in crate::adapters::browser) fn defer_cleanup(
        &self,
        key: &str,
        target: &str,
        text: &str,
    ) -> io::Result<()> {
        let (provider, dir, guard) = self.directory(false)?;
        guard.lock()?;
        let mut r = read_record(&dir, provider, key)?;
        let a = r.chatgpt_attempt.as_ref().ok_or_else(conflict)?;
        if r.state != DraftState::Sending
            || a.binding != self.target_binding
            || a.target != target
            || a.text != text
        {
            return Err(conflict());
        }
        r.extra.insert(
            DEFERRED.into(),
            serde_json::json!({"binding":a.binding,"target":target,"text":text}),
        );
        save(&dir, &guard, &r)
    }

    pub(in crate::adapters::browser) fn deferred(&self, key: &str, target: &str) -> Option<String> {
        let (provider, dir, guard) = self.directory(false).ok()?;
        guard.lock_shared().ok()?;
        let r = read_record(&dir, provider, key).ok()?;
        let d = r.extra.get(DEFERRED)?;
        if d["binding"] != self.target_binding
            || d["target"] != target
            || attempts(&dir, provider)
                .ok()?
                .iter()
                .any(|(_, row)| row.state != DraftState::Admitted)
        {
            return None;
        }
        Some(d["text"].as_str()?.to_owned())
    }

    pub(in crate::adapters::browser) fn baseline_proof(
        &self,
        key: &str,
        target: &str,
        deadline: tokio::time::Instant,
    ) -> Option<(String, i64)> {
        let text = self.deferred(key, target).or_else(|| self.home_proof())?;
        let now = Utc::now().timestamp_millis();
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        Some((text, now + remaining.as_millis() as i64 - 1000))
    }

    pub(in crate::adapters::browser) fn home_lease(&self) -> io::Result<File> {
        let (_, dir, _) = self.directory(false)?;
        let lease = owned_directory(&dir.join(".home-send"), true, 0o077)?;
        lease.try_lock().map_err(io::Error::from)?;
        Ok(lease)
    }

    pub(in crate::adapters::browser) fn home_proof(&self) -> Option<String> {
        let (provider, dir, guard) = self.directory(false).ok()?;
        guard.lock_shared().ok()?;
        let rows = attempts(&dir, provider).ok()?;
        history(
            rows,
            provider,
            &self.target_binding,
            self.legacy_target_binding.as_deref(),
        )
    }
}

fn history(
    mut rows: Vec<(u64, Record)>,
    provider: Provider,
    binding: &str,
    legacy: Option<&str>,
) -> Option<String> {
    let prior = unordered(&rows);
    rows.retain(|(_, r)| {
        r.chatgpt_attempt
            .as_ref()
            .is_some_and(|a| a.binding == binding || Some(a.binding.as_str()) == legacy)
    });
    // Only a later full scan proves that these exact receipts predate the new arm.
    let latest = rows
        .iter()
        .filter(|(_, r)| {
            r.chatgpt_attempt
                .as_ref()
                .is_some_and(|a| a.binding == binding)
        })
        .map(|(n, _)| *n)
        .max()?;
    let drafts = rows
        .into_iter()
        .filter(|(n, r)| *n != 0 || r.state != DraftState::Admitted)
        .map(|(n, r)| {
            let known =
                n != latest || r.extra.get(PRIOR) == Some(&prior) || prior == serde_json::json!([]);
            (
                if known { n } else { 0 },
                r.into_draft(provider, binding, legacy),
            )
        })
        .collect();
    confirmed_home_input(drafts, binding)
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
    let make = |id: &str, binding: &str| {
        let mut r = Record::pending(Provider::ChatGpt, "", id.into(), SystemTime::UNIX_EPOCH);
        r.state = DraftState::Admitted;
        r.target_id = Some("tab".into());
        r.target_binding = Some(binding.into());
        r.remote_id = Some("c0010000-0000-4000-8000-000000000001".into());
        r.native_message_id = Some("message".into());
        r.chatgpt_attempt = confirmed.chatgpt_attempt.clone();
        r.chatgpt_attempt.as_mut().unwrap().binding = binding.into();
        r
    };
    for (prior, late, expected) in [
        (true, false, Some("prior")),
        (false, false, None),
        (true, true, None),
    ] {
        let mut rows = vec![(0, make("old", "one"))];
        let mut latest = make("latest", "one");
        if prior {
            latest.extra.insert(PRIOR.into(), unordered(&rows));
        }
        if late {
            rows.push((0, make("late", "one")));
        }
        rows.extend([(2, latest), (3, make("foreign", "two"))]);
        assert_eq!(
            history(rows, Provider::ChatGpt, "one", None).as_deref(),
            expected
        );
    }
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
    let lease = store.home_lease().unwrap();
    assert!(reopen("one").home_lease().is_err());
    drop(lease);
    assert!(reopen("one").home_lease().is_ok());
    store.begin(&id).unwrap();
    store
        .arm_chatgpt(&id, "cancelled", "cancelled", "ticket0", "tab0", vec![])
        .unwrap();
    store.defer_cleanup(&id, "tab0", "cancelled").unwrap();
    store.reset(&id).unwrap();
    assert_eq!(store.deferred(&id, "tab0").as_deref(), Some("cancelled"));
    assert_eq!(store.deferred(&id, "tab1"), None);
    assert_eq!(reopen("two").deferred(&id, "tab0"), None);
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
    let recovery = store.create("recovery").unwrap().id;
    store.begin(&recovery).unwrap();
    store
        .arm_chatgpt(&recovery, "four", "recovered", "ticket4", "tab4", vec![])
        .unwrap();
    store
        .bind(
            &recovery,
            "c0010000-0000-4000-8000-000000000004",
            "message4",
            "tab4",
        )
        .unwrap();
    assert_eq!(store.home_proof().as_deref(), Some("recovered"));
    fs::remove_dir_all(root).unwrap();
}
