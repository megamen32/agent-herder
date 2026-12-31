//! Host and inventory listing over the fleet peers.

use super::*;

/// An unfinished listing with nothing more to ask for. A further page is no gap, and
/// neither are chats of the harness that were never registered with herder.
fn is_gap(page: &Value) -> bool {
    page["complete"] != true && page["next_cursor"].is_null()
}

/// What a request wants to know about the chats of each machine.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Chats {
    None,
    /// One page in id order, so a cursor can go on from it.
    Page,
    /// Only the latest ones, out of all of them.
    Newest(usize),
}

/// The `limit` most recently active chats, the latest first.
fn newest<K>(sessions: &BTreeMap<K, Value>, limit: usize) -> Vec<&Value> {
    let mut rows: Vec<_> = sessions.values().collect();
    rows.sort_by(|a, b| b["lastActivity"].as_str().cmp(&a["lastActivity"].as_str()));
    rows.truncate(limit);
    rows
}

pub(super) async fn directory(
    State(fleet): State<Arc<Fleet>>,
    Query(query): Query<Params>,
    chats: Chats,
) -> Result<Json<Value>, ApiError> {
    let inventory = chats != Chats::None;
    let limit = query
        .get("limit")
        .map(|v| v.parse::<usize>())
        .transpose()
        .map_err(|_| invalid("inventory_page_limit"))?
        .unwrap_or(100);
    if !(1..=100).contains(&limit) {
        return Err(invalid("inventory_page_limit"));
    }
    let cursors: Option<BTreeMap<String, String>> = query
        .get("cursors")
        .map(|s| serde_json::from_str(s))
        .transpose()
        .map_err(|_| invalid("inventory_cursor_invalid"))?;
    let peers = fleet.everyone().await;
    let known = |host: &str| peers.iter().any(|p| p.host == host);
    if query.get("hostId").is_some_and(|h| !known(h)) {
        return Err(invalid("inventory_host_invalid"));
    }
    if cursors
        .as_ref()
        .is_some_and(|cs| cs.keys().any(|h| !known(h)))
    {
        return Err(invalid("inventory_cursor_invalid"));
    }
    let mut tasks = tokio::task::JoinSet::new();
    for (idx, peer) in peers.iter().enumerate() {
        if query.get("hostId").is_some_and(|h| *h != peer.host)
            || cursors
                .as_ref()
                .is_some_and(|c| !c.contains_key(&peer.host))
        {
            continue;
        }
        let peer = peer.clone();
        tasks.spawn(async move {
            let meta = peer.report().await;
            let list = if inventory && meta.as_ref().is_ok_and(|row| !matches!(herder::compatibility::peer_state(&row["herderPeer"]), "update_local" | "update_peer")) {
                Some(
                    peer.read(
                        "session_list",
                        json!({"scope":"all","instance_ref":peer.instance,"node_ref":peer.host}),
                    )
                    .await,
                )
            } else {
                None
            };
            (idx, meta, list)
        });
    }
    #[derive(Default)]
    struct Host {
        live: bool,
        reports: BTreeMap<String, Value>,
        reason: Option<&'static str>,
        create: Vec<String>,
        unavailable: Vec<String>,
        sessions: BTreeMap<(String, String), Value>,
        partial: bool,
    }
    let mut groups: BTreeMap<String, Host> = BTreeMap::new();
    while let Some(next) = tasks.join_next().await {
        let (idx, meta, list) = next.map_err(|_| invalid("fleet_reader_failed"))?;
        let peer = &peers[idx];
        let host = groups.entry(peer.host.clone()).or_default();
        let meta = match meta {
            Ok(v) => v,
            Err(reason) => {
                host.reason = Some(reason);
                host.unavailable.push(peer.instance.clone());
                host.partial = true;
                continue;
            }
        };
        let report = &meta["herderPeer"];
        if report.is_object() {
            host.reports.insert(peer.instance.clone(), report.clone());
        }
        if matches!(herder::compatibility::peer_state(report), "update_local" | "update_peer") {
            host.reason = Some("fleet_protocol_mismatch");
            host.unavailable.push(peer.instance.clone());
            host.partial = true;
            continue;
        }
        host.live = true;
        let methods = meta
            .pointer("/capabilities/methods")
            .and_then(Value::as_array);
        if matches!(peer.harness.as_str(), "codex" | "opencode" | "zcode")
            && (meta.pointer("/capabilities/create") == Some(&Value::Bool(true))
                || methods.is_some_and(|m| m.iter().any(|v| v == "createSession")))
            && !host.create.contains(&peer.harness)
        {
            host.create.push(peer.harness.clone());
        }
        if let Some(list) = list {
            let value = match list {
                Ok(v) => v,
                Err(reason) => {
                    host.reason = Some(reason);
                    host.unavailable.push(peer.instance.clone());
                    host.partial = true;
                    continue;
                }
            };
            let Some(rows) = value["sessions"].as_array() else {
                host.reason = Some("inventory_page_invalid");
                host.partial = true;
                continue;
            };
            host.partial |= is_gap(&value);
            for row in rows {
                if let Some((id, session)) =
                    project_session(&peer.host, &peer.instance, &peer.harness, row)
                {
                    if host
                        .sessions
                        .insert((peer.harness.clone(), id), session)
                        .is_some()
                    {
                        host.partial = true;
                    }
                } else {
                    host.partial = true;
                }
            }
        }
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let observed = herder::application::fleet::observed_at(now);
    let mut hosts = Vec::new();
    let mut pages = Vec::new();
    let mut complete = true;
    for (id, host) in groups {
        complete &= host.live;
        let mut row = json!({"hostId":id,"label":id,"state":if !host.live{"unavailable"}else{"ready"},
            "createHarnesses":host.create,"fetchedAt":host.live.then_some(now),"expiresAt":host.live.then_some(now+60000),"generation":null});
        row["herderVersions"] = json!(host.reports.values().map(|report| json!({
            "version":report["version"],"compatibility":herder::compatibility::peer_state(report)
        })).fold(Vec::<Value>::new(), |mut versions, report| {
            if !versions.contains(&report) { versions.push(report); }
            versions
        }));
        if let Some(reason) = host.reason {
            row["reason"] = json!(reason);
        }
        if !host.unavailable.is_empty() {
            row["unavailableInstances"] = json!(host.unavailable);
        }
        hosts.push(row);
        if inventory {
            let cursor = cursors
                .as_ref()
                .and_then(|cs| cs.get(&id))
                .map(String::as_str);
            pages.push(if host.live {
                match chats {
                    Chats::Newest(count) => json!({"hostId":id,"sessions":newest(&host.sessions, count),
                        "total":host.sessions.len(),"partial":host.partial}),
                    _ => session_page(&id, &host.sessions, cursor, limit, &observed, host.partial)
                        .map_err(invalid)?,
                }
            } else {
                unavailable_page(&id, host.reason.unwrap_or("fleet_unavailable"))
            });
        }
    }
    let scope = browser_scope(&fleet.profile, &fleet.principal);
    Ok(Json(if inventory {
        json!({"hosts":hosts,"pages":pages,"scopeKey":scope})
    } else {
        json!({"hosts":hosts,"complete":complete,"scopeKey":scope,"defaultHostId":fleet.local_host,"herderVersion":herder::VERSION,"sessionReadSupported":true})
    }))
}

#[cfg(test)]
#[test]
fn only_an_unfinished_listing_without_a_next_page_is_a_gap() {
    for (page, gap) in [
        (json!({"complete":true,"next_cursor":null}), false),
        (json!({"complete":true,"native_coverage_complete":false}), false),
        (json!({"complete":false,"next_cursor":"more"}), false),
        (json!({"complete":false,"next_cursor":null}), true),
        (json!({}), true),
    ] {
        assert_eq!(is_gap(&page), gap, "{page}");
    }
}

#[cfg(test)]
#[test]
fn newest_takes_the_latest_of_all_rows() {
    let rows = BTreeMap::from([(1, json!({"lastActivity":"2025"})), (2, json!({})), (3, json!({"lastActivity":"2026"}))]);
    let years = |count| newest(&rows, count).iter().map(|row| row["lastActivity"].as_str()).collect::<Vec<_>>();
    assert_eq!(years(9), [Some("2026"), Some("2025"), None]);
    assert_eq!(years(1), [Some("2026")]);
}
