use super::*;

const MAX_AGE_MS: i64 = 7 * 24 * 60 * 60 * 1000;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
struct HomeText {
    text: String,
    at: i64,
}

fn remember(mut entries: Vec<HomeText>, text: String, now: i64) -> Vec<HomeText> {
    entries.retain(|entry| entry.text != text && entry.at >= now.saturating_sub(MAX_AGE_MS));
    entries.insert(0, HomeText { text, at: now });
    let mut seen = std::collections::HashSet::new();
    entries.retain(|entry| seen.insert(entry.text.clone()));
    entries.truncate(16);
    entries
}

fn read_texts(dir: &Path) -> io::Result<Vec<HomeText>> {
    serde_json::from_slice(&fs::read(dir.join("home-texts.json"))?).map_err(io::Error::other)
}

fn write_texts(dir: &Path, guard: &File, entries: &[HomeText]) -> io::Result<()> {
    let bytes = serde_json::to_vec(entries).map_err(io::Error::other)?;
    let temp = dir.join(format!(".{}.tmp", new_uuid()?));
    let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&temp)?;
    let result = (|| {
        file.write_all(&bytes)?;
        file.sync_all()?;
        fs::rename(&temp, dir.join("home-texts.json"))?;
        guard.sync_all()
    })();
    if result.is_err() { let _ = fs::remove_file(&temp); }
    result
}

pub(super) fn save_transition(
    dir: &Path, guard: &File, provider: Provider, record: Record, change: Transition<'_>,
) -> io::Result<()> {
    let text = match &change { Transition::ArmChatGpt(_, attempt) => Some(attempt.text.clone()), _ => None };
    let next = record.transition(provider, change)?;
    if let Some(text) = text {
        let entries = remember(read_texts(dir).unwrap_or_default(), text, Utc::now().timestamp_millis());
        let _ = write_texts(dir, guard, &entries);
    }
    save(dir, guard, &next)
}

fn cutoff(now: i64, remaining: u128) -> Option<i64> {
    let budget = i64::try_from(remaining).ok()?.checked_sub(1000)?;
    if budget <= 0 { return None; }
    now.checked_add(budget)
}

impl DraftStore {
    pub(in crate::adapters::browser) fn home_texts(&self) -> Vec<String> {
        let Ok((_, dir, guard)) = self.directory(false) else { return vec![]; };
        if guard.lock_shared().is_err() { return vec![]; }
        read_texts(&dir).unwrap_or_default().into_iter().map(|entry| entry.text).collect()
    }

    pub(in crate::adapters::browser) fn baseline_proof(&self, deadline: tokio::time::Instant) -> Option<(Vec<String>, i64)> {
        let now = Utc::now().timestamp_millis();
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        Some((self.home_texts(), cutoff(now, remaining.as_millis())?))
    }

    pub(in crate::adapters::browser) fn home_lease(&self) -> io::Result<File> {
        let (_, dir, _) = self.directory(false)?;
        let lease = owned_directory(&dir.join(".home-send"), true, 0o077)?;
        lease.try_lock().map_err(io::Error::from)?;
        Ok(lease)
    }
}

#[test]
fn cutoff_reserves_time_before_timeout() {
    for (ms, expected) in [(0, None), (1000, None), (1001, Some(11)), (u128::MAX, None)] {
        assert_eq!(cutoff(10, ms), expected);
    }
}

#[test]
fn remember_prunes_and_keeps_newest_first() {
    let now = MAX_AGE_MS + 100;
    for (entries, text, expected) in [
        (vec![HomeText { text: "a".into(), at: now }, HomeText { text: "b".into(), at: now }], "b", vec!["b", "a"]),
        (vec![HomeText { text: "old".into(), at: 99 }, HomeText { text: "edge".into(), at: 100 }], "new", vec!["new", "edge"]),
    ] {
        assert_eq!(remember(entries, text.into(), now).into_iter().map(|e| e.text).collect::<Vec<_>>(), expected);
    }
    let entries = (0..20).map(|i| HomeText { text: i.to_string(), at: now }).collect();
    let result = remember(entries, "new".into(), now);
    assert_eq!(result.len(), 16);
    assert_eq!(result[0].text, "new");
    assert_eq!(result[15].text, "14");
}

#[test]
fn unresolved_attempt_does_not_block_remembered_texts() {
    let root = env::temp_dir().join(new_uuid().unwrap());
    let mut store = DraftStore::new(&root, "chatgpt", &"a".repeat(64), "endpoint", "node", "instance", "one");
    store.root = root.clone();
    let id = store.create("home").unwrap().id;
    store.begin(&id).unwrap();
    store.arm_chatgpt(&id, "input", "prior", "ticket", "tab", vec![]).unwrap();
    store.uncertain(&id).unwrap();
    assert_eq!(store.home_texts(), vec!["prior"]);
    assert_eq!(store.baseline_proof(tokio::time::Instant::now() + std::time::Duration::from_secs(10)).unwrap().0, vec!["prior"]);
    let next = store.create("reset").unwrap().id;
    store.begin(&next).unwrap();
    store.arm_chatgpt(&next, "input", "reset text", "ticket", "tab", vec![]).unwrap();
    store.reset(&next).unwrap();
    assert_eq!(store.home_texts(), vec!["reset text", "prior"]);
    let dir = store.directory(false).unwrap().1;
    assert_eq!(fs::metadata(dir.join("home-texts.json")).unwrap().mode() & 0o777, 0o600);
    fs::remove_dir_all(root).unwrap();
}
