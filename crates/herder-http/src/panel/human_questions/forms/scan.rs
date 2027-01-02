//! A cheap OpenCode inventory refresh and incremental reads of question forms.
use futures_util::{stream, StreamExt};
use herder::{
    adapters::opencode::read::OpenCodeSessionReader,
    application::owner_notices::look::{self, Look, Memory},
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const RECENT_SECONDS: i64 = 14 * 86400;

trait Forms: Sync {
    fn running(&self) -> impl Future<Output = Option<BTreeSet<String>>> + Send;
    fn recent(
        &self,
        cursor: Option<&str>,
    ) -> impl Future<Output = Option<(Vec<Listed>, Option<String>)>> + Send;
    fn forms(&self, directory: &str) -> impl Future<Output = Option<Vec<Value>>> + Send;
}

struct Listed {
    id: String,
    directory: String,
    title: String,
    updated: f64,
}

impl Forms for OpenCodeSessionReader {
    async fn running(&self) -> Option<BTreeSet<String>> {
        self.active_ids().await.ok()
    }
    async fn recent(&self, cursor: Option<&str>) -> Option<(Vec<Listed>, Option<String>)> {
        let page = self
            .list_recent_sessions("owner-questions", cursor, 100)
            .await
            .ok()?;
        let listed = page.sessions.into_iter().map(|s| Listed {
            id: s.address.native_session_id,
            directory: s.directory,
            title: s.title.unwrap_or_default(),
            updated: s.time.updated,
        });
        Some((listed.collect(), page.next))
    }
    async fn forms(&self, directory: &str) -> Option<Vec<Value>> {
        tokio::time::timeout(Duration::from_secs(3), self.owner_forms(directory))
            .await
            .ok()
            .flatten()
    }
}

// Use all active session IDs and revisions. The newest update alone would
// hide an older active session leaving or moving to a different directory.
type Revisions = BTreeMap<String, u64>;
type Folders = BTreeMap<String, BTreeMap<String, String>>;

#[derive(Default)]
pub(in crate::panel) struct Cache {
    index: BTreeMap<String, Listed>,
    missing: BTreeSet<String>,
    memory: Memory<Revisions>,
    forms: BTreeMap<String, Vec<Value>>,
}

impl Cache {
    /// Authoritative reply used the live source. Don't project a prior form
    /// on the next look, but keep the metadata index.
    pub(in crate::panel) fn forget_forms(&mut self) {
        self.memory.seen.clear();
        self.forms.clear();
    }
}

pub(super) fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn by_folder(index: &BTreeMap<String, Listed>) -> (Folders, BTreeMap<String, Revisions>) {
    let mut folders = Folders::new();
    let mut revisions = BTreeMap::<String, Revisions>::new();
    for row in index.values() {
        folders
            .entry(row.directory.clone())
            .or_default()
            .insert(row.id.clone(), row.title.clone());
        revisions
            .entry(row.directory.clone())
            .or_default()
            .insert(row.id.clone(), row.updated.to_bits());
    }
    (folders, revisions)
}

async fn inventory(
    reader: &impl Forms,
    cache: &Cache,
    now: i64,
) -> Option<(BTreeMap<String, Listed>, BTreeSet<String>)> {
    let active = reader.running().await?;
    if active.is_empty() {
        return Some((BTreeMap::new(), BTreeSet::new()));
    }
    let full = look::full_due(cache.memory.last_full, now);
    // Always check the head for recent edits. Between full looks paginate
    // further only to locate active sessions that have no cached metadata.
    let mut wanted: BTreeSet<_> = active
        .iter()
        .filter(|id| full || !(cache.index.contains_key(*id) || cache.missing.contains(*id)))
        .cloned()
        .collect();
    let cutoff = (now - RECENT_SECONDS) as f64 * 1000.;
    let mut cursor = None::<String>;
    let mut seen = BTreeSet::new();
    let mut index = BTreeMap::new();
    loop {
        let (page, next) = reader.recent(cursor.as_deref()).await?;
        let old = !page.is_empty() && page.iter().all(|s| s.updated < cutoff);
        for row in page.into_iter().filter(|s| active.contains(&s.id)) {
            wanted.remove(&row.id);
            index.entry(row.id.clone()).or_insert(row);
        }
        let Some(next) = next.filter(|_| !old && !wanted.is_empty()) else {
            break;
        };
        if !seen.insert(next.clone()) {
            return None;
        }
        cursor = Some(next);
    }
    if !full {
        for id in &active {
            if let Some(row) = cache.index.get(id) {
                index.entry(id.clone()).or_insert_with(|| Listed {
                    id: row.id.clone(),
                    directory: row.directory.clone(),
                    title: row.title.clone(),
                    updated: row.updated,
                });
            }
        }
    }
    let missing = active
        .into_iter()
        .filter(|id| !index.contains_key(id))
        .collect();
    Some((index, missing))
}

/// Project the forms of currently active sessions only, under their current
/// titles. Unavailable folders are omitted, not reported as closed.
fn open(folders: &Folders, forms: &BTreeMap<String, Vec<Value>>) -> Vec<(Value, String)> {
    let mut rows = Vec::new();
    for (folder, sessions) in folders {
        for form in forms
            .get(folder)
            .into_iter()
            .flatten()
            .filter(|f| f["metadata"]["kind"] == "question")
        {
            if let Some(title) = form["sessionID"].as_str().and_then(|id| sessions.get(id)) {
                let title = if title.is_empty() {
                    form["title"].as_str().unwrap_or("OpenCode")
                } else {
                    title
                };
                rows.push((form.clone(), title.to_owned()));
            }
        }
    }
    rows
}

/// At most one successful read per unchanged folder until the full look.
async fn scan(reader: &impl Forms, cache: &mut Cache, now: i64) -> (Vec<(Value, String)>, bool) {
    let Some((index, missing)) = inventory(reader, cache, now).await else {
        return (vec![], true);
    };
    let (folders, mut revisions) = by_folder(&index);
    let look = look::plan(&revisions, &cache.memory, now);
    let dirs: Vec<_> = match &look {
        Look::Full => folders.keys().cloned().collect(),
        Look::Folders(moved) => moved.clone(),
    };
    let reads = stream::iter(dirs)
        .map(|dir| async move {
            let forms = reader.forms(&dir).await;
            (dir, forms)
        })
        .buffer_unordered(8)
        .collect::<Vec<_>>()
        .await;
    cache.forms.retain(|dir, _| folders.contains_key(dir));
    let mut failed = false;
    for (dir, forms) in reads {
        match forms {
            Some(forms) => {
                cache.forms.insert(dir, forms);
            }
            None => {
                // Retry a failed folder on the next look, even with no new edit.
                cache.forms.remove(&dir);
                revisions.remove(&dir);
                failed = true;
            }
        }
    }
    cache.memory = look::remember(&cache.memory, &look, &revisions, now);
    cache.index = index;
    cache.missing = missing;
    (open(&folders, &cache.forms), failed)
}

pub(super) async fn read(
    reader: &OpenCodeSessionReader,
    cache: &mut Cache,
    now: i64,
) -> (Vec<(Value, String)>, bool) {
    scan(reader, cache, now).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Mutex;

    #[test]
    fn revisions_include_every_active_session_and_open_excludes_inactive_forms() {
        let row = |id: &str, updated: f64, title: &str| Listed {
            id: id.into(),
            updated,
            directory: "/one".into(),
            title: title.into(),
        };
        let mut index = BTreeMap::from([
            ("a".into(), row("a", 9., "A")),
            ("b".into(), row("b", 1., "")),
        ]);
        let (folders, revisions) = by_folder(&index);
        let form = |session: &str| json!({"sessionID":session,"title":"Question","metadata":{"kind":"question"}});
        let forms = BTreeMap::from([(
            "/one".into(),
            vec![form("a"), form("b"), form("not-running")],
        )]);
        assert_eq!(
            open(&folders, &forms),
            [
                (form("a"), "A".to_owned()),
                (form("b"), "Question".to_owned())
            ]
        );
        index.get_mut("b").unwrap().updated = 2.;
        assert_ne!(
            by_folder(&index).1,
            revisions,
            "an older session moved, not the newest"
        );
    }

    struct Busy {
        updated: i64,
        form_version: u32,
        fail: bool,
        rows: Mutex<Vec<String>>,
    }

    impl Forms for Busy {
        async fn running(&self) -> Option<BTreeSet<String>> {
            Some(["ses_5".to_owned(), "ses_105".to_owned()].into())
        }
        async fn recent(&self, cursor: Option<&str>) -> Option<(Vec<Listed>, Option<String>)> {
            let page: usize = cursor.map_or(0, |c| c.parse().unwrap());
            self.rows.lock().unwrap().push(format!("page {page}"));
            let listed = (page * 100..page * 100 + 100)
                .map(|i| Listed {
                    id: format!("ses_{i}"),
                    directory: format!("/d{i}"),
                    title: "T".into(),
                    updated: (self.updated - if i == 5 { 0 } else { 1 }) as f64,
                })
                .collect();
            Some((listed, Some((page + 1).to_string())))
        }
        async fn forms(&self, directory: &str) -> Option<Vec<Value>> {
            self.rows.lock().unwrap().push(directory.to_owned());
            (!(self.fail && directory == "/d5")).then(|| vec![json!({
                "sessionID":format!("ses_{}", directory.trim_start_matches("/d")),"metadata":{"kind":"question"},
                "version":self.form_version
            })])
        }
    }

    #[tokio::test]
    async fn periodic_full_observes_changed_form_with_unchanged_session_timestamp() {
        let mut reader = Busy {
            updated: 1_000_000,
            form_version: 1,
            fail: false,
            rows: Mutex::default(),
        };
        let mut cache = Cache::default();
        let (forms, failed) = scan(&reader, &mut cache, 1000).await;
        assert!(!failed);
        assert!(forms.iter().all(|(f, _)| f["version"] == 1));
        assert_eq!(forms.len(), 2);

        reader.form_version = 2;
        reader.rows.get_mut().unwrap().clear();
        let (forms, failed) = scan(&reader, &mut cache, 1020).await;
        assert!(!failed);
        assert_eq!(forms.len(), 2);
        assert!(forms.iter().all(|(f, _)| f["version"] == 1));
        assert_eq!(&*reader.rows.get_mut().unwrap(), &["page 0"]);

        let (forms, failed) = scan(&reader, &mut cache, 1000 + look::FULL_EVERY_SECONDS).await;
        assert!(!failed);
        assert_eq!(forms.len(), 2);
        assert!(forms.iter().all(|(f, _)| f["version"] == 2));
    }

    #[tokio::test]
    async fn idle_scan_changed_folder_retry_and_periodic_full() {
        let mut reader = Busy {
            updated: 1_000_000,
            form_version: 1,
            fail: false,
            rows: Mutex::default(),
        };
        let mut cache = Cache::default();
        for (now, update, fail, requests, count) in [
            (1000, 0, false, &["/d105", "/d5", "page 0", "page 1"][..], 2),
            (1020, 0, false, &["page 0"], 2),
            (1040, 10, true, &["/d5", "page 0"], 1),
            (1060, 0, false, &["/d5", "page 0"], 2),
            (1300, 0, false, &["/d105", "/d5", "page 0", "page 1"], 2),
        ] {
            reader.updated += update;
            reader.fail = fail;
            let (forms, failed) = scan(&reader, &mut cache, now).await;
            assert_eq!((forms.len(), failed), (count, fail));
            let mut actual = std::mem::take(reader.rows.get_mut().unwrap());
            actual.sort();
            assert_eq!(
                actual
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .as_slice(),
                requests
            );
        }
    }
}
