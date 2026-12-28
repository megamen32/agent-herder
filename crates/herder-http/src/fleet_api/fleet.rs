//! Fleet-level session lookup across peers.

use super::*;

/// Configured peers first; a neighbour's instance is added unless one of them already names it.
fn with_neighbours(configured: &[Arc<Peer>], neighbours: Vec<Arc<Peer>>) -> Vec<Arc<Peer>> {
    let named = |peer: &Peer| configured.iter().any(|p| p.host == peer.host && p.instance == peer.instance);
    let added: Vec<_> = neighbours.into_iter().filter(|peer| !named(peer)).collect();
    configured.iter().cloned().chain(added).collect()
}

impl Fleet {
    /// Every owner this machine can address now, its meshd neighbours included.
    pub(super) async fn everyone(&self) -> Vec<Arc<Peer>> {
        with_neighbours(&self.peers, super::neighbours::peers().await)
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
        for peer in self
            .everyone()
            .await
            .into_iter()
            .filter(|p| p.host == *host && p.harness == *harness)
        {
            // The owner's own answer below verifies the target. Metadata only names
            // the reason when that answer fails too.
            let metadata = peer.metadata().await;
            let mapping = peer
                .read(
                    "session_resolve",
                    json!({"node_ref":host,"harness":harness,"native_session_id":id}),
                )
                .await
                .map_err(|error| invalid(metadata.err().unwrap_or(error)))?;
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
        found.ok_or((
            StatusCode::NOT_FOUND,
            Json(json!({"reason":"fleet_session_not_found"})),
        ))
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
    let fleet = Fleet { local_host: "a".into(), profile: "p".into(), principal: "o".into(), sender: None, peers: vec![Arc::new(peer)] };
    let query = |id: &str| [("hostId", "b"), ("harness", "codex"), ("sessionId", id)].map(|(k, v)| (k.into(), v.into())).into();
    assert_eq!(fleet.session(&query("s")).await.map(|found| found.1).ok(), Some("r".to_owned()));
}
