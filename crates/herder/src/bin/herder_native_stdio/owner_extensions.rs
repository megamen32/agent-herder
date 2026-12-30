//! `extension_list` and `extension_set`: MCP servers and skills of this owner's harness.
use super::OwnerPolicy;
use herder::{
    adapters::{
        ahap::AhapError,
        ahap_opencode::AhapOpenCode,
        harness_files::{self, FileHarness},
        opencode::{
            connection::OpenCodeConnection,
            extension_set,
            extensions::{self, ExtensionReadError},
        },
    },
    auth::identity::{Caller, ConnectionIdentity},
    domain::extension_change::{plan_change, ExtensionChange},
    domain::extensions::{plan_list, valid_project, ExtensionCaps, ExtensionKind, ListPlan},
    mcp::catalog::{Discover, Request},
};
use rmcp::model::CallToolResult;
use serde_json::{json, Value};
use std::sync::Arc;

pub enum Source<'a> {
    OpenCode(&'a OpenCodeConnection),
    Ahap(&'a Arc<AhapOpenCode>),
    /// A harness whose only list is its own files on this host: Codex, ZCode.
    Files(&'a FileHarness),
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
            Self::Files(files) => {
                let (files, kinds) = ((*files).clone(), kinds.to_vec());
                let project = project.map(str::to_owned);
                blocking(move || {
                    harness_files::apply::list(&files, &kinds, project.as_deref())
                        .map(|rows| json!(rows))
                })
                    .await
            }
            Self::None => Err("source_unavailable"),
        }
    }

    async fn apply_many(&self, changes: &[ExtensionChange]) -> Vec<Result<Value, Refusal>> {
        match self {
            Self::OpenCode(peer) => futures_util::future::join_all(changes.iter().map(|change| async move {
                extension_set::apply(peer, change).await
                    .map(|receipt| json!(receipt))
                    .map_err(Refusal::nothing_changed)
            })).await,
            Self::Ahap(adapter) => {
                let adapter = Arc::clone(adapter);
                let values = changes.to_vec();
                let admission = herder::mcp::transport::retain_admission();
                match tokio::task::spawn_blocking(move || {
                    let _admission = admission;
                    values
                        .iter()
                        .map(|change| {
                            adapter
                                .owner_read("applyExtension", json!({"options":change}))
                                .map_err(|error| replayable_refusal(error, change.change))
                        })
                        .collect::<Vec<_>>()
                })
                .await
                {
                    Ok(results) => results,
                    Err(_) => changes
                        .iter()
                        .map(|change| Err(replayable_refusal(AhapError::OutcomeUnknown, change.change)))
                        .collect(),
                }
            }
            Self::Files(files) => {
                let (files, changes) = ((*files).clone(), changes.to_vec());
                let for_write = changes.clone();
                match blocking(move || {
                    Ok(json!(for_write.iter().map(|change| {
                        match harness_files::apply::apply(&files, change) {
                            Ok(receipt) => json!(receipt),
                            Err(code) => json!({"code":code, "effect":"none"}),
                        }
                    }).collect::<Vec<_>>()))
                })
                    .await
                {
                    Ok(Value::Array(values)) => values.into_iter().map(Ok).collect(),
                    Ok(_) => changes
                        .iter()
                        .map(|_| Err(Refusal::nothing_changed("source_unavailable")))
                        .collect(),
                    Err(code) => changes
                        .iter()
                        .map(|_| Err(Refusal::nothing_changed(code)))
                        .collect(),
            }
            }
            Self::None => changes
                .iter()
                .map(|_| Err(Refusal::nothing_changed("source_unavailable")))
                .collect(),
        }
    }
}

/// File work stays off the async workers; a task that never ends counts as unavailable.
async fn blocking(
    work: impl FnOnce() -> Result<Value, &'static str> + Send + 'static,
) -> Result<Value, &'static str> {
    let admission = herder::mcp::transport::retain_admission();
    tokio::task::spawn_blocking(move || {
        let _admission = admission;
        work()
    })
    .await
    .unwrap_or(Err("source_unavailable"))
}

#[derive(Debug, PartialEq)]
struct Refusal {
    code: String,
    effect: &'static str,
}

impl Refusal {
    fn nothing_changed(code: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            effect: "none",
        }
    }
}

/// Only the adapter's own proof, or a call that never left, means that nothing changed.
fn adapter_refusal(error: AhapError) -> Refusal {
    match error {
        AhapError::NotSubmitted(code) => Refusal::nothing_changed(code),
        AhapError::Unsupported => Refusal::nothing_changed("method_not_advertised"),
        AhapError::BeforeSend => Refusal::nothing_changed("source_unavailable"),
        _ => Refusal {
            code: "outcome_unknown".to_owned(),
            effect: "unknown",
        },
    }
}

fn replayable_refusal(error: AhapError, action: herder::domain::extension_change::ExtensionAction) -> Refusal {
    use herder::domain::extension_change::ExtensionAction::{Disable, Enable, ProjectOnly};
    let refusal = adapter_refusal(error);
    if refusal.effect == "unknown" && matches!(action, Enable | Disable | ProjectOnly) {
        Refusal { code: "retry_same_state".to_owned(), effect: "pending" }
    } else {
        refusal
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
fn answer(policy: &OwnerPolicy, plan: &ListPlan, project: Option<&str>, mut rows: Value) -> Value {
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

fn changes(request: &Request) -> Option<Result<Vec<ExtensionChange>, &'static str>> {
    let Request::Discover(Discover::SetExtension {
        change,
        kind,
        name,
        project,
        server,
        content,
        force,
        ..
    }) = request
    else {
        return None;
    };
    let mut names = vec![name.clone()];
    if let Request::Discover(Discover::SetExtension {
        names: Some(extra), ..
    }) = request
    {
        names.extend(extra.iter().cloned());
    }
    let mut unique = std::collections::BTreeSet::new();
    names.retain(|name| unique.insert(name.clone()));
    if names.len() > 256 {
        return Some(Err("too_many_names"));
    }
    Some(Ok(names
        .into_iter()
        .map(|name| ExtensionChange {
        change: *change,
        kind: *kind,
            name,
        project: project.clone(),
        server: server.clone(),
        content: content.clone(),
        force: force.unwrap_or(false),
    })
        .collect()))
}

fn change(request: &Request) -> Option<ExtensionChange> {
    changes(request)?.ok()?.into_iter().next()
}

async fn set(
    policy: &OwnerPolicy,
    capabilities: &Value,
    source: Source<'_>,
    changes: &[ExtensionChange],
    batch: bool,
) -> CallToolResult {
    let caps = ExtensionCaps::declared(capabilities);
    let applied = if let Some(code) = changes
        .iter()
        .find_map(|change| plan_change(&caps, change).err())
    {
        changes
            .iter()
            .map(|_| Err(Refusal::nothing_changed(code)))
            .collect()
    } else {
        source.apply_many(changes).await
    };
    let named = |mut value: Value, change: &ExtensionChange| {
        value["instance_ref"] = json!(policy.instance.instance_id);
        value["harness"] = json!(policy.harness);
        value["kind"] = json!(change.kind);
        value["name"] = json!(change.name);
        value["project"] = json!(change.project);
        value
    };
    let results: Vec<Value> = applied
        .into_iter()
        .zip(changes)
        .map(|(result, change)| match result {
            Ok(receipt) => named(receipt, change),
            Err(refusal) => named(json!({"code":refusal.code,"effect":refusal.effect}), change),
        })
        .collect();
    if !batch && results.len() == 1 {
        let result = results.into_iter().next().unwrap();
        if result.get("code").is_some() {
            CallToolResult::structured_error(result)
        } else {
            CallToolResult::structured(result)
        }
    } else {
        CallToolResult::structured(
            json!({"instance_ref":policy.instance.instance_id,"harness":policy.harness,"results":results}),
        )
    }
}

pub async fn call(
    identity: &ConnectionIdentity,
    request: &Request,
    policy: &OwnerPolicy,
    capabilities: &Value,
    source: Source<'_>,
) -> Option<CallToolResult> {
    let instance_ref = match request {
        Request::Discover(Discover::Extensions { instance_ref, .. }) => Some(instance_ref.as_str()),
        Request::Discover(Discover::SetExtension { instance_ref, .. }) => instance_ref.as_deref(),
        _ => return None,
    };
    let refuse = |code: &str| {
        Some(CallToolResult::structured_error(
            json!({"code":code,"effect":"none"}),
        ))
    };
    if !matches!(identity.caller(), Caller::Principal(p) if p.id == policy.principal) {
        return refuse("unauthorized");
    }
    if instance_ref.is_some_and(|instance| instance != policy.instance.instance_id) {
        return refuse("owner_profile_mismatch");
    }
    if let Some(changes) = changes(request) {
        return Some(match changes {
            Ok(changes) => {
                let batch = matches!(request, Request::Discover(Discover::SetExtension { names: Some(_), .. }));
                set(policy, capabilities, source, &changes, batch).await
            }
            Err(code) => refuse(code).unwrap(),
        });
    }
    let Request::Discover(Discover::Extensions { kind, project, .. }) = request else {
        return None;
    };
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
