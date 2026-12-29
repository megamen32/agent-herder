//! Serve one protected native owner profile over HTTP.
use axum::{
    Extension, Router,
    extract::Request,
    http::StatusCode,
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
mod caller;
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
mod owner_list;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod preflight;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod production;
use herder_http::{entry_guard,fleet_api,startup};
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
use caller::has_local_opencode_caller;

#[cfg(any(test,target_os = "linux", target_os = "macos"))]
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

#[cfg(all(test,any(target_os = "linux", target_os = "macos")))]
#[path = "../tests/owner_admission.rs"]
mod owner_admission;

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args_os().collect();
    if let [_, flag, root] = args.as_slice()
        && flag == "--check-windows-authority"
    {
        herder::store::verify_windows_bootstrap_authority(Path::new(root))?;
        println!("{}", serde_json::json!({
            "authority_binding_verified": true,
            "gate_lock_verified": true,
            "http_ready": false,
            "writer_ready": false
        }));
        return Ok(());
    }
    // Verified bootstrap is not runtime writer authorization. Until the
    // native ScopedAuthority and actual owner dispatch are wired, do not
    // bind a listener, create a new authority, or launch an adapter.
    Err("Windows trusted owner dispatch/writer is unavailable; --check-windows-authority verifies bootstrap only".into())
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn main() -> Result<(), &'static str> {
    Err("trusted owner profiles require Linux or macOS")
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    if herder::process::worker_cli::is_local_worker_invocation() {
        herder::process::worker_cli::worker_main();
        return Ok(());
    }
    // Before the runtime starts its threads.
    herder::process::arenas::limit_arenas();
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
    if let [_, flag] = raw_args.as_slice()
        && flag == "--hook"
    {
        let input = std::io::read_to_string(std::io::stdin().lock())?;
        println!("{}", herder::application::harness_hook::run(&input));
        return Ok(());
    }
    let arg_refs: Vec<&str> = raw_args.iter().map(String::as_str).collect();
    let startup::Options {
        addr,auth_config:config,web,insecure,profiles:profile_paths,
        profile_list,public_origin,issue_token,
    }=startup::Options::parse(&arg_refs)?;
    let auth_config_supplied=config.is_some();
    let mut cfg = match config {
        Some(path) => serde_json::from_slice(&std::fs::read(path)?)
            .map_err(|_| "invalid auth configuration")?,
        None => access::Config::None,
    };
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let address = listener.local_addr()?;
    if matches!(&cfg, access::Config::None) && !startup::permits_mode_none(address,insecure) {
        return Err("non-loopback mode none requires --insecure-no-auth".into());
    }
    let origin=startup::origin_for(public_origin.as_deref(),address)?;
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
        && startup::default_oauth(auth_config_supplied,&origin)
    {
        cfg = access::Config::OAuth {
            issuer: origin.clone(),
            resource: format!("{origin}/mcp"),
        };
    }
    let profiles = profile_paths
        .iter()
        .map(|path| local_owner::scoped_profile::open_http_owner(path))
        .collect::<Result<Vec<_>, _>>()?;
    let service_exec = matches!(&cfg, access::Config::OAuth { .. } | access::Config::Oidc(_));
    let (mut profiles, watch) =
        owner_list::start_profiles(profiles, &profile_paths, profile_list, service_exec);
    let owner = profiles
        .first()
        .ok_or("--trusted-owner-profile required")?
        .owner
        .clone();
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
    if profiles.len() == 1 && watch.is_none() {
        if ownership.embedded_opencode() {
            let live = local_owner::owner_multi::build_http(profiles).await?;
            let current = live.clone();
            let server = herder_http::primary::Primary::live(move || current.primary());
            let handler = live.clone();
            return serve_http(
                listener, address, origin, web, cfg, insecure, owner, Some(live),
                move || handler.primary(), server, Arc::new(Vec::new), ownership, oauth,
            ).await;
        }
        let profile = profiles.pop().ok_or("--trusted-owner-profile required")?;
        let (server, _callback_bindings) = local_owner::server(profile).await?;
        let server = Arc::new(server);
        let handler = server.clone();
        // A single profile is not growable: its readers stay empty.
        let no_readers: preflight::Readers = Arc::new(Vec::new);
        return serve_http(
            listener,
            address,
            origin,
            web,
            cfg,
            insecure,
            owner,
            None,
            move || handler.clone(),
            server.into(),
            no_readers,
            ownership,
            oauth.clone(),
        )
        .await;
    }

    let live = local_owner::owner_multi::build_http(profiles).await?;
    if let Some(options) = watch {
        local_owner::owner_refresh::run::start(live.clone(), options);
    }
    let current = live.clone();
    let server = herder_http::primary::Primary::live(move || current.primary());
    let readers = preflight::live_readers(live.clone());
    let handler = live.clone();
    serve_http(
        listener,
        address,
        origin,
        web,
        cfg,
        insecure,
        owner,
        Some(live),
        move || handler.server_handler(),
        server,
        readers,
        ownership,
        oauth,
    )
    .await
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
async fn serve_http<S: ServerHandler + 'static>(
    listener: tokio::net::TcpListener,
    address: SocketAddr,
    origin: String,
    web: Option<PathBuf>,
    cfg: access::Config,
    insecure: bool,
    owner: herder::local_owner::scoped_profile::OwnerProfile,
    live: Option<local_owner::owner_multi::LiveOwners>,
    make_handler: impl Fn() -> S + Send + Sync + 'static,
    server: herder_http::primary::Primary,
    readers: preflight::Readers,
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
    let service = StreamableHttpService::new(
        {
            // The owners are read anew for every request: a listed owner may join a running herder.
            let (node, instance, launched, readers) = (node.clone(), instance.clone(), sender.is_some(), readers.clone());
            move || Ok(neighbour_tools::Fleet::new(Arc::new(make_handler()), (&node, &instance), launched, &readers()))
        },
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
    meshd_service::serve(server.clone(), readers.clone());
    let fleet = Arc::new(fleet_api::Fleet {
        local_host: node.clone(),
        profile: instance,
        principal,
        sender,
        peers,
        local_peers: Some({ let readers = readers.clone(); Arc::new(move || preflight::local_peers(readers())) }),
    });
    #[cfg(unix)]
    let wake_owners = herder_http::mailbox::Owners::new((&node, &fleet.profile, &harness, server.clone()), readers.clone());
    let sources = preflight::live_sources(
        live.clone().map(preflight::live_readers).unwrap_or_else(|| readers.clone()),
        panel::Source::new(&fleet.profile, &node, &harness, server.now()),
    );
    let primary = fleet.peers[0].clone();
    let initial = ownership.bind(&primary, &readers(), live.as_ref(), false).await?;
    let (report, production) = tokio::sync::watch::channel(initial);
    let refresh_live = live.clone();
    let refresh_readers = readers.clone();
    let guard_sessions = entry_guard::guards_sessions(auth_mode, readers().len());
    let panel = panel::Panel {
        sources,
        server: server.clone(),
        harness: harness.clone(),
        host: node.clone(),
    };
    let mut routes = Router::new()
        .merge(panel::progress_routes(service.clone(), workflow_sso.clone()))
        .nest_service("/mcp", service)
        .merge(preflight::routes(fleet.clone(), readers, production))
        .merge(fleet_api::cabinet(fleet))
        .merge(operator::routes(
            home,
            node.clone(),
            server.clone(),
            harness,
        ).layer(axum::Extension(panel::SessionStopRead::new(panel.clone(),guard_sessions,workflow_sso.clone()))))
        .merge(panel::routes(
            panel,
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
            let check=entry_guard::check_origin(request.headers(),&middleware_host,&middleware_origin);
            let allowed=check.allowed();
            let rejected_origin=check.rejected_origin;
            let caller_node = caller_node.clone();
            let accepts_opencode_caller = allowed
                && request.headers().contains_key("x-opencode-session")
                && live.as_ref().map_or_else(
                    || owner.kind == "opencode",
                    |owners| owners.any_caller_owner(|kind, node, principal| {
                        has_local_opencode_caller(&owner, kind, node, principal)
                    }),
                );
            async move {
                if allowed {
                    let mut request = request;
                    if accepts_opencode_caller
                        && let Some(session)=entry_guard::opencode_session(request.headers()).map(str::to_owned)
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
                        auth_trace::RequestId::from_request(&request)
                            .origin_rejected(rejected_origin.as_deref())
                            .respond(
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
    ownership.activate()?;
    let mut drain = std::mem::take(&mut ownership.drain);
    let shutdown = async {
        tokio::pin!(shutdown);
        tokio::select! {
            biased;
            _ = &mut shutdown => {},
            _ = ownership.refresh(refresh_live, &primary, refresh_readers, report) => shutdown.await,
        }
        let _ = close.send(true);
        ownership.active_panels()
    };
    #[cfg(unix)]
    if let Some(store) = mailbox {
        herder::application::limit_resets::spawn(store.clone());
        herder::application::lease_turn::spawn(store.clone());
        herder_http::telegram_mirror::spawn(wake_owners.clone());
        herder_http::mailbox::spawn_waker(store, wake_owners);
    }
    herder::qlog!("herder-http: listening on {address}");
    let result = drain.serve(listener, app, shutdown, production::dismiss_runners).await;
    ownership.drain = drain;
    result?;
    Ok(())
}

