use super::{super::scoped_profile::OwnerProfile, OwnerPolicy};
use herder::{
    adapters::{codex::read::CodexModelCatalog, opencode::connection::OpenCodeConnection},
    application::models::{self, CatalogCache, ObservedModel},
    auth::identity::{Caller, ConnectionIdentity},
    mcp::catalog::{Discover, Request},
};
use rmcp::model::CallToolResult;
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc};

pub enum Source {
    OpenCode(OpenCodeConnection),
    Zcode(PathBuf, Option<String>),
    FastAgent(PathBuf),
    Unavailable,
}

impl Source {
    pub fn profile(owner: &OwnerProfile) -> Self {
        match owner.kind.as_str() {
            "zcode" => Self::Zcode(
                owner.code_home.join(".zcode/cli/config.json"),
                owner.ahap_env.get("AHAP_ZCODE_CREATE_MODEL").cloned(),
            ),
            "fast-agent" => Self::FastAgent(
                owner
                    .ahap_env
                    .get("FAST_AGENT_HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| owner.code_home.join(".fast-agent"))
                    .join("fast-agent.yaml"),
            ),
            _ => Self::Unavailable,
        }
    }

    async fn read(&self) -> Result<Vec<ObservedModel>, String> {
        match self {
            Self::OpenCode(peer) => models::opencode::read(peer).await.ok_or_else(String::new),
            Self::Zcode(path, pinned) => {
                let path = path.clone();
                let pinned = pinned.clone();
                tokio::task::spawn_blocking(move || {
                    let config = std::fs::read(path)
                        .ok()
                        .and_then(|b| serde_json::from_slice(&b).ok())
                        .unwrap_or(Value::Null);
                    models::zcode::configured(&config, pinned.as_deref())
                })
                .await
                .ok()
                .ok_or_else(String::new)
            }
            Self::FastAgent(path) => {
                let path = path.clone();
                tokio::task::spawn_blocking(move || {
                    let config = serde_yaml_ng::from_slice(&std::fs::read(path).ok()?).ok()?;
                    Some(models::fast_agent_config(&config))
                })
                .await
                .ok()
                .flatten()
                .ok_or_else(String::new)
            }
            Self::Unavailable => Err(String::new()),
        }
    }
}

pub enum Reader {
    Codex(Arc<CodexModelCatalog>),
    Other(Source, CatalogCache),
}
impl Reader {
    pub fn new(source: Source) -> Self {
        Self::Other(source, CatalogCache::default())
    }

    pub async fn call(
        &self,
        identity: &ConnectionIdentity,
        request: &Request,
        policy: &OwnerPolicy,
    ) -> Option<CallToolResult> {
        let Request::Discover(Discover::Models { instance_ref }) = request else {
            return None;
        };
        if !matches!(identity.caller(), Caller::Principal(p) if p.id == policy.principal) {
            return Some(CallToolResult::structured_error(
                json!({"code":"unauthorized","effect":"none"}),
            ));
        }
        if instance_ref != &policy.instance.instance_id {
            return Some(CallToolResult::structured_error(
                json!({"code":"owner_profile_mismatch","effect":"none"}),
            ));
        }
        let mut value = match self {
            Self::Codex(catalog) => {
                let catalog = Arc::clone(catalog);
                let harness = policy.harness.clone();
                let deadline = tokio::time::Instant::now() + models::MODEL_TIMEOUT;
                let (started, mut running) = tokio::sync::oneshot::channel();
                let mut read = tokio::task::spawn_blocking(move || {
                    let _ = started.send(());
                    catalog.discover_until(&harness, deadline.into_std())
                });
                let unavailable = |reason: &str| {
                    models::catalog_reply(
                        &policy.harness,
                        "unavailable",
                        Vec::new(),
                        std::time::SystemTime::now(),
                        Some(reason.into()),
                    )
                };
                match tokio::time::timeout_at(deadline, &mut read).await {
                    Ok(Ok(reply)) => reply,
                    Ok(Err(_)) => unavailable("Codex catalog reader is unavailable"),
                    // A running reader uses the same deadline and may have a cached reply.
                    Err(_) if running.try_recv().is_ok() => read
                        .await
                        .unwrap_or_else(|_| unavailable("Codex catalog reader is unavailable")),
                    Err(_) => {
                        read.abort();
                        unavailable("Model catalog timed out")
                    }
                }
            }
            Self::Other(source, cache) => {
                let label = if matches!(source, Source::Zcode(..) | Source::FastAgent(..)) {
                    "config"
                } else {
                    "live"
                };
                cache.observe(&policy.harness, label, source.read()).await
            }
        };
        value["instance_ref"] = json!(instance_ref);
        value["node_ref"] = json!(policy.instance.node.0);
        Some(CallToolResult::structured(value))
    }
}

#[cfg(test)]
#[path = "owner_models_tests.rs"]
mod tests;
