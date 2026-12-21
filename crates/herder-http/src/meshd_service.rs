//! The owner's inbound side of meshd.
use futures_util::{future::join_all, FutureExt};
use herder::{
    application::{
        fleet::meshd::{
            fanout::{self, Route},
            service, wire,
        },
        scoped_stop::mcp_task_server::ScopedTaskServer,
    },
    domain::address::{InstanceRef, NodeRef},
};
use std::{panic::AssertUnwindSafe, time::Duration};
use std::{path::PathBuf, sync::Arc};

#[cfg(test)]
mod tests;

type SessionLookup = Arc<dyn Fn(&str) -> Option<bool> + Send + Sync>;

struct Owner {
    node: String,
    instance: String,
    call: service::Dispatch,
    knows: SessionLookup,
}

async fn listing(
    call: &service::Dispatch,
    tool: &str,
    mut args: serde_json::Value,
) -> Result<serde_json::Value, &'static str> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let mut pages = fanout::Pages::default();
    loop {
        let reply = if tokio::time::Instant::now() >= deadline {
            Err("owner_deadline")
        } else {
            let request = AssertUnwindSafe(async { call(tool.to_owned(), args.clone()).await })
                .catch_unwind();
            tokio::time::timeout_at(deadline, request)
                .await
                .map(|r| r.unwrap_or(Err("owner_failed")))
                .unwrap_or(Err("owner_deadline"))
        };
        match pages.accept(reply) {
            fanout::Page::Done(result) => return result,
            fanout::Page::Next(state, cursor) => {
                pages = state;
                args["cursor"] = cursor.into();
            }
        }
    }
}

fn compose(owners: Vec<Owner>, primary: service::Dispatch) -> service::Dispatch {
    let owners = Arc::new(owners);
    Arc::new(move |tool, args| {
        let owners = owners.clone();
        let primary = primary.clone();
        Box::pin(async move {
            if tool == crate::operator::LEASE_TOOL {
                return tokio::task::spawn_blocking(crate::operator::local_lease_status)
                    .await
                    .ok()
                    .flatten()
                    .ok_or("unsupported");
            }
            let index = match fanout::route(&tool, &args) {
                Route::All if !owners.is_empty() => {
                    let replies = join_all(owners.iter().map(|owner| {
                        let args =
                            fanout::owner_args(&tool, args.clone(), &owner.instance, &owner.node);
                        let tool = &tool;
                        async move {
                            let reply = listing(&owner.call, tool, args).await;
                            (owner.instance.as_str(), reply)
                        }
                    }))
                    .await;
                    return Ok(fanout::merge(replies));
                }
                Route::Instance(id) => {
                    fanout::unique(owners.iter().map(|o| Some(o.instance == id)))
                }
                Route::Session(id) => {
                    let readers = owners.clone();
                    let id = id.to_owned();
                    tokio::task::spawn_blocking(move || {
                        fanout::unique(readers.iter().map(|o| (o.knows)(&id)))
                    })
                    .await
                    .ok()
                    .flatten()
                }
                _ => None,
            };
            let call = index.map(|i| &owners[i].call).unwrap_or(&primary);
            call(tool, args).await
        })
    })
}

/// Makes this owner reachable by its meshd roster key: meshd maps
/// `[services] herder = <socket>` to `AGENT_HERDER_MESHD_SERVICE_SOCKET`.
pub(crate) fn serve(native: Arc<ScopedTaskServer>, readers: &[crate::preflight::Reader]) {
    let Some(path) = std::env::var_os("AGENT_HERDER_MESHD_SERVICE_SOCKET").map(PathBuf::from)
    else {
        return;
    };
    let listener = match service::bind(&path) {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("[agent-herder] warning: meshd service socket {} unavailable ({error}); peers fall back to their explicit routes", path.display());
            return;
        }
    };
    let allowed = wire::parse_allowed(
        std::env::var("AGENT_HERDER_MESHD_ALLOWED_PEERS")
            .ok()
            .as_deref(),
    );
    let owners = readers
        .iter()
        .map(|(node, id, _, server)| {
            let instance = InstanceRef {
                node: NodeRef(node.clone()),
                instance_id: id.clone(),
            };
            let server = Arc::new(server.clone());
            Owner {
                node: node.clone(),
                instance: id.clone(),
                call: panel(server.clone()),
                knows: Arc::new(move |session| server.knows_session(&instance, session)),
            }
        })
        .collect();
    let dispatch = compose(owners, panel(native));
    eprintln!(
        "[agent-herder] meshd service listening on {}",
        path.display()
    );
    tokio::spawn(service::serve(listener, allowed, dispatch));
}

fn panel(native: Arc<ScopedTaskServer>) -> service::Dispatch {
    Arc::new(move |tool, args| {
        let native = native.clone();
        Box::pin(async move {
            let request =
                herder::mcp::catalog::dispatch(&tool, args).map_err(|_| "invalid_request")?;
            let result = native.panel_call(request).await.ok_or("unsupported")?;
            if result.is_error == Some(true) && tool != "session_create" {
                return Err("fleet_owner_refused");
            }
            result.structured_content.ok_or("fleet_invalid_response")
        })
    })
}
