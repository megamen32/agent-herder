//! `extension_list` and `extension_set`: MCP servers and skills of this owner's harness.
use super::OwnerPolicy;
use herder::{
    adapters::{
        ahap::AhapError,
        ahap_opencode::AhapOpenCode,
        codex::read::CodexReader,
        harness_files::{self, codex_skills, FileHarness},
        opencode::{
            connection::OpenCodeConnection,
            extension_set,
            extensions::{self, ExtensionReadError},
        },
    },
    auth::identity::{Caller, ConnectionIdentity},
    domain::extension_change::{plan_change, ExtensionAction, ExtensionChange},
    domain::extensions::{plan_list, valid_project, ExtensionCaps, ExtensionKind, ListPlan},
    mcp::catalog::{Discover, Request},
};
use rmcp::model::CallToolResult;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

pub enum Source<'a> {
    OpenCode(&'a OpenCodeConnection),
    Ahap(&'a Arc<AhapOpenCode>, Option<&'a herder::adapters::hook_profiles::inventory::ClaudeProfile>),
    Codex(&'a FileHarness, &'a Arc<Mutex<CodexReader>>),
    /// A harness whose only list is its own files on this host.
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
            Self::Ahap(adapter, _) => {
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
            Self::Codex(files, reader) => {
                let (files, kinds) = ((*files).clone(), kinds.to_vec());
                let reader = Arc::clone(reader);
                let project = project.map(str::to_owned);
                blocking(move || {
                    let project = project.as_deref();
                    let mut rows = if kinds.contains(&ExtensionKind::Mcp) {
                        harness_files::apply::list(&files, &[ExtensionKind::Mcp], project)?
                    } else {
                        vec![]
                    };
                    if kinds.contains(&ExtensionKind::Skill) {
                        let mut reader = reader.lock().map_err(|_| "source_unavailable")?;
                        rows.extend(codex_skills::inventory(&mut reader, &files, project)?);
                    }
                    Ok(json!(rows))
                })
                .await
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
            Self::OpenCode(peer) => match extension_set::apply_many(peer, changes).await {
                Ok(receipts) => receipts
                    .into_iter()
                    .map(|result| {
                        result
                            .map(|receipt| json!(receipt))
                            .map_err(Refusal::nothing_changed)
                    })
                    .collect(),
                Err(code) => changes
                    .iter()
                    .map(|_| Err(Refusal::nothing_changed(code)))
                    .collect(),
            },
            Self::Ahap(adapter, _)
                if changes[0].kind == ExtensionKind::Skill
                    && matches!(
                        changes[0].change,
                        ExtensionAction::Enable | ExtensionAction::Disable
                    ) =>
            {
                let adapter = Arc::clone(adapter);
                let options = json!({"options":{"changes":changes}});
                let admission = herder::mcp::transport::retain_admission();
                let result = tokio::task::spawn_blocking(move || {
                    let _admission = admission;
                    adapter.owner_read("applySkillSwitch", options)
                })
                .await;
                match result {
                    Ok(Ok(reply)) => skill_switch_results(changes, &reply),
                    Ok(Err(AhapError::NotSubmitted(code))) => changes
                        .iter()
                        .map(|_| Err(Refusal::nothing_changed(code.as_str())))
                        .collect(),
                    Ok(Err(AhapError::Unsupported)) => changes
                        .iter()
                        .map(|_| Err(Refusal::nothing_changed("method_not_advertised")))
                        .collect(),
                    _ => changes
                        .iter()
                        .map(|_| {
                            Err(Refusal {
                                code: "config_confirmation_failed".into(),
                                effect: "read_state",
                            })
                        })
                        .collect(),
                }
            }
            Self::Ahap(adapter, _) => {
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
                        .map(|change| {
                            Err(replayable_refusal(AhapError::OutcomeUnknown, change.change))
                        })
                        .collect(),
                }
            }
            Self::Codex(files, reader)
                if changes[0].kind == ExtensionKind::Skill && is_switch(changes[0].change) =>
            {
                let reader = Arc::clone(reader);
                let files = (*files).clone();
                let values = changes.to_vec();
                let admission = herder::mcp::transport::retain_admission();
                match tokio::task::spawn_blocking(move || {
                    let _admission = admission;
                    let mut reader = reader.lock().map_err(|_| "source_unavailable")?;
                    codex_skills::switch(&mut reader, &files, &values)
                })
                .await
                .unwrap_or(Err("source_unavailable"))
                {
                    Ok(results) => results
                        .into_iter()
                        .map(|result| {
                            result
                                .map(|receipt| json!(receipt))
                                .map_err(Refusal::nothing_changed)
                        })
                        .collect(),
                    Err(code) => changes
                        .iter()
                        .map(|_| Err(Refusal::nothing_changed(code)))
                        .collect(),
                }
            }
            Self::Files(files) | Self::Codex(files, _) => {
                let (files, changes) = ((*files).clone(), changes.to_vec());
                let for_write = changes.clone();
                match blocking(move || {
                    let mut failed = false;
                    Ok(for_write
                        .iter()
                        .map(|change| {
                            if failed {
                                return Err(Refusal::nothing_changed("batch_stopped"));
                            }
                            harness_files::apply::apply(&files, change)
                                .map(|receipt| json!(receipt))
                                .map_err(|code| {
                                    failed = true;
                                    Refusal::nothing_changed(code)
                                })
                        })
                        .collect())
                })
                .await
                {
                    Ok(results) => results,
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
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, &'static str> + Send + 'static,
) -> Result<T, &'static str> {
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

fn replayable_refusal(
    error: AhapError,
    action: herder::domain::extension_change::ExtensionAction,
) -> Refusal {
    use herder::domain::extension_change::ExtensionAction::{Disable, Enable, ProjectOnly};
    let refusal = adapter_refusal(error);
    if refusal.effect == "unknown" && matches!(action, Enable | Disable | ProjectOnly) {
        Refusal {
            code: "retry_same_state".to_owned(),
            effect: "pending",
        }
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
        names: extra,
        project,
        server,
        content,
        force,
        ..
    }) = request
    else {
        return None;
    };
    let names = match switch_names(name.as_deref(), extra.as_deref(), *change) {
        Ok(names) => names,
        Err(code) => return Some(Err(code)),
    };
    Some(Ok(names
        .into_iter()
        .map(|name| ExtensionChange {
            change: *change,
            kind: *kind,
            name: name.to_owned(),
            project: project.clone(),
            server: server.clone(),
            content: content.clone(),
            force: force.unwrap_or(false),
        })
        .collect()))
}

#[cfg(test)]
fn change(request: &Request) -> Option<ExtensionChange> {
    changes(request)?.ok()?.into_iter().next()
}

fn skill_switch_results(changes: &[ExtensionChange], reply: &Value) -> Vec<Result<Value, Refusal>> {
    changes
        .iter()
        .map(|change| {
            let row = reply
                .as_array()
                .into_iter()
                .flatten()
                .find(|row| row["name"] == change.name.as_str());
            if let Some(code) = row.and_then(|row| row["code"].as_str()) {
                return Err(Refusal::nothing_changed(code));
            }
            row.and_then(|row| row.get("receipt"))
                .cloned()
                .ok_or_else(|| Refusal {
                    code: "invalid_switch_receipt".into(),
                    effect: "read_state",
                })
        })
        .collect()
}

fn is_switch(action: ExtensionAction) -> bool {
    matches!(
        action,
        ExtensionAction::Enable | ExtensionAction::Disable | ExtensionAction::ProjectOnly
    )
}

fn switch_names<'a>(
    name: Option<&'a str>,
    extra: Option<&'a [String]>,
    action: ExtensionAction,
) -> Result<Vec<&'a str>, &'static str> {
    if extra.is_some_and(|extra| extra.is_empty()) || (extra.is_some() && !is_switch(action)) {
        return Err("invalid_names");
    }
    if extra.is_some_and(|extra| extra.len() > 256) {
        return Err("too_many_names");
    }
    let mut names = Vec::new();
    for name in name
        .into_iter()
        .chain(extra.into_iter().flatten().map(String::as_str))
    {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    match names.len() {
        0 => Err("names_required"),
        1..=256 => Ok(names),
        _ => Err("too_many_names"),
    }
}

fn present_names<'a>(changes: &'a [ExtensionChange], rows: &Value) -> Vec<&'a ExtensionChange> {
    changes
        .iter()
        .filter(|change| {
            rows.as_array().into_iter().flatten().any(|row| {
                row["kind"].as_str() == Some(change.kind.key())
                    && row["name"] == change.name.as_str()
            })
        })
        .collect()
}

async fn set(
    policy: &OwnerPolicy,
    capabilities: &Value,
    source: Source<'_>,
    changes: &[ExtensionChange],
    check_presence: bool,
) -> CallToolResult {
    let caps = ExtensionCaps::declared(capabilities);
    let batch = is_switch(changes[0].change);
    let mut applied = if batch && caps.kind(changes[0].kind).is_none() {
        changes
            .iter()
            .map(|_| Err(Refusal::nothing_changed("not_present")))
            .collect()
    } else if let Some(code) = changes
        .iter()
        .find_map(|change| plan_change(&caps, change).err())
    {
        changes
            .iter()
            .map(|_| Err(Refusal::nothing_changed(code)))
            .collect()
    } else if batch
        && check_presence
        && !(changes[0].kind == ExtensionKind::Skill
            && matches!(
                source,
                Source::Codex(..) | Source::OpenCode(..) | Source::Ahap(..)
            ))
    {
        let first = &changes[0];
        match source.read(&[first.kind], first.project.as_deref()).await {
            Ok(rows) => {
                let present: Vec<_> = present_names(changes, &rows).into_iter().cloned().collect();
                let applied = if present.is_empty() {
                    vec![]
                } else {
                    source.apply_many(&present).await
                };
                let mut by_name: std::collections::BTreeMap<_, _> = present
                    .into_iter()
                    .map(|change| change.name)
                    .zip(applied)
                    .collect();
                changes
                    .iter()
                    .map(|change| {
                        by_name
                            .remove(&change.name)
                            .unwrap_or_else(|| Err(Refusal::nothing_changed("not_present")))
                    })
                    .collect()
            }
            Err(code) => {
                return CallToolResult::structured(json!({
                    "instance_ref":policy.instance.instance_id,"harness":policy.harness,
                    "node_ref":policy.instance.node.0,"error":code,
                }));
            }
        }
    } else {
        source.apply_many(changes).await
    };
    applied.resize_with(changes.len(), || {
        Err(Refusal::nothing_changed("invalid_switch_receipt"))
    });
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
            Err(refusal) => {
                let mut row = json!({"code":refusal.code,"effect":refusal.effect});
                if refusal.effect == "none" {
                    row["changed"] = json!(false);
                }
                named(row, change)
            }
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
            json!({"instance_ref":policy.instance.instance_id,"harness":policy.harness,"node_ref":policy.instance.node.0,"results":results}),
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
        let check_presence = instance_ref.is_none()
            || matches!(
                request,
                Request::Discover(Discover::SetExtension { names: Some(_), .. })
            );
        return Some(match changes {
            Ok(changes)
                if instance_ref.is_none()
                    && (!is_switch(changes[0].change)
                        || changes[0].change == ExtensionAction::ProjectOnly) =>
            {
                refuse("instance_ref_required").unwrap()
            }
            Ok(changes) => set(policy, capabilities, source, &changes, check_presence).await,
            Err(code) => refuse(code).unwrap(),
        });
    }
    let Request::Discover(Discover::Extensions { kind, project, hook_inventory, .. }) = request else {
        return None;
    };
    if *hook_inventory == Some(true) {
        use herder::adapters::hook_profiles::inventory;
        let hooks = match source {
            Source::Codex(_, reader) => {
                let reader = Arc::clone(reader);
                blocking(move || {
                    let listed = reader.lock().ok().and_then(|mut reader| reader.hooks().ok());
                    Ok(listed.as_ref().and_then(inventory::read_codex))
                }).await.ok().flatten()
            }
            Source::Ahap(_, Some(profile)) => profile.read().await,
            _ => None,
        };
        return Some(CallToolResult::structured(json!({
            "instance_ref":policy.instance.instance_id, "hookInventory":hooks
        })));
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
