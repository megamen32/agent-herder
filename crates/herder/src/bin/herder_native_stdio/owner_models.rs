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
    Ahap(Arc<herder::adapters::ahap_opencode::AhapOpenCode>),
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
        use super::super::owner_enroll::profiles::profile;
        match profile(&owner.kind) {
            p if p.task_index => Self::Zcode(
                owner.code_home.join(".zcode/cli/config.json"),
                owner.ahap_env.get("AHAP_ZCODE_CREATE_MODEL").cloned(),
                native_zcode_profile(owner),
            ),
            _ => Self::Unavailable,
        }
    }

    async fn read(&self) -> Result<CatalogObservation, String> {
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
            Self::Ahap(adapter) => {
                let adapter = adapter.clone();
                let admission = herder::mcp::transport::retain_admission();
                tokio::task::spawn_blocking(move || {
                    let _admission = admission;
                    let raw = adapter.raw_call("listModels", json!({})).map_err(|e| e.0)?;
                    ahap_model_rows(&raw).ok_or_else(|| "invalid AHAP model catalog".into())
                })
                .await
                .map_err(|e| e.to_string())?
            }
            Self::Unavailable => Err(String::new()),
        }?;
        Ok(CatalogObservation {
            rows,
            source: "live".into(),
            warning: None,
        })
    }
}

fn ahap_model_rows(raw: &Value) -> Option<Vec<models::ObservedModel>> {
    raw.as_array()?.iter().map(|value| {
        let id = value.as_str()?.trim();
        (!id.is_empty()).then(|| models::ObservedModel::new(id))
    }).collect()
}

#[test]
fn ahap_models_require_the_declared_array_of_ids() {
    assert_eq!(ahap_model_rows(&json!(["one", "two"])).unwrap()[1].id, "two");
    assert!(ahap_model_rows(&json!([])).unwrap().is_empty());
    assert!(ahap_model_rows(&json!([{"id":"one"}])).is_none());
    assert!(ahap_model_rows(&json!([" "])).is_none());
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
        let Request::Discover(Discover::Models { instance_ref, name, include_all, limit, cursor }) = request else {
            return None;
        };
        if !matches!(identity.caller(), Caller::Principal(p) if p.id == policy.principal) {
            return Some(CallToolResult::structured_error(
                json!({"code":"unauthorized","effect":"none"}),
            ));
        }
        if instance_ref.as_deref() != Some(policy.instance.instance_id.as_str()) {
            return Some(CallToolResult::structured_error(
                json!({"code":"owner_profile_mismatch","effect":"none"}),
            ));
        }
        let cursor = match cursor.as_deref().map(str::parse::<usize>).transpose() {
            Ok(cursor) => cursor.unwrap_or(0),
            Err(_) => return Some(CallToolResult::structured_error(
                json!({"code":"invalid_cursor","effect":"none"}),
            )),
        };
        let mut value = self.1.observe_dynamic(&policy.harness, self.0.read()).await;
        value["instance_ref"] = json!(instance_ref);
        value["node_ref"] = json!(policy.instance.node.0);
        let native: fn(&str) -> bool = match &self.0 {
            Source::Codex { .. } => CodexReader::native_model,
            _ => |_| true,
        };
        Some(CallToolResult::structured(page(value, native, name.as_deref(),
            include_all.unwrap_or(false), limit.unwrap_or(20), cursor)))
    }
}

fn page(mut value: Value, native: fn(&str) -> bool, name: Option<&str>, all: bool,
        limit: usize, cursor: usize) -> Value {
    let needle = name.unwrap_or_default().trim().to_lowercase();
    let default = value["defaultModel"].as_str();
    let rows = value["models"].as_array().expect("catalog rows");
    let matches = rows.iter().filter(|row| {
        let id = row["id"].as_str().unwrap_or_default();
        if needle.is_empty() {
            all || Some(id) == default || native(id)
        } else {
            id.to_lowercase().contains(&needle)
        }
    }).collect::<Vec<_>>();
    let start = cursor.min(matches.len());
    let end = (start + limit.clamp(1, 100)).min(matches.len());
    let hidden = rows.len() - matches.len();
    let more = end < matches.len();
    value["models"] = json!(&matches[start..end]);
    value["hidden"] = json!(hidden);
    if hidden > 0 {
        value["hint"] = json!("Omit name and set include_all=true to list all models.");
    }
    if more {
        value["next_cursor"] = json!(end.to_string());
    }
    value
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
