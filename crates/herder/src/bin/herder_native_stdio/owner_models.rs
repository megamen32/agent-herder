use super::{super::scoped_profile::OwnerProfile, OwnerPolicy};
use herder::{
    adapters::{
        codex::{connection::CodexInstance, read::CodexReader},
        opencode::connection::OpenCodeConnection,
        zcode::connection::ZcodeInstance,
    },
    application::models::{self, CatalogCache, CatalogObservation},
    auth::identity::{Caller, ConnectionIdentity},
    domain::address::{InstanceRef, NodeRef},
    mcp::catalog::{Discover, Request},
};
use rmcp::model::CallToolResult;
#[cfg(test)]
use serde_json::Value;
use serde_json::json;
use std::{path::PathBuf, sync::Arc, time::Duration};

pub enum Source {
    /// A reader of its own, opened on first use. The message reader is shared
    /// with completion callbacks and can stay busy for seconds.
    Codex {
        instance: CodexInstance,
        timeout: Duration,
        reader: Arc<tokio::sync::Mutex<Option<CodexReader>>>,
    },
    OpenCode(OpenCodeConnection),
    Zcode(PathBuf, Option<String>, Option<ZcodeInstance>),
    FastAgent(PathBuf),
    Unavailable,
}

impl Source {
    pub fn codex(instance: CodexInstance, timeout: Duration) -> Self {
        Self::Codex {
            instance,
            timeout,
            reader: Arc::default(),
        }
    }

    pub fn profile(owner: &OwnerProfile) -> Self {
        use super::super::owner_enroll::profiles::{Reader as Binding, profile};
        match profile(&owner.kind) {
            p if p.task_index => Self::Zcode(
                owner.code_home.join(".zcode/cli/config.json"),
                owner.ahap_env.get("AHAP_ZCODE_CREATE_MODEL").cloned(),
                native_zcode_profile(owner),
            ),
            p if p.reader == Binding::Yaml => Self::FastAgent(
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

    async fn read(&self) -> Result<CatalogObservation, String> {
        let source = if matches!(self, Self::FastAgent(..)) {
            "config"
        } else {
            "live"
        };
        let rows = match self {
            Self::Codex {
                instance,
                timeout,
                reader,
            } => {
                let mut slot = reader.clone().lock_owned().await;
                let instance = instance.clone();
                let timeout = *timeout;
                let admission = herder::mcp::transport::retain_admission();
                tokio::task::spawn_blocking(move || {
                    let _admission = admission;
                    if slot.is_none() {
                        *slot = CodexReader::open(instance, timeout).ok();
                    }
                    slot.as_mut().map(|reader| reader.observed_models())
                })
                .await
                .ok()
                .flatten()
                .unwrap_or_else(|| Err("Codex catalog reader is unavailable".to_owned()))
            }
            Self::OpenCode(peer) => models::opencode::read(peer).await.ok_or_else(String::new),
            Self::Zcode(path, pinned, instance) => {
                return zcode_models::read(path, pinned.as_deref(), instance.as_ref()).await;
            }
            Self::FastAgent(path) => {
                let path = path.clone();
                let admission = herder::mcp::transport::retain_admission();
                tokio::task::spawn_blocking(move || {
                    let _admission = admission;
                    let config = serde_yaml_ng::from_slice(&std::fs::read(path).ok()?).ok()?;
                    Some(models::fast_agent_config(&config))
                })
                .await
                .ok()
                .flatten()
                .ok_or_else(String::new)
            }
            Self::Unavailable => Err(String::new()),
        }?;
        Ok(CatalogObservation {
            rows,
            source: source.to_owned(),
            warning: None,
        })
    }
}

pub struct Reader(Source, CatalogCache);
impl Reader {
    pub fn new(source: Source) -> Self {
        Self(source, CatalogCache::default())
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
        let mut value = self.1.observe_dynamic(&policy.harness, self.0.read()).await;
        value["instance_ref"] = json!(instance_ref);
        value["node_ref"] = json!(policy.instance.node.0);
        Some(CallToolResult::structured(value))
    }
}

#[cfg(test)]
#[path = "owner_models_tests.rs"]
mod tests;

#[path = "owner_models_zcode.rs"]
mod zcode_models;

/// Use the existing official-server transport for the exact owning profile.
fn native_zcode_profile(owner: &OwnerProfile) -> Option<ZcodeInstance> {
    (owner
        .ahap_env
        .get("AHAP_ZCODE_TRANSPORT")
        .map(String::as_str)
        == Some("official-server"))
    .then(|| {
        ZcodeInstance::new(
            InstanceRef {
                node: NodeRef(owner.node.clone()),
                instance_id: owner.instance.clone(),
            },
            owner.code_home.join(".zcode/server"),
        )
        .ok()
    })
    .flatten()
}
