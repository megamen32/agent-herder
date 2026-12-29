use super::*;
use crate::panel::Source;
use futures_util::{StreamExt, stream};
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

async fn scan(source: &Source) -> (Vec<Value>, bool) {
    let Some(reader) = source.server.panel_forms() else {
        return (vec![], false);
    };
    let cutoff = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as f64
        - 14. * 86400000.;
    let mut folders = BTreeMap::<String, BTreeMap<String, String>>::new();
    let mut cursor = None;
    let mut seen = BTreeSet::new();
    let mut failed = false;
    loop {
        let Ok(page) = reader
            .list_recent_sessions("owner-questions", cursor.as_deref(), 100)
            .await
        else {
            failed = true;
            break;
        };
        let old =
            !page.sessions.is_empty() && page.sessions.iter().all(|s| s.time.updated < cutoff);
        for s in page
            .sessions
            .into_iter()
            .filter(|s| s.time.updated >= cutoff)
        {
            folders
                .entry(s.directory)
                .or_default()
                .insert(s.address.native_session_id, s.title.unwrap_or_default());
        }
        let Some(next) = page.next else { break };
        if old {
            break;
        }
        if !seen.insert(next.clone()) {
            failed = true;
            break;
        }
        cursor = Some(next);
    }
    let mut rows = vec![];
    let mut reads = stream::iter(folders)
        .map(|(dir, sessions)| async move {
            (
                sessions,
                tokio::time::timeout(Duration::from_secs(3), reader.owner_forms(&dir))
                    .await
                    .ok()
                    .flatten(),
            )
        })
        .buffer_unordered(8);
    while let Some((sessions, forms)) = reads.next().await {
        let Some(forms) = forms else {
            failed = true;
            continue;
        };
        for form in forms
            .into_iter()
            .filter(|f| f["metadata"]["kind"] == "question")
        {
            let Some(title) = form["sessionID"].as_str().and_then(|id| sessions.get(id)) else {
                continue;
            };
            let title = if title.is_empty() {
                form["title"].as_str().unwrap_or("OpenCode")
            } else {
                title
            };
            if let Some(row) = card(source, &form, title) {
                rows.push(row)
            } else {
                failed = true;
            }
        }
    }
    (rows, failed)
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
