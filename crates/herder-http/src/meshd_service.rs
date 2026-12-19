//! The owner's inbound side of meshd.
use std::{path::PathBuf, sync::Arc};

/// Makes this owner reachable by its meshd roster key: meshd maps
/// `[services] herder = <socket>` to `AGENT_HERDER_MESHD_SERVICE_SOCKET`.
pub(crate) fn serve(native: Arc<herder::application::scoped_stop::mcp_task_server::ScopedTaskServer>) {
    use herder::application::fleet::meshd::{service, wire};
    let Some(path) = std::env::var_os("AGENT_HERDER_MESHD_SERVICE_SOCKET").map(PathBuf::from) else {
        return;
    };
    let listener = match service::bind(&path) {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("[agent-herder] warning: meshd service socket {} unavailable ({error}); peers fall back to their explicit routes", path.display());
            return;
        }
    };
    let allowed = wire::parse_allowed(std::env::var("AGENT_HERDER_MESHD_ALLOWED_PEERS").ok().as_deref());
    let dispatch: service::Dispatch = Arc::new(move |tool, args| {
        let native = native.clone();
        Box::pin(async move {
            if tool == crate::operator::LEASE_TOOL {
                // Answered only where s21-lease is installed (server-100).
                return tokio::task::spawn_blocking(crate::operator::local_lease_status)
                    .await
                    .ok()
                    .flatten()
                    .ok_or("unsupported");
            }
            let request = herder::mcp::catalog::dispatch(&tool, args).map_err(|_| "invalid_request")?;
            let result = native.panel_call(request).await.ok_or("unsupported")?;
            if result.is_error == Some(true) && tool != "session_create" {
                return Err("fleet_owner_refused");
            }
            result.structured_content.ok_or("fleet_invalid_response")
        })
    });
    eprintln!("[agent-herder] meshd service listening on {}", path.display());
    tokio::spawn(service::serve(listener, allowed, dispatch));
}
