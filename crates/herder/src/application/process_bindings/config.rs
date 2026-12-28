//! Runtime configuration for delegated process bindings.

use crate::{
    auth::identity::{Action, Caller, ConnectionIdentity, Grant, PrincipalId, PrivateResource},
    mcp::catalog::ProcessLeaseBinding,
    ownership::manifest::StorageAuthority,
};
use serde::{Deserialize, Serialize};

use super::util::*;
use std::{
    fs::{self},
    io,
    path::PathBuf,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessRuntimeConfig {
    pub version: u8,
    pub node_ref: String,
    pub worker: PathBuf,
    pub execution_root: PathBuf,
    pub resources: StorageAuthority,
    pub administrators: Vec<String>,
    #[serde(default)]
    pub remote_executors: Vec<crate::process::remote::RemoteExecutorConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scratch_policy: Option<crate::process::scratch::ScratchPolicy>,
}

impl ProcessRuntimeConfig {
    pub fn from_environment() -> io::Result<Option<Self>> {
        let Some(path) = std::env::var_os("HERDER_PROCESS_CONFIG") else {
            return Ok(None);
        };
        let path = PathBuf::from(path);
        if !path.is_absolute() {
            return Err(invalid("process configuration must be absolute"));
        }
        let config: Self = serde_json::from_slice(&fs::read(path)?).map_err(invalid)?;
        config.validate()?;
        Ok(Some(config))
    }
    pub fn validate(&self) -> io::Result<()> {
        if self.version != 1
            || self.node_ref.is_empty()
            || !self.worker.is_absolute()
            || !self.execution_root.is_absolute()
            || !self.resources.root.is_absolute()
            || self.administrators.is_empty()
            || self.administrators.iter().any(|v| v.is_empty())
        {
            return Err(invalid("invalid installed process configuration"));
        }
        if let Some(policy) = &self.scratch_policy {
            policy.validate()?;
            if policy.execution_store.path != self.execution_root {
                return Err(invalid("scratch policy belongs to another execution store"));
            }
        }
        let mut executors = std::collections::HashSet::new();
        let mut targets = std::collections::HashSet::new();
        for executor in &self.remote_executors {
            executor.validate(&self.node_ref)?;
            if !executors.insert(&executor.executor_ref)
                || !targets.insert((&executor.node_ref, &executor.execution_root))
            {
                return Err(invalid("duplicate installed remote executor"));
            }
        }
        Ok(())
    }
    /// Grants are issued only from trusted installation policy. A principal
    /// supplied by an MCP request is never used to establish access.
    pub fn grants_for(
        &self,
        identity: &ConnectionIdentity,
        bindings: &[ProcessLeaseBinding],
    ) -> io::Result<Vec<Grant>> {
        let Caller::Principal(p) = identity.caller() else {
            return Err(denied());
        };
        if !self.administrators.contains(&p.id.0) {
            return Err(denied());
        }
        let mut grants = vec![Grant {
            principal: p.id.clone(),
            resource: PrivateResource::Resource(format!("process:{}", self.node_ref)),
            action: Action::Write,
        }];
        for b in bindings {
            for action in [Action::Read, Action::Write] {
                grants.push(Grant {
                    principal: p.id.clone(),
                    resource: PrivateResource::Resource(b.resource_ref.0.clone()),
                    action,
                });
            }
        }
        Ok(grants)
    }
    pub fn authorizes_principal(&self, principal: &PrincipalId) -> bool {
        self.administrators.contains(&principal.0)
    }
}
