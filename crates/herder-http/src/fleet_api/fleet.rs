//! Fleet-level session lookup across peers.

use super::*;

/// Configured peers first; a neighbour's instance is added unless one of them already names it.
fn with_neighbours(configured: &[Arc<Peer>], neighbours: Vec<Arc<Peer>>) -> Vec<Arc<Peer>> {
    let mut all = Vec::new();
    for peer in configured.iter().cloned().chain(neighbours) {
        if !all.iter().any(|p: &Arc<Peer>| p.host == peer.host && p.instance == peer.instance) { all.push(peer); }
    }
    all
}

impl Fleet {
    /// Every owner this machine can address now, its meshd neighbours included.
    pub async fn everyone(&self) -> Vec<Arc<Peer>> {
        self.everyone_with_coverage().await.0
    }

    async fn everyone_with_coverage(&self) -> (Vec<Arc<Peer>>, bool) {
        let mut configured = self.peers.clone();
        if let Some(readers) = &self.local_peers {
            configured.extend((readers)().into_iter().map(Arc::new));
        }
        let (neighbours, complete) = super::neighbours::peers().await;
        (with_neighbours(&configured, neighbours), complete)
    }

    /// One bounded, read-only snapshot of pending callback edges from the
    /// configured owners and authenticated mesh peers, not inventory metadata.
    pub async fn callback_waits(&self) -> Value {
        let (peers, complete) = self.everyone_with_coverage().await;
        callback_waits_from_discovery(peers, complete).await
    }

    pub(super) async fn session(&self, q: &Params) -> Result<(Arc<Peer>, String, Value), ApiError> {
        let host = q
            .get("hostId")
            .ok_or_else(|| invalid("fleet_invalid_target"))?;
        let harness = q
            .get("harness")
            .ok_or_else(|| invalid("fleet_invalid_target"))?;
        let id = q
            .get("sessionId")
            .ok_or_else(|| invalid("fleet_invalid_target"))?;
        let mut found = None;
        let mut last_error = None;
        for peer in self
            .everyone()
            .await
            .into_iter()
            .filter(|p| p.host == *host && p.harness == *harness)
        {
            // The owner's own answer below verifies the target. Metadata only names
            // the reason when that answer fails too.
            let metadata = peer.metadata().await;
            if let Err(error @ ("fleet_protocol_update_peer" | "fleet_protocol_update_local" | "fleet_protocol_mismatch")) = metadata {
                last_error = Some(error);
                continue;
            }
            let mapping = peer
                .read(
                    "session_resolve",
                    json!({"node_ref":host,"harness":harness,"native_session_id":id}),
                )
                .await;
            let mapping = match mapping {
                Ok(mapping) => mapping,
                Err(error) => { last_error = Some(metadata.err().unwrap_or(error)); continue; }
            };
            let owner = &mapping["owner"];
            if owner["instance_ref"] != peer.instance {
                continue;
            }
            if owner["native_session_id"] != *id
                || owner["harness"] != *harness
                || owner["node_ref"] != *host
            {
                return Err(invalid("native_owner_identity_mismatch"));
            }
            if found.is_some() {
                return Err(invalid("fleet_ambiguous_target"));
            }
            found = Some((
                peer,
                field(&mapping, "session_ref")?.to_owned(),
                json!({"id":id,"harness":harness,"hostId":host}),
            ));
        }
        found.ok_or_else(|| last_error.map_or((
            StatusCode::NOT_FOUND,
            Json(json!({"reason":"fleet_session_not_found"})),
        ), invalid))
    }
}

/// The explicitly addressed owner may answer directly or through meshd's
/// one-source bounded-list envelope. An ordinary or unproven listing is not
/// callback evidence, even if it happens to contain similarly named fields.
fn scoped_callback_page(page: &Value, peer: &Peer) -> bool {
    if page["scope"] == "authorized_callback_waits" {
        return true;
    }
    let Some(sources) = page["sources"].as_array() else { return false };
    page["scope"] == "configured_owner_instances" && sources.len() == 1
        && sources[0]["instance_ref"] == peer.instance
        && sources[0]["ok"] == true
        && sources[0]["result"]["scope"] == "authorized_callback_waits"
}

fn valid_callback_ref(reference: &str) -> bool {
    !reference.is_empty() && reference.len() <= 4096 && !reference.chars().any(char::is_control)
}

// A peer may supply the narrow human-readable declaration label. Drop raw
// paths, extra fields, and contradictory labels instead of guessing a title.
fn record_wait_label(labels: &mut BTreeMap<String, Option<Value>>, reference: &str, raw: &Value) {
    let mut label = json!({});
    for key in ["project", "purpose", "title"] {
        if let Some(value) = raw[key].as_str().filter(|v| !v.is_empty() && v.len() <= 480
            && !v.chars().any(char::is_control) && *v != reference
            && (key != "project" || (v.len() <= 160 && !v.contains(['/', '\\'])))
            && (key == "project" || herder::domain::session_title::session_title(Some(v),None,reference)
                != herder::domain::session_title::session_title(None,None,reference))) {
            label[key] = json!(value);
        }
    }
    if label == json!({}) { return; }
    labels.entry(reference.into()).and_modify(|previous| {
        let Some(old) = previous.as_mut().and_then(Value::as_object_mut) else {return};
        // An older scoped owner may not have supplied an optional title.
        // Conflicting asserted values are not a basis for a displayed name.
        let incoming = label.as_object().unwrap();
        if incoming.iter().any(|(key,value)| old.get(key).is_some_and(|prior| prior != value)) {
            *previous = None;
        } else {old.extend(incoming.clone());}
    }).or_insert(Some(label));
}

/// Discovery coverage is distinct from the known owners' page coverage.
/// A silent configured neighbour may have unknown instances, so a good
/// graph from the reachable owners cannot prove global completeness.
pub(super) async fn callback_waits_from_discovery(peers: Vec<Arc<Peer>>, complete: bool) -> Value {
    let mut graph = callback_waits_from(peers).await;
    if !complete {
        graph["complete"] = json!(false);
    }
    graph
}

/// Keep only the approved graph fields, not source metadata, native records,
/// delivery receipts, or contents. A refused endpoint was already omitted by
/// the authoritative owner's projection; no host is asked to grant it here.
pub(super) async fn callback_waits_from(peers: Vec<Arc<Peer>>) -> Value {
    let reads = futures_util::future::join_all(peers.iter().map(|peer| async move {
        peer.read("session_list", json!({
            "scope":"callback_waits","instance_ref":peer.instance,"node_ref":peer.host,
        })).await
    })).await;
    let mut complete = !peers.is_empty();
    let mut children = BTreeMap::<String, (bool, BTreeMap<String, (u64, u64, u64, u64)>)>::new();
    let mut labels = BTreeMap::<String, Option<Value>>::new();
    let mut external = herder::application::scoped_stop::wait_automation::ExternalWaitProjection::default();
    let limit = herder::application::scoped_stop::wait_automation::EXTERNAL_WAIT_LIMIT;
    for (peer, read) in peers.iter().zip(reads) {
        let Ok(page) = read else { complete = false; continue };
        if !scoped_callback_page(&page, peer) {
            complete = false;
            continue;
        }
        let Some(rows) = page["sessions"].as_array() else { complete = false; continue };
        complete &= page["complete"] == true && page["next_cursor"].is_null();
        // The mesh merge lifts arrays out of the verified one-source result,
        // exactly like sessions. The preceding scope check binds the owner.
        // A pre-process owner may still prove timer/workflow waits but not coverage of processes.
        let process_proof = if page["scope"] == "authorized_callback_waits" {
            &page["process_waits_complete"]
        } else {
            &page["sources"][0]["result"]["process_waits_complete"]
        };
        // False still permits individually proven partial process rows from the configured app.
        complete &= process_proof == true;
        if let Some(rows) = page["external_waits"].as_array() {
            complete &= rows.len() <= limit;
            for row in rows.iter().take(limit) {
                if (row["kind"] != "process" || process_proof.is_boolean()) && external.insert(row) {
                    if let Some(waiter) = row["waiter"].as_str() {
                        record_wait_label(&mut labels,waiter,&row["waiter_label"]);
                    }
                } else {complete = false;}
            }
        } else {complete = false;}
        for row in rows {
            let Some(target) = row["session_ref"].as_str().filter(|r| valid_callback_ref(r)) else { complete = false; continue };
            if row.get("instance_ref").is_some_and(|id| id != &json!(peer.instance))
                || row.get("node_ref").is_some_and(|id| id != &json!(peer.host)) {
                complete = false;
                continue;
            }
            let graph = &row["callback_wait_graph"];
            let Some(edges) = graph["edges"].as_array().filter(|_| graph["scope"] == "authorized_child_instance") else {
                complete = false;
                continue;
            };
            let (child_complete, parents) = children.entry(target.into()).or_insert_with(|| (true, BTreeMap::new()));
            *child_complete &= graph["complete"] == true;
            for edge in edges {
                let Some(waiter) = edge["waiter"].as_str().filter(|r| valid_callback_ref(r) && *r != target) else {
                    *child_complete = false;
                    continue;
                };
                let optional_count = |name| match edge.get(name) {
                    Some(value) => value.as_u64(),
                    None => Some(0), // older owners report delivery receipts only
                };
                let (Some(queued), Some(in_flight), Some(registered), Some(armed)) =
                    (edge["queued"].as_u64(), edge["in_flight"].as_u64(), optional_count("registered"), optional_count("armed")) else {
                    *child_complete = false;
                    continue;
                };
                if edge["target"] != target || queued > 256 || in_flight > 256 || registered > 256 || armed > 1
                    || queued + in_flight > 256 || queued + in_flight + registered + armed == 0 {
                    *child_complete = false;
                    continue;
                }
                record_wait_label(&mut labels, target, &row["label"]);
                record_wait_label(&mut labels, waiter, &edge["waiter_label"]);
                let counts = (queued, in_flight, registered, armed);
                if let Some(previous) = parents.get(waiter) {
                    // Duplicate observations must not double count any wait source.
                    *child_complete &= *previous == counts;
                } else {
                    parents.insert(waiter.into(), counts);
                }
            }
            complete &= *child_complete;
        }
    }
    let sessions: Vec<_> = children.into_iter().filter_map(|(target, (child_complete, parents))| {
        let edges: Vec<_> = parents.into_iter().map(|(waiter, (queued, in_flight, registered, armed))| {
            let mut edge = json!({"waiter":waiter,"target":target,"queued":queued,"in_flight":in_flight});
            if registered != 0 { edge["registered"] = json!(registered); }
            if armed != 0 { edge["armed"] = json!(armed); }
            if let Some(Some(label)) = labels.get(&waiter) { edge["waiter_label"] = label.clone(); }
            edge
        }).collect();
        (!edges.is_empty()).then(|| {
            let mut row = json!({"session_ref":target,
                "callback_wait_graph":{"scope":"authorized_child_instance","complete":child_complete,"edges":edges}});
            if let Some(Some(label)) = labels.get(&target) { row["label"] = label.clone(); }
            row
        })
    }).collect();
    let mut external_waits = external.into_rows();
    for row in &mut external_waits {
        if let Some(Some(label)) = row["waiter"].as_str().and_then(|waiter| labels.get(waiter)) {
            row["waiter_label"] = label.clone();
        }
    }
    json!({"scope":"authorized_callback_waits","sessions":sessions,"external_waits":external_waits,"complete":complete,"next_cursor":null})
}

#[cfg(test)]
#[test]
fn a_configured_peer_wins_over_the_same_discovered_one() {
    let peer = |host: &str, harness: &str| {
        Arc::new(Peer {
            host: host.into(),
            instance: "i".into(),
            harness: harness.into(),
            call: Box::new(|_, _| Box::pin(async { Err("unsupported") })),
        })
    };
    let all = with_neighbours(&[peer("a", "configured")], vec![peer("a", "found"), peer("b", "found")]);
    let seen: Vec<_> = all.iter().map(|p| (p.host.as_str(), p.harness.as_str())).collect();
    assert_eq!(seen, [("a", "configured"), ("b", "found")]);
}

#[cfg(test)]
#[tokio::test]
async fn a_failed_listing_does_not_refuse_a_session_its_owner_still_answers_for() {
    let peer = Peer {
        host: "b".into(),
        instance: "i".into(),
        harness: "codex".into(),
        call: Box::new(|tool, _| {
            Box::pin(async move {
                match tool {
                    "session_resolve" => Ok(json!({"session_ref":"r","owner":{"instance_ref":"i","native_session_id":"s","harness":"codex","node_ref":"b"}})),
                    _ => Err("meshd_send_failed"),
                }
            })
        }),
    };
    let fleet = Fleet { local_host: "a".into(), profile: "p".into(), principal: "o".into(), sender: None, peers: vec![Arc::new(peer)], local_peers: None };
    let query = |id: &str| [("hostId", "b"), ("harness", "codex"), ("sessionId", id)].map(|(k, v)| (k.into(), v.into())).into();
    assert_eq!(fleet.session(&query("s")).await.map(|found| found.1).ok(), Some("r".to_owned()));
}

#[cfg(test)]
#[tokio::test]
async fn lookup_tries_the_next_instance_after_one_refuses() {
    let peer = |instance: &'static str, available: bool| Arc::new(Peer {
        host: "b".into(), instance: instance.into(), harness: "claude".into(),
        call: Box::new(move |tool, _| Box::pin(async move {
            if tool == "session_resolve" && available {
                Ok(json!({"session_ref":"r","owner":{"instance_ref":instance,"native_session_id":"s","harness":"claude","node_ref":"b"}}))
            } else { Err("meshd_send_failed") }
        })),
    });
    let fleet = Fleet { local_host:"a".into(), profile:"p".into(), principal:"o".into(), sender:None,
        peers:vec![peer("first",false),peer("second",true)], local_peers:None };
    let query = [("hostId","b"),("harness","claude"),("sessionId","s")].map(|(k,v)|(k.into(),v.into())).into();
    let found = fleet.session(&query).await.unwrap();
    assert_eq!(found.0.instance, "second");
}
