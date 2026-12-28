use std::sync::Arc;
use super::owner_opencode::BoundOwner;
use crate::application::scoped_stop::ScopedAuthority;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

fn key(url: &str) -> Option<&str> {
    let id = url
        .strip_prefix("https://chatgpt.com/c/")?
        .split(['?', '#'])
        .next()?
        .trim_end_matches('/');
    (!id.is_empty()
        && id.len() <= 128
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
    .then_some(id)
}

fn merge(mut rows: Vec<Value>, preferred: &BTreeSet<&str>) -> (Vec<Value>, Vec<Value>) {
    let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (index, row) in rows.iter().enumerate() {
        if row["human_stop"]["held"] != false
            || row["archived"] == true
            || row["session_ref"].as_str().is_none_or(str::is_empty)
        {
            continue;
        }
        if let Some(id) = row
            .pointer("/native/meta/sourceRoute")
            .and_then(Value::as_str)
            .and_then(key)
        {
            groups.entry(id.into()).or_default().push(index);
        }
    }
    let mut archive = Vec::new();
    for indices in groups.values().filter(|g| g.len() > 1) {
        let Some(&primary) = indices
            .iter()
            .filter(|&&i| {
                rows[i]
                    .pointer("/address/instance/instance_id")
                    .and_then(Value::as_str)
                    .is_some_and(|s| preferred.contains(s))
            })
            .min_by_key(|&&i| {
                (
                    rows[i]["address"]["instance"]["instance_id"].as_str(),
                    rows[i]["session_ref"].as_str(),
                )
            })
        else {
            continue;
        };
        for &i in indices {
            if rows[i]["session_ref"] == rows[primary]["session_ref"] {
                continue;
            }
            let mut duplicate = rows[i].take();
            if rows[primary]["title"].is_null() {
                rows[primary]["title"] = duplicate["title"].clone();
            }
            if duplicate["lastActivity"].as_i64() > rows[primary]["lastActivity"].as_i64() {
                for field in ["lastActivity", "lastAssistant", "status"] {
                    if !duplicate[field].is_null() {
                        rows[primary][field] = duplicate[field].clone();
                    }
                }
            }
            duplicate["archived"] = json!(true);
            duplicate["duplicate_of"] = rows[primary]["session_ref"].clone();
            archive.push(duplicate);
        }
    }
    rows.retain(|r| !r.is_null());
    (rows, archive)
}

// Native archiving would also hide the shared conversation from the canonical owner.
fn persist(home: &BoundOwner, archive: &[Value]) -> Result<(), ()> {
    let policy = &home.policy;
    let authority = ScopedAuthority::new(
        policy.db.clone(),
        policy.gate.clone(),
        policy.generation.clone(),
    )
    .map_err(|_| ())?;
    let (_guard, mut writer) = authority
        .lock_bounded(std::time::Duration::from_millis(150))
        .map_err(|_| ())?;
    save_links(&mut writer, &policy.principal.0, archive)
}

fn save_links(
    writer: &mut crate::store::Writer,
    principal: &str,
    archive: &[Value],
) -> Result<(), ()> {
    let tx = writer.connection_mut().transaction().map_err(|_| ())?;
    let scope = json!(["registry-duplicates-v1", principal]).to_string();
    for row in archive {
        tx.execute("INSERT INTO settings(scope,setting_key,value_json,revision,updated_at) VALUES (?1,?2,?3,1,?4)
            ON CONFLICT(scope,setting_key) DO UPDATE SET value_json=excluded.value_json,revision=settings.revision+1,updated_at=excluded.updated_at WHERE settings.value_json<>excluded.value_json",
            rusqlite::params![scope,row["session_ref"].as_str(),json!({"archived":true,"duplicate_of":row["duplicate_of"]}).to_string(),super::registry_cleanup::now_ms().to_string()]).map_err(|_|())?;
    }
    tx.commit().map_err(|_| ())
}

pub(super) fn project(
    bindings: &[Arc<BoundOwner>],
    field: &str,
    args: &serde_json::Map<String, Value>,
    rows: &mut Vec<Value>,
    sources: &mut Vec<Value>,
) {
    if field != "sessions" || bindings.is_empty() {
        return;
    }
    let preferred = bindings
        .iter()
        .filter(|b| b.canonical_chat_owner && b.adapter_available)
        .map(|b| b.instance.instance_id.as_str())
        .collect();
    let (mut active, archive) = merge(std::mem::take(rows), &preferred);
    if args.get("archived") == Some(&Value::Bool(true)) {
        active.retain(|row| {
            row["archived"] == true
                || row
                    .pointer("/native/meta/sourceRoute")
                    .and_then(Value::as_str)
                    .and_then(key)
                    .is_none()
        });
        active.extend(archive);
    } else if !archive.is_empty() && persist(&bindings[0], &archive).is_err() {
        sources
            .push(json!({"warning":"Duplicate archive unavailable; keeping all sessions visible"}));
        active.extend(archive.into_iter().map(|mut row| {
            if let Some(obj) = row.as_object_mut() {
                obj.remove("duplicate_of");
                obj.remove("archived");
            }
            row
        }));
    }
    *rows = active;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_link_survives_reopening_and_replay() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let archive = [json!({"session_ref":"old","duplicate_of":"new"})];
        let mut writer = crate::store::Writer::create_file(&path).unwrap();
        save_links(&mut writer, "qa", &archive).unwrap();
        drop(writer);
        let mut writer = crate::store::Writer::open_file(&path).unwrap();
        save_links(&mut writer, "qa", &archive).unwrap();
        let (raw, revision): (String, i64) = writer
            .connection()
            .query_row(
                "SELECT value_json,revision FROM settings WHERE setting_key='old' AND scope=?1",
                [r#"["registry-duplicates-v1","qa"]"#],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(revision, 1);
        assert_eq!(
            serde_json::from_str::<Value>(&raw).unwrap(),
            json!({"archived":true,"duplicate_of":"new"})
        );
    }

    #[test]
    fn key_requires_an_exact_conversation_route() {
        for (url, expected) in [
            ("https://chatgpt.com/c/a-b?x=1#z", Some("a-b")),
            ("https://chatgpt.com/c/a-b/", Some("a-b")),
            ("https://chatgpt.com.evil/c/a-b", None),
            ("https://chatgpt.com/c/", None),
            ("https://chatgpt.com/c/a/b", None),
            ("https://chatgpt.com/c/%2f", None),
        ] {
            assert_eq!(key(url), expected);
        }
    }

    #[test]
    fn preferred_owner_keeps_identity_and_duplicates_are_recoverable() {
        let row = |instance: &str, id: &str| json!({"session_ref":id,"address":{"instance":{"instance_id":instance}},"native":{"meta":{"sourceRoute":"https://chatgpt.com/c/abc"}},"human_stop":{"held":false}});
        let mut other = row("other", "old");
        other["title"] = json!("Existing title");
        let main = row("preferred", "new");
        let preferred = BTreeSet::from(["preferred"]);
        for rows in [
            vec![other.clone(), main.clone()],
            vec![main.clone(), other.clone()],
        ] {
            let (active, archive) = merge(rows, &preferred);
            assert_eq!(active.len(), 1);
            assert_eq!(active[0]["session_ref"], "new");
            assert_eq!(active[0]["title"], "Existing title");
            assert_eq!(archive[0]["duplicate_of"], "new");
            assert_eq!(archive[0]["session_ref"], "old");
            assert_eq!(archive[0]["archived"], true);
        }
        assert_eq!(
            merge(vec![other.clone(), main.clone()], &BTreeSet::new())
                .0
                .len(),
            2
        );
        assert!(merge(vec![main], &preferred).1.is_empty());
    }

    #[test]
    fn a_draft_and_a_route_of_one_chat_collapse_on_the_canonical_owner() {
        // Registry shapes read on 2026-12-20: an admitted draft on the bezbrowser
        // owner and the same conversation bound by route on a legacy profile.
        let chat = "6b2043af-ed50-83eb-a252-52a47172dae7";
        let row = |instance: &str, id: &str, native: &str| {
            json!({"session_ref":id,"id":native,"title":"Herder","status":"idle",
                "address":{"instance":{"instance_id":instance}},
                "native":{"meta":{"pendingRemoteCreation":false,
                    "sourceRoute":format!("https://chatgpt.com/c/{chat}")}},
                "human_stop":{"held":false}})
        };
        let canonical = row("chatgpt-pro100-srv", "session:new", "chatgpt::draft%3A06a3b2b0");
        let legacy = row("chatgpt-pro100", "session:old", &format!("chatgpt::{chat}"));
        for rows in [
            vec![legacy.clone(), canonical.clone()],
            vec![canonical.clone(), legacy.clone()],
        ] {
            let (active, archive) = merge(rows, &BTreeSet::from(["chatgpt-pro100-srv"]));
            assert_eq!(active.len(), 1);
            assert_eq!(active[0]["session_ref"], "session:new");
            assert_eq!(archive[0]["session_ref"], "session:old");
            assert_eq!(archive[0]["duplicate_of"], "session:new");
            assert_eq!(archive[0]["archived"], true);
        }
        // Without the canonical owner both rows stay visible: nothing is lost.
        assert_eq!(
            merge(vec![legacy, canonical], &BTreeSet::new()).0.len(),
            2
        );
    }
}
