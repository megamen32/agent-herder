use super::*;
use crate::panel::Source;
use futures_util::{StreamExt, stream};
use herder::adapters::opencode::read::OpenCodeSessionReader;
use herder::application::owner_notices::look::{self, Look};
use std::future::Future;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn field(f: &Value) -> Option<Value> {
    let id = f["key"].as_str().filter(|s| field_id(s))?;
    let multi = match f["type"].as_str()? {
        "string" => false,
        "multiselect" | "array" | "string[]" | "multi" => true,
        _ => return None,
    };
    let mut seen = BTreeSet::new();
    let options=f["options"].as_array().into_iter().flatten().map(|o|{
        let label=o["label"].as_str()?;
        if !bounded(label,4096)||!seen.insert(label){return None;}
        Some(json!({"label":label,"description":o["description"].as_str(),"_value":o["value"].as_str()?}))
    }).collect::<Option<Vec<_>>>()?;
    let custom = f["custom"] == true || options.is_empty();
    let title = f["title"].as_str().filter(|v| !v.is_empty()).unwrap_or(id);
    Some(
        json!({"id":id,"question":title,"description":f["description"].as_str(),"options":options,"multi":multi,"allow_free_text":custom,"required":f["required"]!=false,"when":f["when"]}),
    )
}

fn card(source: &Source, form: &Value, title: &str) -> Option<Value> {
    let session = form["sessionID"].as_str()?;
    let native = form["id"].as_str()?.strip_prefix("frm_")?;
    if native.is_empty() {
        return None;
    }
    let mut fields = form["fields"]
        .as_array()?
        .iter()
        .filter(|f| f["hidden"] != true)
        .map(field)
        .collect::<Option<Vec<_>>>()?;
    if fields.is_empty()
        || fields
            .iter()
            .filter_map(|f| f["id"].as_str())
            .collect::<BTreeSet<_>>()
            .len()
            != fields.len()
    {
        return None;
    }
    // Clients answer with display labels, including for conditional fields.
    for f in &mut fields {
        for condition in f["when"].as_array_mut().into_iter().flatten() {
            let parent = form["fields"]
                .as_array()?
                .iter()
                .find(|p| p["key"] == condition["key"])?;
            if let Some(option) = parent["options"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|o| o["value"] == condition["value"])
            {
                condition["value"] = option["label"].clone();
            }
        }
    }
    let key = digest(json!([session, form["id"]]));
    let scope = digest(json!([source.host, source.instance]));
    Some(
        json!({"id":format!("opencode:{scope}:{key}"),"source":"opencode","status":"pending","kind":"user","read_only":false,
        "session":{"hostId":source.host,"harness":source.harness,"nativeSessionId":session},"title":title,"fields":fields,
        "_instance":source.instance,"_form":form["id"],"_key":key}),
    )
}

/// What a scan asks OpenCode. A trait, so the test can count the requests.
trait Forms: Sync {
    fn running(&self) -> impl Future<Output = Option<BTreeSet<String>>> + Send;
    fn recent(&self, cursor: Option<&str>) -> impl Future<Output = Option<(Vec<Listed>, Option<String>)>> + Send;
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
        let page = self.list_recent_sessions("owner-questions", cursor, 100).await.ok()?;
        let listed = page.sessions.into_iter().map(|s| Listed {
            id: s.address.native_session_id,
            directory: s.directory,
            title: s.title.unwrap_or_default(),
            updated: s.time.updated as f64,
        });
        Some((listed.collect(), page.next))
    }
    async fn forms(&self, directory: &str) -> Option<Vec<Value>> {
        tokio::time::timeout(Duration::from_secs(3), self.owner_forms(directory)).await.ok().flatten()
    }
}

/// A folder changes if any active session is new, leaves, or gets an update.
type Folder = BTreeMap<String, (i64, String)>;

#[derive(Default)]
pub(in crate::panel) struct Cache {
    memory: look::Memory<Folder>,
    forms: BTreeMap<String, Vec<Value>>,
}

/// The open question forms, each with its session's title. Failed folders are
/// reread at the next look; they are not reported as freshly observed.
async fn open_forms(reader: &impl Forms, cache: &mut Cache, now: i64) -> (Vec<(Value, String)>, bool) {
    let cutoff = now.saturating_sub(14 * 86400) as f64 * 1000.;
    let mut folders = BTreeMap::<String, Folder>::new();
    // A form waits inside a running turn, so only running sessions can hold one. Asking
    // every folder of two weeks (hundreds) never fitted into the source's time limit.
    let Some(mut wanted) = reader.running().await else {
        return (vec![], true);
    };
    let mut cursor = None;
    let mut seen = BTreeSet::new();
    let mut failed = false;
    while !wanted.is_empty() {
        let Some((page, next)) = reader.recent(cursor.as_deref()).await else {
            failed = true;
            break;
        };
        let old = !page.is_empty() && page.iter().all(|s| s.updated < cutoff);
        for s in page {
            if wanted.remove(&s.id) {
                folders.entry(s.directory).or_default().insert(s.id, (s.updated as i64, s.title));
            }
        }
        let Some(next) = next else { break };
        if old {
            break;
        }
        if !seen.insert(next.clone()) {
            failed = true;
            break;
        }
        cursor = Some(next);
    }
    if failed {
        return (vec![], true);
    }
    let look = look::plan(&folders, &cache.memory, now);
    let planned = match &look {
        Look::Full => folders.keys().cloned().collect(),
        Look::Folders(folders) => folders.clone(),
    };
    cache.forms.retain(|dir, _| folders.contains_key(dir));
    let mut reads = stream::iter(planned)
        .map(|dir| async move {
            let forms = reader.forms(&dir).await;
            (dir, forms)
        })
        .buffer_unordered(8);
    while let Some((dir, forms)) = reads.next().await {
        if let Some(forms) = forms {
            cache.forms.insert(dir, forms);
        } else {
            failed = true;
            cache.forms.remove(&dir);
        }
    }
    let mut rows = vec![];
    for (dir, sessions) in &folders {
        for form in cache.forms.get(dir).into_iter().flatten().filter(|f| f["metadata"]["kind"] == "question") {
            let Some((_, title)) = form["sessionID"].as_str().and_then(|id| sessions.get(id)) else {
                continue;
            };
            let title = if title.is_empty() { form["title"].as_str().unwrap_or("OpenCode").to_owned() } else { title.clone() };
            rows.push((form.clone(), title));
        }
    }
    folders.retain(|dir, _| cache.forms.contains_key(dir));
    cache.memory = look::remember(&cache.memory, &look, &folders, now);
    (rows, failed)
}

async fn scan(source: &Source) -> (Vec<Value>, bool) {
    let Some(reader) = source.server.panel_forms() else {
        return (vec![], false);
    };
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
    let mut cache = source.form_cache.lock().await;
    let (forms, mut failed) = open_forms(reader, &mut cache, now).await;
    let mut rows = vec![];
    for (form, title) in forms {
        match card(source, &form, &title) {
            Some(row) => rows.push(row),
            None => failed = true,
        }
    }
    (rows, failed)
}

#[cfg(test)]
mod scan_tests {
    use super::*;
    use std::sync::Mutex;

    /// 3000 recent sessions in 300 folders, one of them running with an open form.
    #[derive(Default)]
    struct Busy {
        asked: Mutex<Vec<String>>,
        pages: Mutex<usize>,
        statuses: Mutex<usize>,
        updated: std::sync::atomic::AtomicI64,
    }

    impl Forms for Busy {
        async fn running(&self) -> Option<BTreeSet<String>> {
            *self.statuses.lock().unwrap() += 1;
            Some(["ses_105".to_owned()].into())
        }
        async fn recent(&self, cursor: Option<&str>) -> Option<(Vec<Listed>, Option<String>)> {
            *self.pages.lock().unwrap() += 1;
            let page: usize = cursor.map_or(0, |c| c.parse().unwrap());
            let now = self.updated.load(std::sync::atomic::Ordering::Relaxed) as f64;
            let listed = (page * 100..page * 100 + 100)
                .map(|i| Listed { id: format!("ses_{i}"), directory: format!("/d{}", i % 300), title: "T".into(), updated: now })
                .collect();
            Some((listed, (page < 29).then(|| (page + 1).to_string())))
        }
        async fn forms(&self, directory: &str) -> Option<Vec<Value>> {
            self.asked.lock().unwrap().push(directory.to_owned());
            Some(if directory == "/d105" {
                vec![json!({"sessionID":"ses_105","metadata":{"kind":"question"}})]
            } else {
                vec![]
            })
        }
    }

    #[tokio::test]
    async fn only_folders_of_running_sessions_are_asked() {
        let reader = Busy::default();
        let mut cache = Cache::default();
        let (forms, failed) = open_forms(&reader, &mut cache, 1000).await;
        assert_eq!((forms.len(), failed), (1, false));
        assert_eq!(*reader.asked.lock().unwrap(), ["/d105"]);
        assert_eq!(*reader.pages.lock().unwrap(), 2, "stops once every running session is found");
    }

    #[tokio::test]
    async fn an_idle_minute_reuses_unchanged_folder_forms() {
        let reader = Busy::default();
        let mut cache = Cache::default();
        assert_eq!(open_forms(&reader, &mut cache, 1000).await.0.len(), 1);
        reader.asked.lock().unwrap().clear();
        *reader.pages.lock().unwrap() = 0;
        *reader.statuses.lock().unwrap() = 0;
        for now in [1020, 1040, 1060] {
            let (forms, failed) = open_forms(&reader, &mut cache, now).await;
            assert_eq!((forms.len(), failed), (1, false));
        }
        let pages = *reader.pages.lock().unwrap();
        let forms = reader.asked.lock().unwrap().len();
        let running_status_reads = *reader.statuses.lock().unwrap();
        assert_eq!(running_status_reads + pages + 3, 12, "before: a form read on each look");
        assert_eq!(running_status_reads + pages + forms, 9, "after: only status and listing");
        reader.updated.store(1, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(open_forms(&reader, &mut cache, 1080).await.0.len(), 1);
        assert_eq!(*reader.asked.lock().unwrap(), ["/d105"], "movement triggers a read");
        assert_eq!(open_forms(&reader, &mut cache, 1300).await.0.len(), 1);
        assert_eq!(*reader.asked.lock().unwrap(), ["/d105", "/d105"], "full refresh still runs");
    }
}

pub(super) async fn list(sources: &[Source]) -> Vec<(String, Vec<Value>, bool)> {
    futures_util::future::join_all(
        sources
            .iter()
            .filter(|s| s.server.panel_forms().is_some())
            .map(|s| async move {
                let (rows, failed) = tokio::time::timeout(Duration::from_secs(super::SOURCE_SECONDS), scan(s))
                    .await
                    .unwrap_or((vec![], true));
                (format!("opencode:{}:{}", s.host, s.instance), rows, failed)
            }),
    )
    .await
}

#[test]
fn projection() {
    for (kind, multi) in [("string", false), ("multiselect", true)] {
        let f=field(&json!({"key":"q0","type":kind,"options":[{"label":"Yes","value":"y","description":"Continue"}]})).unwrap();
        assert_eq!(f["multi"], multi);
        assert_eq!(f["options"][0]["description"], "Continue");
        assert_eq!(f["options"][0]["_value"], "y");
    }
}
