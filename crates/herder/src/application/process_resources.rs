//! Resource operations over the installed process runtime's canonical authority.
//! Installation administrators are trusted policy. Resource scope, attachment,
//! purpose and declarations are metadata and never establish an access grant.

#[cfg(test)]
mod declaration_tests;
mod build_lease;
mod declarations;
mod declare;
mod snapshot;
#[cfg(test)]
mod tests;

use crate::{
    application::{coordination::channel_store::ChannelStore, lease_announce, process_bindings::ProcessRuntimeConfig, workspace::WorkspaceApplication},
    auth::identity::{Action, Caller, ConnectionIdentity, Grant, PrincipalId, PrivateResource},
    domain::{
        address::Authorization,
        resource::{ResourceDescriptor, ResourceRef},
    },
    mcp::{
        catalog::{self, Declaration, Resource},
        transport::{ApplicationFuture, ApplicationPort},
    },
    ownership::{claim, resource as registry},
};
use rmcp::model::{CallToolResult, ContentBlock};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

pub struct ProcessResourceApplication {
    config: ProcessRuntimeConfig,
    build_book: PathBuf,
    /// Where a taken resource is announced; unit tests never write to the real mailbox.
    channels: Option<ChannelStore>,
}

impl ProcessResourceApplication {
    /// Loading policy does not initialize or rewrite storage markers or owners.
    pub fn new(config: ProcessRuntimeConfig) -> io::Result<Self> {
        config.validate()?;
        let channels = if cfg!(test) { None } else { ChannelStore::from_env() };
        Ok(Self { config, channels, build_book: build_lease::book_path() })
    }

    fn administrator(&self, identity: &ConnectionIdentity) -> io::Result<PrincipalId> {
        match identity.caller() {
            Caller::Principal(p) if self.config.authorizes_principal(&p.id) => Ok(p.id.clone()),
            _ => Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "resource policy does not authorize this principal",
            )),
        }
    }
}

impl ApplicationPort for ProcessResourceApplication {
    fn call<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            let catalog::Request::Resource(request) = request else {
                return None;
            };
            // The process application verifies execution ownership and handles Bind.
            if matches!(request, Resource::Bind { .. }) {
                return None;
            }
            use super::{lease_command, lease_queue::{self, Operation}};
            let observed_now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
            let now = observed_now.as_ref().copied().unwrap_or_default();
            // Declarations preserve clock errors; queue operations keep their
            // existing epoch fallback.
            let declaration_now = || {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|instant| instant.as_millis())
                    .map_err(|_| ())
            };
            let queue_op = match &request {
                Resource::Acquire {
                    resource_ref,
                    holder,
                    ttl,
                    info,
                    until,
                } => Some((
                    resource_ref,
                    lease_queue::acquire_op(holder, *ttl, info.as_ref(), until.as_deref(), now),
                )),
                Resource::Status { resource_ref: Some(resource_ref) } => Some((resource_ref, Operation::Status)),
                Resource::Cancel {
                    resource_ref,
                    queue_id,
                } => Some((resource_ref, Operation::Cancel(queue_id.clone()))),
                Resource::LeaseRelease {
                    resource_ref,
                    holder,
                    queue_id,
                } => Some((resource_ref, match queue_id {
                    Some(id) => Operation::ReleaseExact(holder.clone(), id.clone()),
                    None => Operation::Release(holder.clone()),
                })),
                Resource::Heartbeat {
                    resource_ref,
                    holder,
                } => Some((resource_ref, Operation::Heartbeat(holder.clone()))),
                _ => None,
            };
            if let Resource::Command { command, host, folder, repo, holder, ttl } = &request {
                if self.administrator(identity).is_err() {
                    return Some(CallToolResult::structured_error(json!({"code":"unauthorized"})));
                }
                let place = lease_command::Place { host, folder, repo: repo.as_deref(), own: &lease_queue::local_host() };
                let changed = lease_command::changes(command, place);
                let marked = lease_queue::mark(&lease_queue::directory(), &changed, holder, (host, folder), *ttl, now);
                return Some(CallToolResult::structured(marked));
            }
            if let Some((resource, op)) = queue_op {
                let dir = lease_queue::directory();
                return Some(if self.administrator(identity).is_err() {
                    CallToolResult::structured_error(
                        json!({"code":"unauthorized","files":lease_queue::files(&dir,&resource.0)}),
                    )
                } else {
                    let acquiring = matches!(op, Operation::Acquire(_));
                    let warning = match &request {
                        Resource::Acquire { until, .. } => lease_queue::hold::unusable(until.as_deref()),
                        _ => None,
                    };
                    let mut answer = lease_queue::apply(&dir, &resource.0, op, now.as_secs());
                    if acquiring {
                        answer = lease_announce::announce(self.channels.clone(), &resource.0, answer);
                        let caller = lease_announce::Caller {
                            session: identity.declared_session().map(str::to_owned),
                            mark: identity.caller_mark().map(str::to_owned),
                        };
                        answer = lease_announce::promise(self.channels.clone(), answer, caller);
                        if let Some(warning) = warning {
                            answer["warning"] = json!(warning);
                        }
                    }
                    CallToolResult::structured(answer)
                });
            }
            let principal = match self.administrator(identity) {
                Ok(p) => p,
                Err(e) => return Some(error_result(e)),
            };
            let result = match request {
                // Reached without a name only: one resource is answered above.
                Resource::Status { .. } => Ok(self.overview(&lease_queue::directory(), now.as_secs())),
                Resource::List {
                    scope,
                    kind,
                    cursor,
                } => (|| {
                    let mut resources =
                        registry::list(&self.config.resources, Authorization::Authorized)?;
                    resources.retain(|d| {
                        scope.as_ref().is_none_or(|s| d.scope() == s)
                            && kind.as_ref().is_none_or(|k| &d.kind == k)
                            && cursor
                                .as_ref()
                                .is_none_or(|c| d.resource_ref().0.as_str() > c.as_str())
                    });
                    const PAGE_SIZE: usize = 100;
                    let next_cursor = (resources.len() > PAGE_SIZE)
                        .then(|| resources[PAGE_SIZE - 1].resource_ref().0.clone());
                    resources.truncate(PAGE_SIZE);
                    let resources = resources
                        .into_iter()
                        .map(|d| self.snapshot(d, declaration_now))
                        .collect::<io::Result<Vec<_>>>()?;
                    Ok(json!({"resources":resources,"next_cursor":next_cursor}))
                })(),
                Resource::Get { resource_ref } => registry::get(
                    &self.config.resources,
                    &resource_ref,
                    Authorization::Authorized,
                )
                .and_then(|descriptor| self.snapshot(descriptor, declaration_now)),
                Resource::Declare {
                    resource_ref,
                    declaration,
                } => self.declare(&principal, &resource_ref, declaration, declaration_now),
                mutation => {
                    let resource_ref = match &mutation {
                        Resource::Register { resource_ref, .. }
                        | Resource::Update { resource_ref, .. }
                        | Resource::Claim { resource_ref, .. }
                        | Resource::Renew { resource_ref, .. }
                        | Resource::Release { resource_ref, .. } => resource_ref,
                        _ => return None,
                    };
                    // Exact grants follow the installed administrator decision,
                    // never the resource's supplied scope or attachment metadata.
                    let grants = [Action::Read, Action::Write]
                        .into_iter()
                        .map(|action| Grant {
                            principal: principal.clone(),
                            resource: PrivateResource::Resource(resource_ref.0.clone()),
                            action,
                        })
                        .collect();
                    return WorkspaceApplication::new(self.config.resources.clone(), grants)
                        .call(identity, catalog::Request::Resource(mutation))
                        .await;
                }
            };
            Some(match result {
                Ok(value) => CallToolResult::structured(value),
                Err(error) => error_result(error),
            })
        })
    }
}

fn error_result(error: io::Error) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(error.to_string())])
}
