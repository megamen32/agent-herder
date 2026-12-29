//! Host and inventory listing over the fleet peers.

use super::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unfinished_page_with_cursor_is_partial() {
        assert!(session_listing_partial(
            &json!({"complete":false,"next_cursor":"next"})
        ));
    }

    #[test]
    fn complete_page_without_native_coverage_is_partial() {
        assert!(session_listing_partial(
            &json!({"complete":true,"native_coverage_complete":false})
        ));
        assert!(!session_listing_partial(
            &json!({"complete":true,"next_cursor":null})
        ));
    }
}

fn session_listing_partial(value: &Value) -> bool {
    value["complete"] != true || value["native_coverage_complete"] == false
}

pub(super) async fn directory(
    State(fleet): State<Arc<Fleet>>,
    Query(query): Query<Params>,
    inventory: bool,
) -> Result<Json<Value>, ApiError> {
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
            let meta = peer.metadata().await;
            let list = if inventory && meta.is_ok() {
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
            host.partial |= session_listing_partial(&value);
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
                session_page(&id, &host.sessions, cursor, limit, &observed, host.partial)
                    .map_err(invalid)?
            } else {
                unavailable_page(&id, host.reason.unwrap_or("fleet_unavailable"))
            });
        }
    }
    let scope = browser_scope(&fleet.profile, &fleet.principal);
    Ok(Json(if inventory {
        json!({"hosts":hosts,"pages":pages,"scopeKey":scope})
    } else {
        json!({"hosts":hosts,"complete":complete,"scopeKey":scope,"defaultHostId":fleet.local_host,"sessionReadSupported":true})
    }))
}
