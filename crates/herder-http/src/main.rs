//! Serve one protected native owner profile over HTTP.
use axum::{
    Router,
    extract::Request,
    http::{StatusCode, header},
    middleware::{self, Next},
    response::IntoResponse,
};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use herder::local_owner;
mod access;
mod oidc;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod panel;
use herder_http::fleet_api;
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use std::{net::SocketAddr, path::PathBuf, sync::Arc};
use tower_http::services::ServeDir;

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn main() -> Result<(), &'static str> {
    Err("trusted owner profiles require Linux or macOS")
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut addr: SocketAddr = "127.0.0.1:8787".parse()?;
    let mut args = std::env::args().skip(1);
    let (mut profile, mut config, mut web, mut insecure) = (None, None, None, false);
    let mut public_origin = None;
    while let Some(flag) = args.next() {
        if flag == "--insecure-no-auth" {
            insecure = true;
            continue;
        }
        let value = args.next().ok_or("missing argument")?;
        match flag.as_str() {
            "--listen" => addr = value.parse()?,
            "--trusted-owner-profile" => profile = Some(PathBuf::from(value)),
            "--auth-config" => config = Some(value),
            "--web-root" => web = Some(PathBuf::from(value)),
            "--public-origin" => public_origin = Some(value),
            _ => return Err("unknown option".into()),
        }
    }
    let cfg = match config {
        Some(path) => serde_json::from_slice(&std::fs::read(path)?)
            .map_err(|_| "invalid auth configuration")?,
        None => access::Config::None,
    };
    let protect = access::prepare(cfg, addr, insecure)?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let address = listener.local_addr()?;
    let origin = match public_origin {
        Some(value) => oidc::endpoint(&value).map_err(|_| "invalid public origin")?,
        None => format!("http://{address}").parse()?,
    };
    if origin.path() != "/" {
        return Err("public origin must have an empty path".into());
    }
    let origin = origin.origin().ascii_serialization();
    let host = origin
        .split_once("://")
        .ok_or("invalid origin")?
        .1
        .to_owned();
    let profile = local_owner::scoped_profile::open_http_owner(
        &profile.ok_or("--trusted-owner-profile required")?,
    )?;
    let harness = profile.owner.kind.clone();
    let node = profile.owner.node.clone();
    let sender = profile.owner.caller_session.clone();
    let principal = profile.owner.principal.clone();
    let instance = profile.owner.instance.clone();
    let server = Arc::new(local_owner::server(profile).await?);
    let backend = server.clone();
    let service = StreamableHttpService::new(
        move || Ok(backend.clone()),
        Arc::new(LocalSessionManager::default()),
        StreamableHttpServerConfig::default()
            .with_legacy_session_mode(false)
            .with_json_response(true)
            .with_allowed_hosts([host.clone()])
            .with_allowed_origins([origin.clone()]),
    );
    let creator = server.clone();
    let target = instance.clone();
    let named_create: Box<dyn Fn(serde_json::Value) -> fleet_api::Reply + Send + Sync> = Box::new(
        move |input| {
            let creator = creator.clone();
            let target = target.clone();
            Box::pin(async move {
                use serde_json::json;
                let mut args = json!({"action":"named","instance_ref":target,"name":input["name"],"cwd":input["cwd"]});
                for (source, field) in [
                    ("model", "model"),
                    ("reasoningEffort", "reasoningEffort"),
                    ("serviceTier", "serviceTier"),
                ] {
                    if let Some(value) = input.get(source) {
                        args[field] = value.clone();
                    }
                }
                let request = herder::mcp::catalog::dispatch("create", args)
                    .map_err(|_| "invalid_request")?;
                let result = creator.panel_call(request).await.ok_or("unsupported")?;
                let row = result.structured_content.ok_or("missing_receipt")?;
                if row["effect"] == "none" {
                    return Ok(
                        json!({"inputId":input["inputId"],"state":"not_attempted","reason":row["code"],"retryable":false}),
                    );
                }
                Ok(
                    json!({"inputId":input["inputId"],"state":row["state"],"address":{"hostId":input["hostId"],"harness":input["harness"],"nativeSessionId":row["address"]["native_session_id"]},"launchCwd":row["launchCwd"],"retryable":false}),
                )
            })
        },
    );
    let native = server.clone();
    let peers = vec![fleet_api::Peer {
        host: node.clone(),
        instance: instance.clone(),
        harness: harness.clone(),
        named_create: Some(named_create),
        call: Box::new(move |name, args| {
            let native = native.clone();
            Box::pin(async move {
                let request =
                    herder::mcp::catalog::dispatch(name, args).map_err(|_| "invalid_request")?;
                let result = native.panel_call(request).await.ok_or("unsupported")?;
                if result.is_error == Some(true) {
                    return Err("fleet_owner_refused");
                }
                result.structured_content.ok_or("fleet_invalid_response")
            })
        }),
    }];
    let fleet = Arc::new(fleet_api::Fleet {
        local_host: node.clone(),
        profile: instance,
        principal,
        sender,
        peers,
    });
    let mut routes = Router::new()
        .nest_service("/mcp", service)
        .merge(fleet_api::cabinet(fleet))
        .merge(panel::routes(panel::Panel {
            server,
            harness,
            host: node,
        }));
    if let Some(root) = web {
        if !root.join("index.html").is_file() {
            return Err("web root must contain built index.html".into());
        }
        routes = routes.fallback_service(ServeDir::new(root));
    }
    let app = protect(routes).layer(middleware::from_fn(move |request: Request, next: Next| {
        let allowed = request
            .headers()
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|s| s.eq_ignore_ascii_case(&host))
            && request
                .headers()
                .get_all(header::ORIGIN)
                .iter()
                .all(|s| s == origin.as_str());
        async move {
            if allowed {
                next.run(request).await
            } else {
                StatusCode::FORBIDDEN.into_response()
            }
        }
    }));
    eprintln!("herder-http: listening on {address}");
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await?;
    Ok(())
}
