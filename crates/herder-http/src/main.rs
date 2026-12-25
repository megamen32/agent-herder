//! Serve one protected native owner profile over HTTP.
use axum::{
    Extension, Router,
    extract::Request,
    http::{StatusCode, header},
    middleware::{self, Next},
    response::IntoResponse,
};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use herder::local_owner;
mod access;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod adapter_profile;
mod auth_trace;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod drain;
mod hooks;
mod oauth;
mod oidc;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod operator;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod panel;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod preflight;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod production;
use herder_http::fleet_api;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use herder::mcp::catalog_watch::Closing;
#[cfg(unix)]
mod meshd_service;
#[cfg(unix)]
mod neighbour_tools;
use rmcp::ServerHandler;
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::{
    fs::OpenOptions,
    io::Write,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
};
use tower_http::services::ServeDir;

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn sso_owner_subject(principal: &str, configured: Option<String>) -> String {
    configured.unwrap_or_else(|| principal.to_owned())
}

#[cfg(test)]
mod sso_owner_tests {
    #[test]
    fn configured_or_principal() {
        assert_eq!(
            super::sso_owner_subject("local-owner", Some("roomhacker".into())),
            "roomhacker"
        );
        assert_eq!(super::sso_owner_subject("local-owner", None), "local-owner");
    }
}

#[cfg(test)]
#[path = "../tests/owner_admission.rs"]
mod owner_admission;

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn main() -> Result<(), &'static str> {
    Err("trusted owner profiles require Linux or macOS")
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    if herder::process::worker_cli::is_local_worker_invocation() {
        herder::process::worker_cli::worker_main();
        return Ok(());
    }
    let mut ownership = production::Ownership::default();
    // Drop the runtime (including blocking native calls) before releasing leases.
    let runtime = tokio::runtime::Runtime::new()?;
    let result = runtime.block_on(run(&mut ownership));
    ownership.drain.phase("runtime");
    drop(runtime);
    ownership.drain.phase("owner cleanup");
    ownership.finish()?;
    result
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn run(ownership: &mut production::Ownership) -> Result<(), Box<dyn std::error::Error>> {
    let mut addr: SocketAddr = "127.0.0.1:8787".parse()?;
    let raw_args: Vec<String> = std::env::args().collect();
    if let [_, flag, path] = raw_args.as_slice()
        && matches!(
            flag.as_str(),
            "--isolated-adapter-profile" | "--production-adapter-profile"
        )
    {
        return Ok(
            adapter_profile::serve(Path::new(path), flag == "--production-adapter-profile").await?,
        );
    }
    if let [_, flag, path] = raw_args.as_slice()
        && flag == "--check-workflow-store"
    {
        herder::workflows::WorkflowRepository::check_store(Path::new(path))?;
        return Ok(());
    }
    if raw_args.len() == 2 && raw_args[1] == "--named-lease" {
        let request: herder::application::lease_queue::CompatibilityRequest =
            serde_json::from_reader(std::io::stdin().lock())?;
        println!("{}", herder::application::lease_announce::named_lease(request));
        return Ok(());
    }
    let arg_refs: Vec<&str> = raw_args.iter().map(String::as_str).collect();
    let mut args = raw_args.iter().skip(1);
    let (mut config, mut web, mut insecure) = (None, None, false);
    let mut public_origin = None;
    let mut issue_token = None;
    while let Some(flag) = args.next() {
        if flag == "--insecure-no-auth" {
            insecure = true;
            continue;
        }
        let value = args.next().ok_or("missing argument")?.clone();
        match flag.as_str() {
            "--listen" => addr = value.parse()?,
            "--trusted-owner-profile" => {}
            "--auth-config" => config = Some(value),
            "--web-root" => web = Some(PathBuf::from(value)),
            "--public-origin" => public_origin = Some(value),
            "--issue-oauth-token" => issue_token = Some(PathBuf::from(value)),
            _ => return Err("unknown option".into()),
        }
    }
    let auth_config_supplied = config.is_some();
    if issue_token.is_some() {
        if auth_config_supplied {
            return Err("--issue-oauth-token cannot be combined with --auth-config".into());
        }
        if public_origin
            .as_deref()
            .is_none_or(|value| !value.starts_with("https://"))
        {
            return Err("--issue-oauth-token requires an HTTPS --public-origin".into());
        }
        addr = "127.0.0.1:0".parse()?;
    }
    let mut cfg = match config {
        Some(path) => serde_json::from_slice(&std::fs::read(path)?)
            .map_err(|_| "invalid auth configuration")?,
        None => access::Config::None,
    };
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let address = listener.local_addr()?;
    if matches!(&cfg, access::Config::None) && !address.ip().is_loopback() && !insecure {
        return Err("non-loopback mode none requires --insecure-no-auth".into());
    }
    let profile_paths = herder_http::profile_paths(&arg_refs)?;
    let origin = match public_origin {
        Some(value) => oidc::endpoint(&value).map_err(|_| "invalid public origin")?,
        None => format!("http://{address}").parse()?,
    };
    if origin.path() != "/" {
        return Err("public origin must have an empty path".into());
    }
    let origin = origin.origin().ascii_serialization();
    let mut oauth = oauth::OAuthService::new(
        std::env::var_os("AGENT_HERDER_OAUTH_STATE")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                std::env::home_dir()
                    .unwrap()
                    .join(".agent-herder/oauth.json")
            }),
        origin.clone(),
        format!("{origin}/mcp"),
    );
    // The previous server's public registrations belong only to this issuer and owner store.
    if origin == "https://agent.bezrabotnyi.com"
        && !auth_config_supplied
        && std::env::var_os("AGENT_HERDER_OAUTH_STATE").is_none()
    {
        oauth.legacy_registry = std::env::home_dir()
            .map(|home| home.join(".local/state/agent-herder/settings/mcp-oauth-tokens.json"));
    }
    let oauth = Arc::new(oauth);
    if matches!(cfg, access::Config::None)
        && !auth_config_supplied
        && origin.starts_with("https://")
    {
        cfg = access::Config::OAuth {
            issuer: origin.clone(),
            resource: format!("{origin}/mcp"),
        };
    }
    let mut profiles = profile_paths
        .iter()
        .map(|path| local_owner::scoped_profile::open_http_owner(path))
        .collect::<Result<Vec<_>, _>>()?;
    let owner = profiles
        .first()
        .ok_or("--trusted-owner-profile required")?
        .owner
        .clone();
    let accepts_opencode_caller =
        has_local_opencode_caller(&owner, profiles.iter().map(|profile| &profile.owner));
    oauth
        .set_owner_subject(sso_owner_subject(
            &owner.principal,
            std::env::var("AGENT_HERDER_SSO_OWNER").ok(),
        ))
        .await;
    if let Some(path) = issue_token {
        let token = oauth.issue_local_token(&owner.principal).await?;
        write_token_file(&path, &token)?;
        println!("OAuth token written to {}", path.display());
        return Ok(());
    }
    if matches!(&cfg, access::Config::OAuth { .. } | access::Config::Oidc(_)) {
        for profile in &mut profiles {
            profile.enable_service_account_exec();
        }
    }
    ownership.claim(&mut profiles)?;
    let owner = profiles[0].owner.clone();
    if profiles.len() == 1 {
        let profile = profiles.pop().ok_or("--trusted-owner-profile required")?;
        let (server, _callback_bindings) = local_owner::server(profile).await?;
        let server = Arc::new(server);
        return serve_http(
            listener,
            address,
            origin,
            web,
            cfg,
            insecure,
            owner,
            accepts_opencode_caller,
            server.clone(),
            server,
            vec![],
            ownership,
            oauth.clone(),
        )
        .await;
    }

    let (handler, server, readers) = local_owner::owner_multi::build_http(profiles).await?;
    serve_http(
        listener,
        address,
        origin,
        web,
        cfg,
        insecure,
        owner,
        accepts_opencode_caller,
        handler,
        server,
        readers,
        ownership,
        oauth,
    )
    .await
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn has_local_opencode_caller<'a>(
    owner: &local_owner::scoped_profile::OwnerProfile,
    profiles: impl IntoIterator<Item = &'a local_owner::scoped_profile::OwnerProfile>,
) -> bool {
    // The header carries a session ID only, so it cannot select a remote node or owner.
    profiles.into_iter().any(|binding| {
        binding.kind == "opencode"
            && binding.node == owner.node
            && binding.principal == owner.principal
    })
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod caller_profile_tests {
    use super::{has_local_opencode_caller, local_owner::scoped_profile::OwnerProfile};

    fn profile(kind: &str, node: &str, principal: &str) -> OwnerProfile {
        serde_json::from_value(serde_json::json!({
            "kind": kind, "node": node, "principal": principal, "instance": kind,
            "executable": "/fixture/runner", "code_home": "/fixture", "cwd": "/fixture"
        }))
        .unwrap()
    }

    #[test]
    fn owner_request_limit_defaults_and_clamps_invalid_values() {
        use serde_json::json;
        let mut profile = json!({"kind":"codex","node":"local","principal":"owner","instance":"codex",
            "executable":"/fixture/runner","code_home":"/fixture","cwd":"/fixture"});
        assert_eq!(
            serde_json::from_value::<OwnerProfile>(profile.clone())
                .unwrap()
                .request_limit,
            8
        );
        profile["request_limit"] = json!(2);
        assert_eq!(
            serde_json::from_value::<OwnerProfile>(profile.clone())
                .unwrap()
                .request_limit,
            2
        );
        for (value, expected) in [
            (json!(0), 8),
            (json!(9), 9),
            (json!(999), 64),
            (json!("4"), 8),
            (json!(-1), 8),
            (json!(null), 8),
        ] {
            profile["request_limit"] = value;
            assert_eq!(
                serde_json::from_value::<OwnerProfile>(profile.clone())
                    .unwrap()
                    .request_limit,
                expected
            );
        }
    }

    #[test]
    fn codex_primary_uses_only_the_same_owner_and_node_opencode_binding() {
        let codex = profile("codex", "local", "owner");
        let zcode = profile("zcode", "local", "owner");
        let chatgpt = profile("chatgpt", "local", "owner");
        let remote = profile("opencode", "remote", "owner");
        let other_owner = profile("opencode", "local", "other");
        let opencode = profile("opencode", "local", "owner");

        assert!(!has_local_opencode_caller(
            &codex,
            [&codex, &zcode, &chatgpt]
        ));
        assert!(!has_local_opencode_caller(
            &codex,
            [&codex, &remote, &other_owner]
        ));
        assert!(has_local_opencode_caller(
            &codex,
            [&codex, &zcode, &chatgpt, &opencode]
        ));
        assert!(has_local_opencode_caller(&opencode, [&opencode]));
    }
}

#[cfg(unix)]
fn write_token_file(path: &Path, token: &str) -> Result<(), Box<dyn std::error::Error>> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true).mode(0o600);
    let mut file = options.open(path)?;
    file.write_all(token.as_bytes())?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[expect(
    clippy::too_many_arguments,
    reason = "HTTP composition boundary keeps independently owned services explicit"
)]
async fn serve_http<H: ServerHandler + 'static>(
    listener: tokio::net::TcpListener,
    address: SocketAddr,
    origin: String,
    web: Option<PathBuf>,
    cfg: access::Config,
    insecure: bool,
    owner: herder::local_owner::scoped_profile::OwnerProfile,
    accepts_opencode_caller: bool,
    backend: Arc<H>,
    server: Arc<herder::application::scoped_stop::mcp_task_server::ScopedTaskServer>,
    readers: Vec<preflight::Reader>,
    ownership: &mut production::Ownership,
    oauth: Arc<oauth::OAuthService>,
) -> Result<(), Box<dyn std::error::Error>> {
    let auth_mode = cfg.mode();
    let workflow_sso = matches!(auth_mode, "oauth" | "none").then(|| oauth.clone());
    let protect = access::prepare(cfg, address, insecure, oauth.clone())?;
    let host = origin
        .split_once("://")
        .ok_or("invalid origin")?
        .1
        .to_owned();
    let middleware_host = host.clone();
    let middleware_origin = origin.clone();
    let harness = owner.kind.clone();
    let node = owner.node.clone();
    let caller_node = node.clone();
    let sender = owner.caller_session.clone();
    let principal = owner.principal.clone();
    let instance = owner.instance.clone();
    let peer_profiles = owner.fleet_peers.clone();
    #[cfg(unix)]
    let backend = Arc::new(neighbour_tools::Fleet::new(backend, (&node, &instance), sender.is_some(), &readers));
    let service = StreamableHttpService::new(
        move || Ok(backend.clone()),
        Arc::new(LocalSessionManager::default()),
        StreamableHttpServerConfig::default()
            .with_legacy_session_mode(false)
            .with_json_response(true)
            .with_allowed_hosts([host])
            .with_allowed_origins([origin.clone()]),
    );
    let home = std::env::home_dir().ok_or("owner home directory unavailable")?;
    let native = server.clone();
    let mut peers = vec![Arc::new(fleet_api::Peer {
        host: node.clone(),
        instance: instance.clone(),
        harness: harness.clone(),

        call: Box::new(move |name, args| {
            let native = native.clone();
            Box::pin(async move {
                let request =
                    herder::mcp::catalog::dispatch(name, args).map_err(|_| "invalid_request")?;
                let result = native.panel_call(request).await.ok_or("unsupported")?;
                if result.is_error == Some(true) && name != "session_create" {
                    return Err("fleet_owner_refused");
                }
                result.structured_content.ok_or("fleet_invalid_response")
            })
        }),
    })];
    for peer in peer_profiles {
        peers.push(Arc::new(fleet_api::Peer::configured(peer)));
    }
    #[cfg(unix)]
    herder::application::fleet::meshd::neighbours::start(&node);
    #[cfg(unix)]
    meshd_service::serve(server.clone(), &readers);
    let fleet = Arc::new(fleet_api::Fleet {
        local_host: node.clone(),
        profile: instance,
        principal,
        sender,
        peers,
    });
    #[cfg(unix)]
    let wake_owners = herder_http::mailbox::Owners::new((&node, &fleet.profile, &harness, server.clone()), &readers);
    let sources = if readers.is_empty() {
        vec![panel::Source::new(&fleet.profile, &node, &harness, server.clone())]
    } else {
        readers.iter().map(|(host, id, kind, reader)| {
            panel::Source::new(id, host, kind, Arc::new(reader.clone()))
        }).collect()
    };
    let production = ownership.bind(&fleet.peers[0], &readers).await?;
    let guard_sessions = auth_mode == "oauth" || (auth_mode == "none" && sources.len() > 1);
    let mut routes = Router::new()
        .nest_service("/mcp", service)
        .merge(preflight::routes(fleet.clone(), readers, production))
        .merge(fleet_api::cabinet(fleet))
        .merge(operator::routes(
            home,
            node.clone(),
            server.clone(),
            harness.clone(),
        ))
        .merge(panel::routes(
            panel::Panel {
                sources: Arc::new(sources),
                server: server.clone(),
                harness,
                host: node,
            },
            workflow_sso,
            guard_sessions,
            auth_mode == "oauth",
        ));
    if let Some(root) = web {
        if !root.join("index.html").is_file() {
            return Err("web root must contain built index.html".into());
        }
        routes = routes.fallback_service(ServeDir::new(root));
    }
    let protected =
        protect(routes).layer(middleware::from_fn(move |request: Request, next: Next| {
            let allowed = request
                .headers()
                .get(header::HOST)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|s| s.eq_ignore_ascii_case(&middleware_host))
                && request
                    .headers()
                    .get_all(header::ORIGIN)
                    .iter()
                    .all(|s| s == middleware_origin.as_str());
            let caller_node = caller_node.clone();
            async move {
                if allowed {
                    let mut request = request;
                    if accepts_opencode_caller
                        && let Some(session) = request
                            .headers()
                            .get("x-opencode-session")
                            .and_then(|value| value.to_str().ok())
                            .map(str::to_owned)
                        && !session.is_empty()
                        && session.len() <= 128
                        && !session.chars().any(char::is_control)
                    {
                        request.extensions_mut().insert(
                            herder::mcp::transport::OpenCodeCallerSession(
                                herder::mcp::catalog::DeliveryPeer {
                                    host_id: caller_node.clone(),
                                    harness: "opencode".into(),
                                    native_session_id: session,
                                },
                            ),
                        );
                    }
                    let trace = (auth_mode == "none" && request.uri().path() == "/mcp")
                        .then(|| auth_trace::RequestId::from_request(&request));
                    let response = next.run(request).await;
                    match trace {
                        Some(id) => id.respond(
                            auth_mode,
                            ("mcp_entry", "/mcp"),
                            "auth_not_required",
                            None,
                            response,
                        ),
                        None => response,
                    }
                } else {
                    let response = StatusCode::FORBIDDEN.into_response();
                    if request.uri().path() == "/mcp" {
                        auth_trace::RequestId::from_request(&request).respond(
                            auth_mode,
                            ("mcp_entry", "/mcp"),
                            "host_or_origin_rejected",
                            None,
                            response,
                        )
                    } else {
                        response
                    }
                }
            }
        }));
    let protected = if address.ip().is_loopback() {
        protected.route(
            "/health",
            axum::routing::get(|| async { axum::Json(serde_json::json!({"ok":true})) }),
        )
    } else {
        protected
    };
    // Mailbox links carry their own key, so they stay outside owner sign-in.
    #[cfg(unix)]
    let mailbox = herder::application::coordination::channel_store::ChannelStore::from_env();
    #[cfg(unix)]
    let protected = match mailbox.clone() {
        Some(store) => protected.merge(herder_http::mailbox::router(store)),
        None => protected,
    };
    // Clients that watch the tool list keep a request open: it ends with the signal.
    let (close, closing) = tokio::sync::watch::channel(false);
    let app = protected
        .merge(oauth.routes())
        .merge(hooks::router(hooks::HookState {
            server,
            github_secret_file: std::env::var_os("AGENT_HERDER_GITHUB_WEBHOOK_SECRET_FILE")
                .map(PathBuf::from),
            coderabbit: std::env::var_os("AGENT_HERDER_CODERABBIT_CONFIG_FILE")
                .map(|path| hooks::CodeRabbit::open(&PathBuf::from(path)))
                .transpose()?
                .map(Arc::new),
        }))
        .layer(Extension(Closing(closing)))
        .layer(middleware::from_fn(auth_trace::request_id));
    let shutdown = production::shutdown(ownership.enabled())?;
    let shutdown = async move {
        shutdown.await;
        let _ = close.send(true);
    };
    ownership.activate()?;
    #[cfg(unix)]
    if let Some(store) = mailbox {
        herder::application::limit_resets::spawn(store.clone());
        herder::application::lease_turn::spawn(store.clone());
        herder_http::mailbox::spawn_waker(store, wake_owners);
    }
    herder::qlog!("herder-http: listening on {address}");
    ownership.drain.serve(listener, app, shutdown).await?;
    Ok(())
}

