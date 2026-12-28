use super::*;
use sha2::{Digest, Sha256};

fn key(id: &str) -> String {
    Sha256::digest(id.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect()
}

fn filer(store: &ChannelStore, topic: &str, id: &str) -> Option<String> {
    let channel = store.read(&store.topic_path(topic)?).ok()?;
    let task = channel.tasks.get(&id.trim().to_lowercase())?;
    channel.members.get(&task.goal.from)?.session.clone()
}
pub(crate) fn record_child(child: &str, metadata: &Value, item: Option<(&str, &str)>) {
    let Some(store) = ChannelStore::from_env() else {
        return;
    };
    let parent = if let Some((topic, id)) = item {
        filer(&store, topic, id)
    } else {
        metadata["cost_caller"].as_str().map(str::to_owned)
    };
    if let Some(parent) = parent.filter(|s| !s.is_empty()) {
        let dir = store.root().join("cost-parents");
        if fs::create_dir_all(&dir).is_ok() {
            save(&dir.join(key(child)), &json!(key(&parent)));
        }
    }
}
pub(super) fn connect(root: &Path, rows: &[Value], nodes: &mut Nodes) {
    let dir = root.join("cost-parents");
    if !dir.is_dir() {
        return;
    }
    let mut ids = BTreeMap::new();
    for row in rows {
        let Some(id) = row["id"].as_str().or(row["nativeSessionId"].as_str()) else {
            continue;
        };
        let harness = row["harness"]
            .as_str()
            .or(row["address"]["harness"].as_str());
        for alias in [
            Some(id.to_owned()),
            harness.map(|h| format!("{h}:{id}")),
            row["session_ref"].as_str().map(str::to_owned),
            row["sessionRef"].as_str().map(str::to_owned),
        ]
        .into_iter()
        .flatten()
        {
            ids.entry(key(&alias))
                .and_modify(|v: &mut Option<&str>| {
                    if *v != Some(id) {
                        *v = None
                    }
                })
                .or_insert(Some(id));
        }
    }
    for (id, node) in nodes {
        if let Some(hash) = load(&dir.join(key(id))).as_str()
            && let Some(Some(parent)) = ids.get(hash)
        {
            node.parent = Some((*parent).into());
        }
    }
}
