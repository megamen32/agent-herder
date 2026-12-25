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
            peer.metadata().await.map_err(invalid)?;
            let mapping = peer
                .read(
                    "session_resolve",
                    json!({"node_ref":host,"harness":harness,"native_session_id":id}),
                )
                .await
                .map_err(invalid)?;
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
