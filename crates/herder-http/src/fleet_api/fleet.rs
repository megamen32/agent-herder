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
        let mut configured = self.peers.clone();
        if let Some(readers) = &self.local_peers {
            configured.extend((readers)().into_iter().map(Arc::new));
        }
        with_neighbours(&configured, super::neighbours::peers().await)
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
