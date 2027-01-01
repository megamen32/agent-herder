//! Registry-level archive: a reversible hide of one registry row, with its reason.
//! Decisions are pure. The owner keeps the markers in its own settings scope; an
//! adapter that can archive the chat itself hears of it and does so in its own time.
use super::{owner_policy::OwnerPolicy, owner_reads::read_store, registry_cleanup};
use herder::{adapters::ahap_opencode::AhapOpenCode, application::scoped_stop::ScopedAuthority, store::Writer};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::Duration;

const SCOPE: &str = "registry-archive-v1";
/// An unconfirmed draft that never acted and outlived `HERDER_STALE_HOURS`.
pub(super) const STALE_DRAFT: &str = "stale_draft";
/// An explicit `session_archive` or `session_unarchive`.
pub(super) const OPERATOR: &str = "operator";

pub(super) fn marker(archived: bool, reason: &str) -> Value {
    json!({"archived":archived,"reason":reason})
}

/// The pauses before each try to tell the adapter: it answers at once, unless its
/// runner has just been replaced.
const TELL: [Duration; 3] = [Duration::ZERO, Duration::from_secs(5), Duration::from_secs(60)];

/// Tells the adapter, behind the answer, that this row was hidden or shown again.
pub(super) fn follow(adapter: std::sync::Arc<AhapOpenCode>, method: &'static str, id: &str) {
    if !offers(&adapter.capabilities(), method) {
        return;
    }
    let id = id.to_owned();
    std::thread::spawn(move || {
        let told = TELL.iter().any(|pause| {
            std::thread::sleep(*pause);
            adapter.raw_call(method, json!({"id":id})).is_ok()
        });
        if !told {
            herder::application::log_queue::line(format!("registry archive: the adapter did not take {method}"));
        }
    });
}

fn offers(capabilities: &Value, method: &str) -> bool {
    capabilities["methods"]
        .as_array()
        .is_some_and(|methods| methods.contains(&json!(method)))
}

fn scope(principal: &str) -> String {
    json!([SCOPE, principal]).to_string()
}

/// Where an archive request goes for one adapter, by its declared capabilities only.
#[derive(Debug, PartialEq)]
pub(super) enum Route {
    Registry,
    Native,
    Unsupported,
}

pub(super) fn route(capabilities: &Value, unarchive: bool) -> Route {
    if capabilities["registryArchive"] == true {
        Route::Registry
    } else if offers(capabilities, if unarchive { "unarchiveSession" } else { "archiveSession" }) {
        Route::Native
    } else {
        Route::Unsupported
    }
}

/// Markers a listing still owes: stale drafts without any marker. A row that
/// was explicitly unarchived carries a marker and is left alone.
pub(super) fn missing(
    rows: &[Value],
    markers: &BTreeMap<String, Value>,
    policy: &registry_cleanup::Policy,
    now: i64,
) -> Vec<(String, Value)> {
    rows.iter()
        .filter(|row| policy.stale_draft(row, now))
        .filter_map(|row| {
            row["session_ref"]
                .as_str()
                .filter(|reference| !reference.is_empty() && !markers.contains_key(*reference))
                .map(|reference| (reference.to_owned(), marker(true, STALE_DRAFT)))
        })
        .collect()
}

/// A hidden row leaves the listing; the archived listing shows only hidden
/// rows, each with its reason.
pub(super) fn project(
    rows: Vec<Value>,
    markers: &BTreeMap<String, Value>,
    show_archived: bool,
) -> Vec<Value> {
    rows.into_iter()
        .filter_map(|mut row| {
            let hidden = row["session_ref"]
                .as_str()
                .and_then(|reference| markers.get(reference))
                .filter(|stored| stored["archived"] == true);
            match (hidden, show_archived) {
                (Some(stored), true) => {
                    row["archived"] = json!(true);
                    row["archive_reason"] = stored["reason"].clone();
                    Some(row)
                }
                (None, false) => Some(row),
                _ => None,
            }
        })
        .collect()
}

/// Every marker of the principal. An unreadable store hides nothing.
fn load_checked(policy: &OwnerPolicy, principal: &str) -> (BTreeMap<String, Value>, bool) {
    let read = |db: &Connection| {
        let mut stmt = db
            .prepare("SELECT setting_key,value_json FROM settings WHERE scope=?1")
            .ok()?;
        let rows = stmt
            .query_map([scope(principal)], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .ok()?;
        let mut markers = BTreeMap::new();
        let mut complete = true;
        for row in rows {
            match row.ok().and_then(|(key, raw)| Some((key, serde_json::from_str::<Value>(&raw).ok()?))) {
                Some((key, marker)) => {
                    complete &= marker["archived"].is_boolean();
                    markers.insert(key, marker);
                }
                None => complete = false,
            }
        }
        Some((markers, complete))
    };
    read_store(policy).ok().and_then(|store| read(&store)).unwrap_or_default()
}

/// One transaction on the caller's writer; an unchanged value is not rewritten.
pub(super) fn store(
    writer: &mut Writer,
    principal: &str,
    markers: &[(String, Value)],
) -> Result<(), ()> {
    let tx = writer.connection_mut().transaction().map_err(|_| ())?;
    for (reference, marker) in markers {
        tx.execute(
            "INSERT INTO settings(scope,setting_key,value_json,revision,updated_at) VALUES (?1,?2,?3,1,?4)
             ON CONFLICT(scope,setting_key) DO UPDATE SET value_json=excluded.value_json,revision=settings.revision+1,updated_at=excluded.updated_at WHERE settings.value_json<>excluded.value_json",
            params![
                scope(principal),
                reference,
                marker.to_string(),
                registry_cleanup::now_ms().to_string()
            ],
        )
        .map_err(|_| ())?;
    }
    tx.commit().map_err(|_| ())
}

fn hide(policy: &OwnerPolicy, principal: &str, markers: &[(String, Value)]) -> bool {
    let Ok(authority) = ScopedAuthority::new(
        policy.db.clone(),
        policy.gate.clone(),
        policy.generation.clone(),
    ) else {
        return false;
    };
    let Ok((_guard, mut writer)) = authority.lock_bounded(Duration::from_millis(150)) else {
        return false;
    };
    store(&mut writer, principal, markers).is_ok()
}

/// The background main-session read must not carry out registry cleanup.
pub(super) fn project_for_main_session(policy: &OwnerPolicy, value: &mut Value) {
    let Some(rows) = value["sessions"].as_array_mut().map(std::mem::take) else { return; };
    let (markers, checked) = load_checked(policy, &policy.principal.0);
    let mut projected = project(rows, &markers, false);
    if checked {
        for row in &mut projected {
            if row["native"]["archived"] != true {
                row["archived"] = json!(false);
            }
        }
    } else {
        value["complete"] = json!(false);
        value["archive_warning"] = json!("Archive state could not be verified");
    }
    value["sessions"] = json!(projected);
}

/// Apply to one owner listing. A hide that cannot be recorded keeps its row
/// visible. The warning of a hide is returned for the caller to attach after
/// paging: a page cursor hashes the rows only.
pub(super) fn apply(
    policy: &OwnerPolicy,
    show_archived: bool,
    value: &mut Value,
) -> Option<String> {
    let rows = value["sessions"].as_array_mut().map(std::mem::take)?;
    let principal = policy.principal.0.as_str();
    let (mut markers, archive_checked) = load_checked(policy, principal);
    let mut warning = None;
    if !show_archived {
        let stale = registry_cleanup::Policy::load();
        let fresh = missing(&rows, &markers, &stale, registry_cleanup::now_ms());
        if !fresh.is_empty() {
            let count = fresh.len();
            warning = Some(if hide(policy, principal, &fresh) {
                markers.extend(fresh);
                format!("Hidden {count} stale unconfirmed drafts in the herder registry; session_unarchive restores them")
            } else {
                format!("{count} stale unconfirmed drafts could not be hidden in the herder registry; they stay visible")
            });
        }
    }
    let mut projected = project(rows, &markers, show_archived);
    if archive_checked && !show_archived {
        for row in &mut projected {
            if row["native"]["archived"] != true {
                row["archived"] = json!(false);
            }
        }
    }
    value["sessions"] = json!(projected);
    warning
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(reference: &str, created: Option<i64>, last: Option<i64>) -> Value {
        json!({"session_ref":reference,"title":"Herder","status":"idle","createdAt":created,
            "lastActivity":last,"pendingRemoteCreation":true,"human_stop":{"held":false}})
    }

    #[test]
    fn archive_route_follows_the_declared_capabilities() {
        let methods = |names: &[&str]| json!({"methods": names});
        let chatgpt = json!({"methods":["init","listSessions","sendMessage"],"registryArchive":true});
        let zai = methods(&["init", "sendMessage", "archiveSession"]);
        for (capabilities, unarchive, expected) in [
            (chatgpt.clone(), false, Route::Registry),
            (chatgpt.clone(), true, Route::Registry),
            // A registry adapter never falls through to its native method.
            (json!({"methods":["archiveSession"],"registryArchive":true}), false, Route::Registry),
            (zai.clone(), false, Route::Native),
            (zai, true, Route::Unsupported),
            (methods(&["init"]), false, Route::Unsupported),
            (methods(&["unarchiveSession"]), false, Route::Unsupported),
            (methods(&["unarchiveSession"]), true, Route::Native),
            (json!(null), false, Route::Unsupported),
        ] {
            assert_eq!(route(&capabilities, unarchive), expected, "{capabilities}");
        }
    }

    #[test]
    fn only_unmarked_stale_rows_owe_a_marker() {
        let (policy, now) = (registry_cleanup::Policy::parse(None, None), 100 * 86_400_000);
        let old = Some(now - 86_400_001);
        let rows = vec![
            row("old", old, None),
            row("young", Some(now), None),
            row("active", old, Some(now)),
            row("", old, None),
            row("kept", old, None),
        ];
        let markers = BTreeMap::from([
            ("kept".to_owned(), marker(false, OPERATOR)),
            ("hidden".to_owned(), marker(true, STALE_DRAFT)),
        ]);
        assert_eq!(
            missing(&rows, &markers, &policy, now),
            vec![("old".to_owned(), marker(true, STALE_DRAFT))]
        );
    }

    #[test]
    fn hidden_rows_leave_the_listing_and_the_archived_listing_names_them() {
        let rows = vec![row("a", None, None), row("b", None, None), row("c", None, None)];
        let markers = BTreeMap::from([
            ("b".to_owned(), marker(true, STALE_DRAFT)),
            ("c".to_owned(), marker(false, OPERATOR)),
        ]);
        fn references(shown: &[Value]) -> Vec<&str> {
            shown
                .iter()
                .map(|row| row["session_ref"].as_str().unwrap())
                .collect()
        }
        assert_eq!(references(&project(rows.clone(), &markers, false)), ["a", "c"]);
        assert_eq!(references(&project(rows.clone(), &BTreeMap::new(), false)), ["a", "b", "c"]);
        let archived = project(rows, &markers, true);
        assert_eq!(references(&archived), ["b"]);
        assert_eq!(archived[0]["archived"], true);
        assert_eq!(archived[0]["archive_reason"], STALE_DRAFT);
        // An unarchived row is an ordinary row again.
        assert!(project(vec![row("c", None, None)], &markers, true).is_empty());
    }
}
