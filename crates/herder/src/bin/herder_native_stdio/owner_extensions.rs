//! `extension_list`: MCP servers and skills attached to this owner's harness.
use super::OwnerPolicy;
use herder::{
    adapters::{
        ahap::AhapError,
        ahap_opencode::AhapOpenCode,
        opencode::{
            connection::OpenCodeConnection,
            extensions::{self, ExtensionReadError},
        },
    },
    auth::identity::{Caller, ConnectionIdentity},
    domain::extensions::{ExtensionCaps, ExtensionKind, ListPlan, plan_list, valid_project},
    mcp::catalog::{Discover, Request},
};
use rmcp::model::CallToolResult;
use serde_json::{Value, json};
use std::sync::Arc;

pub enum Source<'a> {
    OpenCode(&'a OpenCodeConnection),
    Ahap(&'a Arc<AhapOpenCode>),
    /// The owner has no way to ask its harness yet.
    None,
}

impl Source<'_> {
    async fn read(
        &self,
        kinds: &[ExtensionKind],
        project: Option<&str>,
    ) -> Result<Value, &'static str> {
        match self {
            Self::OpenCode(peer) => extensions::list(peer, kinds, project)
                .await
                .map(|rows| json!(rows))
                .map_err(|error| match error {
                    ExtensionReadError::ProjectNotFound => "project_not_found",
                    ExtensionReadError::Unavailable => "source_unavailable",
                }),
            Self::Ahap(adapter) => {
                let calls: Vec<Value> = kinds
                    .iter()
                    .map(|kind| ahap_params(*kind, project))
                    .collect();
                let adapter = Arc::clone(adapter);
                let admission = herder::mcp::transport::retain_admission();
                tokio::task::spawn_blocking(move || {
                    let _admission = admission;
                    let mut rows = Vec::new();
                    for params in calls {
                        match adapter.owner_read("listExtensions", params) {
                            Ok(Value::Array(found)) => rows.extend(found),
                            Err(AhapError::Unsupported) => return Err("method_not_advertised"),
                            _ => return Err("source_unavailable"),
                        }
                    }
                    Ok(Value::Array(rows))
                })
                .await
                .unwrap_or(Err("source_unavailable"))
            }
            Self::None => Err("source_unavailable"),
        }
    }
}

fn ahap_params(kind: ExtensionKind, project: Option<&str>) -> Value {
    let mut options = json!({"kind":kind});
    if let Some(project) = project {
        options["cwd"] = json!(project);
    }
    json!({"options":options})
}

/// Every row names its instance: a fleet-wide listing merges rows of all owners into one array.
fn answer(
    policy: &OwnerPolicy,
    plan: &ListPlan,
    project: Option<&str>,
    mut rows: Value,
) -> Value {
    for row in rows.as_array_mut().into_iter().flatten() {
        row["instance_ref"] = json!(policy.instance.instance_id);
    }
    json!({
        "instance_ref":policy.instance.instance_id,
        "node_ref":policy.instance.node.0,
        "harness":policy.harness,
        "project":project,
        "support":plan.support,
        "extensions":rows,
        "complete":true,
    })
}

pub async fn call(
    identity: &ConnectionIdentity,
    request: &Request,
    policy: &OwnerPolicy,
    capabilities: &Value,
    source: Source<'_>,
) -> Option<CallToolResult> {
    let Request::Discover(Discover::Extensions {
        instance_ref,
        kind,
        project,
    }) = request
    else {
        return None;
    };
    let refuse = |code: &str| {
        Some(CallToolResult::structured_error(
            json!({"code":code,"effect":"none"}),
        ))
    };
    if !matches!(identity.caller(), Caller::Principal(p) if p.id == policy.principal) {
        return refuse("unauthorized");
    }
    if instance_ref != &policy.instance.instance_id {
        return refuse("owner_profile_mismatch");
    }
    let project = project.as_deref();
    if project.is_some_and(|project| !valid_project(project)) {
        return refuse("project_must_be_an_absolute_directory");
    }
    let plan = plan_list(
        &ExtensionCaps::declared(capabilities),
        *kind,
        project.is_some(),
    );
    let rows = if plan.read.is_empty() {
        json!([])
    } else {
        match source.read(&plan.read, project).await {
            Ok(rows) => rows,
            Err(code) => return refuse(code),
        }
    };
    Some(CallToolResult::structured(answer(
        policy, &plan, project, rows,
    )))
}

#[cfg(test)]
#[path = "owner_extensions_tests.rs"]
mod tests;
