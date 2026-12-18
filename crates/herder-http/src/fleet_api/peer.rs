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
        build().unwrap_or_else(|| Self {
            host: profile.host,
            instance: profile.instance,
            harness: profile.harness,
            call: Box::new(|_, _| Box::pin(async { Err("fleet_registry_invalid") })),
        })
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
        let result = (self.call)(name, args.clone()).await;
        if result == Err(herder::application::fleet::LEGACY_TOOL_REQUIRED)
            && let Some((legacy, legacy_args)) = herder::mcp::catalog::flat_to_legacy(name, args)
        {
            return (self.call)(legacy, legacy_args).await;
        }
        result
    }
    pub(super) async fn read(&self, name: &'static str, args: Value) -> Result<Value, &'static str> {
        tokio::time::timeout(Duration::from_secs(10), self.call(name, args))
            .await
            .map_err(|_| "fleet_read_deadline")?
    }
    pub(super) async fn metadata(&self) -> Result<Value, &'static str> {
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
        if row["availability"] == "unavailable" {
            return Err("owner_adapter_unavailable");
        }
        Ok(row.clone())
    }
}
