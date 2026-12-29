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
    pub(super) async fn everyone(&self) -> Vec<Arc<Peer>> {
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

#[cfg(all(test, not(unix)))]
#[tokio::test]
async fn absent_local_meshd_preserves_an_explicit_remote_http_owner() {
    use herder::application::fleet::owner_http::OwnerHttp;
    use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION};

    // No local transport is initialized. A protected, explicit HTTP peer
    // still answers from the real OwnerHttp transport, not a fabricated
    // local inventory. The listener and credential are synthetic.
    assert!(herder::application::fleet::meshd::neighbours::shared().is_none());
    async fn answer(headers: axum::http::HeaderMap, Json(req): Json<Value>) -> Json<Value> {
        assert_eq!(headers.get("authorization").unwrap(), "Bearer fixture-owner");
        assert_eq!(headers.get("mcp-name").unwrap().to_str().unwrap(), req["params"]["name"].as_str().unwrap());
        assert_eq!(headers.get("mcp-method").unwrap(), "tools/call");
        let args = &req["params"]["arguments"];
        assert_eq!(args["node_ref"], "remote-fixture");
        let response = match req["params"]["name"].as_str().unwrap() {
            "discover_instances" => json!({"instances":[{"node_ref":"remote-fixture","instance_ref":"owner-fixture","harness":"codex"}]}),
            "session_resolve" => {
                let id = args["native_session_id"].as_str().unwrap();
                json!({"session_ref":"fixture-ref","owner":{"instance_ref":"owner-fixture",
                    "native_session_id":id,"harness":"codex",
                    "node_ref":if id=="foreign-fixture" {"wrong-node"} else {"remote-fixture"}}})
            }
            _ => panic!("unexpected remote operation"),
        };
        Json(json!({"jsonrpc":"2.0","id":req["id"],"result":{"structuredContent":response}}))
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/mcp", listener.local_addr().unwrap()).parse().unwrap();
    let app = Router::new().route("/mcp", axum::routing::post(answer));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut headers = HeaderMap::new();
    headers.insert(AUTHORIZATION, HeaderValue::from_static("Bearer fixture-owner"));
    let peer = Peer::owner_http("remote-fixture".into(), "owner-fixture".into(), "codex".into(),
        Arc::new(OwnerHttp::new(endpoint, headers).unwrap()));
    let fleet = Fleet { local_host:"local-fixture".into(), profile:"profile".into(), principal:"owner".into(),
        sender:None, peers:vec![Arc::new(peer)], local_peers:None };
    assert_eq!(fleet.everyone().await.len(),1);
    let query = |id: &str| [("hostId","remote-fixture"),("harness","codex"),("sessionId",id)]
        .map(|(k,v)|(k.into(),v.into())).into();
    assert_eq!(fleet.session(&query("owned-fixture")).await.map(|found|found.1).ok(), Some("fixture-ref".into()));
    let Err((status, Json(error))) = fleet.session(&query("foreign-fixture")).await else {
        panic!("foreign owner response must be rejected");
    };
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["reason"], "native_owner_identity_mismatch");
    server.abort();
}
