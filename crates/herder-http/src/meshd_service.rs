//! The owner's inbound side of meshd.
use futures_util::{future::join_all, FutureExt};
use herder_http::primary::Primary;
use herder::{
    application::{
        coordination::mailbox_home,
        fleet::meshd::{
            fanout::{self, Route},
            fit, service, wire,
        },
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

/// How long one instance may take. The neighbour reads sessions in the
/// background and asks again, so a slow harness must not lose its chats.
fn patience(tool: &str) -> Duration {
    Duration::from_secs(if tool == "session_list" { 10 } else { 2 })
}

async fn listing(
    call: &service::Dispatch,
    tool: &str,
    args: serde_json::Value,
) -> Result<serde_json::Value, &'static str> {
    let request = AssertUnwindSafe(async { call(tool.to_owned(), args).await }).catch_unwind();
    tokio::time::timeout(patience(tool), request)
        .await
        .map(|r| r.unwrap_or(Err("owner_failed")))
        .unwrap_or(Err("owner_deadline"))
}

/// One page of a listing of these owners that fits a meshd reply.
async fn gather(owners: &[&Owner], tool: &str, args: &serde_json::Value) -> Result<serde_json::Value, &'static str> {
    let targets = fanout::plan(tool, args, owners.iter().map(|o| o.instance.as_str()))?;
    let replies = join_all(targets.into_iter().map(|(index, position)| {
        let owner = owners[index];
        let args = fanout::owner_args(tool, position.request(args.clone()), &owner.instance, &owner.node);
        async move {
            let reply = listing(&owner.call, tool, args).await.map(|reply| fanout::named(reply, &owner.instance, &owner.node));
            (owner.instance.as_str(), position, reply)
        }
    }))
    .await;
    fanout::bounded(tool, replies)
}

/// The owners as they are now, read for each call so an owner added at runtime takes part at once.
fn owners_of(readers: &[crate::preflight::Reader]) -> Vec<Owner> {
    readers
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
                call: panel(server.clone().into()),
                knows: Arc::new(move |session| server.knows_session(&instance, session)),
            }
        })
        .collect()
}

/// `owners` is read for each call, so an owner added at runtime takes part at once.
fn compose(
    owners: impl Fn() -> Arc<Vec<Owner>> + Send + Sync + 'static,
    primary: service::Dispatch,
) -> service::Dispatch {
    let owners: Arc<dyn Fn() -> Arc<Vec<Owner>> + Send + Sync> = Arc::new(owners);
    Arc::new(move |tool, args| {
        let owners_now = owners.clone();
        let primary = primary.clone();
        Box::pin(async move {
            if tool == crate::operator::LEASE_TOOL {
                return tokio::task::spawn_blocking(crate::operator::local_lease_status)
                    .await
                    .ok()
                    .flatten()
                    .ok_or("unsupported");
            }
            let owners = owners_now();
            let index = match fanout::route(&tool, &args) {
                Route::All if !owners.is_empty() => return gather(&owners.iter().collect::<Vec<_>>(), &tool, &args).await,
                Route::Instance(id) => {
                    let index = fanout::unique(owners.iter().map(|o| Some(o.instance == id)));
                    // A native page may not fit one reply, so it is cut like a merged one.
                    if let Some(index) = index.filter(|_| tool == "session_list") {
                        return gather(&[&owners[index]], &tool, &args).await;
                    }
                    index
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
            let history = tool == "session_messages";
            let value = call(tool, args).await?;
            Ok(if history { fit::messages(value) } else { value })
        })
    })
}

/// Makes this owner reachable by its meshd roster key: meshd maps
/// `[services] herder = <socket>` to `AGENT_HERDER_MESHD_SERVICE_SOCKET`.
pub(crate) fn serve(native: Primary, readers: crate::preflight::Readers) -> bool {
    let Some(path) = std::env::var_os("AGENT_HERDER_MESHD_SERVICE_SOCKET").map(PathBuf::from)
    else {
        return false;
    };
    let listener = match service::bind(&path) {
        Ok(listener) => listener,
        Err(error) => {
            herder::qlog!("[agent-herder] warning: meshd service socket {} unavailable ({error}); peers fall back to their explicit routes", path.display());
            return false;
        }
    };
    let allowed = wire::parse_allowed(
        std::env::var("AGENT_HERDER_MESHD_ALLOWED_PEERS")
            .ok()
            .as_deref(),
    );
    let dispatch = compose(move || Arc::new(owners_of(&readers())), panel(native));
    herder::qlog!(
        "[agent-herder] meshd service listening on {}",
        path.display()
    );
    tokio::spawn(service::serve(listener, allowed, dispatch));
    true
}

fn panel(native: Primary) -> service::Dispatch {
    Arc::new(move |tool, args| {
        let native = native.clone();
        Box::pin(async move {
            let request =
                herder::mcp::catalog::dispatch(&tool, args).map_err(|_| "invalid_request")?;
            let result = native.panel_call(request).await.ok_or("unsupported")?;
            if result.is_error == Some(true) && tool != "session_create" {
                return mailbox_home::seal(&tool, result.structured_content.as_ref())
                    .ok_or("fleet_owner_refused");
            }
            result.structured_content.ok_or("fleet_invalid_response")
        })
    })
}
