use super::*;
use crate::panel::Source;
use std::time::Duration;

mod scan;
pub(in crate::panel) use scan::Cache as ScanCache;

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

async fn scan(source: &Source, now: Option<i64>) -> (Vec<Value>, bool) {
    let Some(reader) = source.server.panel_forms() else {
        return (vec![], false);
    };
    let (forms, mut failed) = match now {
        Some(now) => {
            let mut cache = source.forms_cache.lock().await;
            scan::read(reader, &mut cache, now).await
        }
        // Replies must check the actual current form (and its option values).
        None => scan::read(reader, &mut ScanCache::default(), scan::now()).await,
    };
    let mut rows = vec![];
    for (form, title) in forms {
        match card(source, &form, &title) {
            Some(row) => rows.push(row),
            None => failed = true,
        }
    }
    (rows, failed)
}

pub(super) async fn list(sources: &[Source], now: Option<i64>) -> Vec<(String, Vec<Value>, bool)> {
    futures_util::future::join_all(
        sources
            .iter()
            .filter(|s| s.server.panel_forms().is_some())
            .map(|s| async move {
                let (rows, failed) = tokio::time::timeout(Duration::from_secs(super::SOURCE_SECONDS), scan(s, now))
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
