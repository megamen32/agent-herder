use super::drafts::owned_directory;
use std::{collections::BTreeMap, fs::{File, OpenOptions}, io::{self, Read, Write}, os::unix::fs::{MetadataExt, OpenOptionsExt}, path::{Path, PathBuf}};

pub(super) struct TabMemory {
    dir: PathBuf,
    binding: String,
}

/// How many notes of closed tabs are kept while the records are full. Such a note only saves a send one look for the chat;
/// kept for ever they filled the records and pushed out those of open tabs (live 30.12).
const NOTES: usize = 128;

/// Pure: what full records forget first; among equals the smallest value, which is the oldest tab or time.
fn forget_order(route: &str, notes: usize) -> u8 {
    match route.split([':', '/']).next().unwrap_or_default() {
        "evicted" if notes > NOTES => 0,
        "readtab" => 1,
        "idle" => 2,
        "draft" => 4,
        "evicted" => 5,
        _ => 3,
    }
}

fn update_entries(mut entries: BTreeMap<String, u64>, route: &str, tab: u64) -> BTreeMap<String, u64> {
    if let Some((prefix, answer)) = route.rsplit_once(':').filter(|(p, _)| p.starts_with("idle:")) {
        entries.retain(|key, _| !key.starts_with(&format!("{prefix}:")));
        if answer.is_empty() { return entries; }
    }
    entries.insert(route.to_owned(), tab);
    while entries.len() > 512 {
        let notes = entries.keys().filter(|key| key.starts_with("evicted:")).count();
        let victim = entries.iter().filter(|(key, _)| key.as_str() != route && key.as_str() != "anchor")
            .min_by_key(|(key, value)| (forget_order(key, notes), **value)).map(|(key, _)| key.clone());
        if let Some(victim) = victim { entries.remove(&victim); } else { break; }
    }
    entries
}

/// Pure: a record names `tab` unless it only notes that the tab was evicted (closed).
fn holds_in(entries: &BTreeMap<String, u64>, tab: u64) -> bool {
    entries.iter().any(|(route, id)| *id == tab && !route.starts_with("evicted:"))
}

impl TabMemory {
    pub(super) fn new(home: &Path, account: &str, binding: String) -> Self {
        Self { dir: home.join(".local/state/agent-herder/browser-chat-drafts/chatgpt").join(account), binding }
    }

    fn directory(&self, create: bool) -> io::Result<File> {
        owned_directory(&self.dir, create, 0o077)
    }

    fn read(&self) -> io::Result<BTreeMap<String, u64>> {
        let file = match OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(self.dir.join(format!("tabs-{}.json", self.binding))) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
            Err(error) => return Err(error),
        };
        let meta = file.metadata()?;
        if !meta.is_file() || meta.nlink() != 1 || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 || meta.len() > 65536 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "untrusted tab memory"));
        }
        let mut bytes = Vec::new();
        file.take(65537).read_to_end(&mut bytes)?;
        serde_json::from_slice(&bytes).map_err(io::Error::other)
    }

    pub(super) fn snapshot(&self) -> io::Result<BTreeMap<String, u64>> {
        let guard = match self.directory(false) {
            Ok(guard) => guard,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
            Err(error) => return Err(error),
        };
        guard.lock_shared()?;
        self.read()
    }

    /// Whether herder's own record names this tab (an anchor, a draft's working tab, a read tab, a conversation tab).
    /// A tab found by id and not named here is not known to be ours.
    pub(super) fn holds(&self, tab: u64) -> bool {
        self.snapshot().map(|entries| holds_in(&entries, tab)).unwrap_or(false)
    }

    pub(super) fn remembered_tab(&self, route: &str) -> io::Result<Option<u64>> {
        Ok(self.snapshot()?.get(route).copied())
    }

    pub(super) fn remember_tab(&self, route: &str, tab: u64) -> io::Result<()> {
        self.update(route, Some(tab))
    }

    pub(super) fn forget_tab(&self, route: &str) -> io::Result<()> {
        self.update(route, None)
    }

    fn update(&self, route: &str, tab: Option<u64>) -> io::Result<()> {
        let guard = self.directory(true)?;
        guard.lock()?;
        let mut entries = self.read()?;
        match tab {
            Some(id) => entries = update_entries(entries, route, id),
            None => { entries.remove(route); }
        }
        let bytes = serde_json::to_vec(&entries).map_err(io::Error::other)?;
        if bytes.len() > 65536 { return Err(io::Error::other("tab memory too large")); }
        let mut temp = tempfile::NamedTempFile::new_in(&self.dir)?;
        temp.write_all(&bytes)?;
        temp.as_file().sync_all()?;
        temp.persist(self.dir.join(format!("tabs-{}.json", self.binding))).map_err(io::Error::other)?;
        guard.sync_all()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_tab_is_ours_when_a_record_names_it_and_does_not_only_say_it_was_closed() {
        let entries: std::collections::BTreeMap<String, u64> = [("anchor", 1), ("draft:a", 2), ("readtab:3", 3), ("evicted:chat", 4), ("idle:c:x", 5)]
            .into_iter().map(|(route, tab)| (route.to_owned(), tab)).collect();
        for (tab, ours) in [(1, true), (2, true), (3, true), (4, false), (5, true), (6, false)] {
            assert_eq!(super::holds_in(&entries, tab), ours, "tab {tab}");
        }
    }

    #[test]
    fn routing_churn_preserves_pending_evictions() {
        let mut map=super::update_entries(Default::default(),"evicted:chat",7);
        for i in 0..520 { map=super::update_entries(map,&format!("route:{i}"),i); }
        assert_eq!(map.get("evicted:chat"),Some(&7));
    }
    /// chatgpt-pro100-srv, 30.12: 882 notes of closed tabs filled the records, so every new record pushed all others out,
    /// and herder no longer knew the blank tabs and drafts of its own.
    #[test]
    fn notes_of_closed_tabs_never_push_out_the_records_of_open_ones() {
        let full = (0..882).map(|i| (format!("evicted:{i:040}"), i)).chain([("anchor".to_owned(), 900)]).collect();
        let map = super::update_entries(full, "draft:a", 901);
        let map = super::update_entries(map, "readtab:902", 902);
        let map = super::update_entries(map, "evicted:last", 903);
        for (route, tab) in [("anchor", 900), ("draft:a", 901), ("readtab:902", 902), ("evicted:last", 903)] {
            assert_eq!(map.get(route), Some(&tab), "{route}");
        }
        assert!(map.len() <= 512);
        assert!(map.contains_key(&format!("evicted:{:040}", 881)) && !map.contains_key(&format!("evicted:{:040}", 0)), "the oldest notes go first");
    }

    #[test]
    fn records_of_tabs_only_read_go_before_drafts_and_chats() {
        let mut map: BTreeMap<String, u64> = [("draft:a".to_owned(), 1), ("conversation/a".to_owned(), 2)].into();
        for id in 10..600 { map = super::update_entries(map, &format!("readtab:{id}"), id); }
        assert_eq!((map.get("draft:a"), map.get("conversation/a")), (Some(&1), Some(&2)));
        assert!(map.contains_key("readtab:599") && !map.contains_key("readtab:10"), "the oldest read tab goes first");
    }
    #[test]
    fn completed_turn_replaces_previous_answer_and_send_revokes_eligibility() {
        let map = super::update_entries(Default::default(), "idle:chat:answer1", 10);
        let map = super::update_entries(map, "idle:chat:answer2", 30);
        assert!(!map.contains_key("idle:chat:answer1"));
        let map = super::update_entries(map, "idle:chat:", 0);
        assert!(map.is_empty());
    }
    use super::*;

    #[test]
    fn private_binding_memory_survives_reopen_and_keeps_routes_separate() {
        let home = tempfile::tempdir().unwrap();
        let store = TabMemory::new(home.path(), &"a".repeat(64), "binding".into());
        assert_eq!(store.remembered_tab("anchor").unwrap(), None);
        store.remember_tab("anchor", 9).unwrap();
        store.remember_tab("conversation/a", 3).unwrap();
        let reopened = TabMemory::new(home.path(), &"a".repeat(64), "binding".into());
        assert_eq!(reopened.remembered_tab("anchor").unwrap(), Some(9));
        assert_eq!(reopened.remembered_tab("conversation/a").unwrap(), Some(3));
        let other = TabMemory::new(home.path(), &"a".repeat(64), "other".into());
        assert_eq!(other.remembered_tab("anchor").unwrap(), None);
    }

    #[test]
    fn route_memory_evicts_when_capacity_is_reached() {
        let home = tempfile::tempdir().unwrap();
        let store = TabMemory::new(home.path(), &"a".repeat(64), "binding".into());
        let dir = store.directory(true).unwrap();
        let entries: BTreeMap<_, _> = (0..900).map(|i| (format!("conversation/{i:040}"), i)).collect();
        let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(store.dir.join("tabs-binding.json")).unwrap();
        file.write_all(&serde_json::to_vec(&entries).unwrap()).unwrap();
        drop(dir);
        store.remember_tab("conversation/new", 42).unwrap();
        assert_eq!(store.remembered_tab("conversation/new").unwrap(), Some(42));
        assert!(store.read().unwrap().len() <= 512);
        let entries = BTreeMap::from([("anchor".into(), 1), ("conversation/a".into(), 2)]);
        assert_eq!(update_entries(entries, "conversation/a", 3)["conversation/a"], 3);
    }
}
