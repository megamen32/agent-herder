//! Peer adapter: a remote host reachable through its legacy or current tool surface.

use super::*;

impl Peer {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn configured(profile: herder::local_owner::scoped_profile::FleetPeerProfile) -> Self {
        use herder::application::fleet::{owner_http::OwnerHttp, relay::Relay};
        use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
        let build = || {
            let endpoint = profile.endpoint.parse().ok()?;
            let mut headers = HeaderMap::new();
            for (name, value) in &profile.headers {
                headers.insert(
                    HeaderName::from_bytes(name.as_bytes()).ok()?,
                    HeaderValue::from_str(value).ok()?,
                );
            }
            Some(match &profile.relay_target {
                Some(target) => Self::native_relay(
                    profile.host.clone(),
                    profile.instance.clone(),
                    profile.harness.clone(),
                    target.clone(),
                    Arc::new(Relay::new(endpoint, headers).ok()?),
                ),
                None => Self::owner_http(
                    profile.host.clone(),
                    profile.instance.clone(),
                    profile.harness.clone(),
                    Arc::new(OwnerHttp::new(endpoint, headers).ok()?),
                ),
            })
        };
        let fallback_name = if profile.relay_target.is_some() { "GPT Admin relay" } else { "HTTPS" };
        let base = build();
        let mesh_peer = profile.mesh_peer.clone().filter(|p| !p.trim().is_empty());
        match (base, mesh_peer) {
            (base, Some(mesh_peer)) => Self::meshd(
                profile.host,
                profile.instance,
                profile.harness,
                mesh_peer,
                herder::application::fleet::meshd::MeshdClient::from_env().map(Arc::new),
                base.map(|peer| (fallback_name, peer)),
            ),
            (Some(peer), None) => peer,
            (None, None) => Self {
                host: profile.host,
                instance: profile.instance,
                harness: profile.harness,
                call: Box::new(|_, _| Box::pin(async { Err("fleet_registry_invalid") })),
            },
        }
    }

    /// Addresses the peer by its meshd roster key; `fallback` is the explicit
    /// HTTPS or relay route taken, with a warning, when meshd cannot answer.
    #[cfg(unix)]
    pub fn meshd(
        host: String,
        instance: String,
        harness: String,
        mesh_peer: String,
        client: Option<Arc<herder::application::fleet::meshd::MeshdClient>>,
        fallback: Option<(&'static str, Peer)>,
    ) -> Self {
        let fallback = fallback.map(|(name, peer)| (name, Arc::new(peer)));
        Self {
            host,
            instance,
            harness,
            call: Box::new(move |name, args| {
                let client = client.clone();
                let mesh_peer = mesh_peer.clone();
                let fallback = fallback.clone();
                let fallback_args = args.clone();
                Box::pin(async move {
                    herder::application::fleet::meshd::route(
                        client.as_deref(),
                        &mesh_peer,
                        name,
                        &args,
                        fallback.as_ref().map(|(n, _)| *n),
                        || async move {
                            match fallback {
                                Some((_, peer)) => (peer.call)(name, fallback_args).await,
                                None => Err("meshd_unavailable"),
                            }
                        },
                    )
                    .await
                })
            }),
        }
    }

    pub fn owner_http(
        host: String,
        instance: String,
        harness: String,
        owner: Arc<herder::application::fleet::owner_http::OwnerHttp>,
    ) -> Self {
        Self {
            host,
            instance,
            harness,
            call: Box::new(move |name, args| {
                let owner = owner.clone();
                Box::pin(async move { owner.call(name, args).await })
            }),
        }
    }

    pub fn native_relay(
        host: String,
        instance: String,
        harness: String,
        target: String,
        relay: Arc<herder::application::fleet::relay::Relay>,
    ) -> Self {
        Self {
            host,
            instance,
            harness,
            call: Box::new(move |name, args| {
                let relay = relay.clone();
                let target = target.clone();
                Box::pin(async move { relay.call(&target, name, args).await })
            }),
        }
    }
    pub async fn call(&self, name: &'static str, args: Value) -> Result<Value, &'static str> {
        (self.call)(name, args).await
    }
    /// Call a read-only tool with the fleet's read deadline.
    pub async fn read(&self, name: &'static str, args: Value) -> Result<Value, &'static str> {
        tokio::time::timeout(super::read_deadline::of(name), self.call(name, args))
            .await
            .map_err(|_| "fleet_read_deadline")?
    }
    pub(super) async fn metadata(&self) -> Result<Value, &'static str> {
        let row = self.advertised_metadata().await?;
        instance_access(&row)?;
        Ok(row)
    }

    pub(super) async fn advertised_metadata(&self) -> Result<Value, &'static str> {
        let response = self
            .read("discover_instances", json!({"node_ref":self.host}))
            .await?;
        let mut matching = response["instances"]
            .as_array()
            .ok_or("fleet_invalid_metadata")?
            .iter()
            .filter(|r| {
                r["node_ref"] == self.host
                    && r["instance_ref"] == self.instance
                    && r["harness"] == self.harness
            });
        let row = matching.next().ok_or("native_owner_identity_mismatch")?;
        if matching.next().is_some() {
            return Err("native_owner_identity_mismatch");
        }
        Ok(row.clone())
    }
}

pub(super) fn instance_access(row: &Value) -> Result<(), &'static str> {
    use herder::application::fleet::compat;
    if let Some(code) = compat::outgoing_refusal(row[compat::FIELD]["protocolVersion"].as_str()) {
        Err(code)
    } else if row["availability"] == "unavailable" {
        Err("owner_adapter_unavailable")
    } else {
        Ok(())
    }
}

#[cfg(test)]
#[test]
fn legacy_rows_are_usable_and_only_the_incompatible_instance_is_refused() {
    assert_eq!(instance_access(&json!({"availability":"unavailable"})), Err("owner_adapter_unavailable"));
    assert_eq!(instance_access(&json!({"herder":{"protocolVersion":"2.0"}})), Err("fleet_protocol_update_local"));
    assert_eq!(instance_access(&json!({"herder":{"protocolVersion":"1.0"}})), Ok(()));
    assert_eq!(instance_access(&json!({})), Ok(()));
}
