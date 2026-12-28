use super::*;
use crate::adapters::codex::inventory::{open_state, source_metadata, timestamp_expression};

// Shape the persisted fields like a notLoaded thread/read response so both
// sources share name truncation, timestamp units and runtime projection.
fn persisted_thread(row: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    let parent = source_metadata(row.get(6)?).1;
    Ok(json!({
        "id":row.get::<_,String>(0)?, "cwd":row.get::<_,String>(1)?,
        "name":row.get::<_,Option<String>>(2)?, "model":row.get::<_,Option<String>>(3)?,
        "updatedAtMs":row.get::<_,i64>(4)?, "path":row.get::<_,String>(5)?,
        "parentThreadId":parent, "status":"notLoaded"
    }))
}

fn indexed(home: &std::path::Path, ids: &[&str]) -> Option<HashMap<String, Value>> {
    let db = open_state(home).ok()?;
    let db = db.unchecked_transaction().ok()?;
    let columns: HashSet<String> = db
        .prepare("PRAGMA table_info(threads)")
        .ok()?
        .query_map([], |r| r.get(1))
        .ok()?
        .collect::<Result<_, _>>()
        .ok()?;
    let optional = |key: &'static str| if columns.contains(key) { key } else { "NULL" };
    let updated = timestamp_expression(optional("updated_at"), optional("updated_at_ms"));
    let mut query = db.prepare(&format!("SELECT id,cwd,substr(coalesce({},{},{}),1,160),{},{updated},rollout_path,{} FROM threads WHERE id=?",
        optional("name"),optional("preview"),optional("title"),optional("model"),optional("source"))).ok()?;
    let mut rows = HashMap::new();
    for &id in ids {
        if let Ok(row) = query.query_row([id], persisted_thread) {
            rows.insert(id.to_owned(), row);
        }
    }
    Some(rows)
}

impl CodexReader {
    pub fn registered_batch<'a>(
        &mut self,
        ids: impl Iterator<Item = &'a str>,
        deadline: Instant,
    ) -> HashMap<String, (Value, Option<PathBuf>)> {
        let ids: Vec<_> = ids.collect();
        if ids.is_empty() {
            return HashMap::new();
        }
        let (loaded, complete) =
            self.loaded_ids(deadline.min(Instant::now() + Duration::from_secs(1)));
        let loaded: HashSet<_> = loaded.into_iter().collect();
        let index = complete
            .then(|| indexed(self.profile_home(), &ids))
            .flatten()
            .unwrap_or_default();
        ids.into_iter()
            .filter_map(|id| {
                let metadata = index
                    .get(id)
                    .filter(|_| !loaded.contains(id))
                    .map(|thread| Self::registered_row(id, thread))
                    .or_else(|| self.registered_thread_metadata(id, deadline))?;
                Some((id.to_owned(), metadata))
            })
            .collect()
    }
}
