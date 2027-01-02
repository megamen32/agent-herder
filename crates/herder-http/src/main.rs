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
mod browser_cache_identity;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod caller;
#[cfg(target_os = "linux")]
mod cleanup_paths;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod cron_watch;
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
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod public_ingress;
use herder_http::fleet_api;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use herder::mcp::catalog_watch::Closing;
#[cfg(unix)]
mod meshd_service;
#[cfg(unix)]
mod neighbour_tools;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod mail_event_stream;
use rmcp::ServerHandler;
use rmcp::transport::streamable_http_server::{
    StreamableHttpService, session::local::LocalSessionManager,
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
use tower_http::services::{ServeDir, ServeFile};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use caller::has_local_opencode_caller;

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
    if let Some(result) = herder::application::coordination::memory_cli::run(std::env::args_os().skip(1)) {
        return Ok(result?);
    }
    if let Some(result) = herder::cli::orphan_files::run(std::env::args_os().skip(1)) {
        return Ok(result?);
    }
    #[cfg(target_os = "linux")]
    if cleanup_paths::handle(std::env::args_os().nth(1).as_deref())? {
        return Ok(());
    }
    // Before the runtime starts its threads.
    herder::process::arenas::limit_arenas();
    let mut ownership = production::Ownership::default();
    // Drop the runtime (including blocking native calls) before releasing leases.
    let runtime = tokio::runtime::Runtime::new()?;
    let result = runtime.block_on(run(&mut ownership, std::env::args().collect()));
    ownership.drain.phase("runtime");
    drop(runtime);
    ownership.drain.phase("owner cleanup");
    ownership.finish()?;
    result
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn run(ownership: &mut production::Ownership, raw_args: Vec<String>) -> Result<(), Box<dyn std::error::Error>> {
    let mut addr: SocketAddr = "127.0.0.1:8787".parse()?;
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
    if let [_, flag, path, scope] = raw_args.as_slice()
        && flag == "--watch-workflow-cron"
    {
        return cron_watch::run(Path::new(path), scope).await;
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
    if herder::adapters::hook_profiles::cli::handle(&raw_args).await? {
        return Ok(());
    }
    if raw_args.len() == 2 && raw_args[1] == "--skill-review-step" {
        let input = serde_json::from_reader(std::io::stdin().lock())?;
        println!("{}", herder::adapters::skill_review::workflow_step(input)?);
        return Ok(());
    }
    if let [_, flag, days] = raw_args.as_slice()
        && flag == "--skill-review"
    {
        let input = std::io::read_to_string(std::io::stdin().lock())?;
        let home = std::env::var_os("HOME").ok_or("HOME is not set")?;
        println!("{}", herder::adapters::skill_review::run(&input, days, Path::new(&home))?);
        return Ok(());
    }
    let arg_refs: Vec<&str> = raw_args.iter().map(String::as_str).collect();
    let mut args = raw_args.iter().skip(1);
    let (mut config, mut web, mut insecure) = (None, None, false);
    let mut profile_list = None;
    let mut public_origin = None;
    let mut ingress_setting = None;
    let mut bezhook_config = None;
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
            "--owner-profile-list" => {
                if profile_list.replace(PathBuf::from(value)).is_some() {
                    return Err("--owner-profile-list given twice".into());
                }
            }
            "--auth-config" => config = Some(value),
            "--web-root" => web = Some(PathBuf::from(value)),
            "--public-origin" => public_origin = Some(value),
            "--mcp-ingress" => {
                if ingress_setting.replace(value).is_some() {
                    return Err("--mcp-ingress given twice".into());
                }
            }
            "--mcp-bezhook" => {
                if bezhook_config.replace(PathBuf::from(value)).is_some() {
                    return Err("--mcp-bezhook given twice".into());
                }
            }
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
    let mut ingress = match ingress_setting {
        Some(setting) if issue_token.is_none() => {
            Some(public_ingress::Ingress::bind(&setting, address, &origin, &cfg).await?)
        }
        Some(_) => return Err("--mcp-ingress cannot be combined with --issue-oauth-token".into()),
        None => None,
    };
    if let Some(path) = bezhook_config {
        match &mut ingress {
            Some(ingress) => ingress.enable_publication(&path, &origin, address),
            None => herder::qlog!("herder-http: --mcp-bezhook ignored without --mcp-ingress"),
        }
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
    // The index worker has its own cross-process lock, not the adapter claim.
    let _rag_worker = herder::rag::background::start(profile_paths.clone());
    let owner = profiles[0].owner.clone();
    if profiles.len() == 1 && watch.is_none() {
        let local_workflow_rest = allows_local_workflow_rest(
            profiles[0].local_cabinet, cfg.mode(), address, &origin,
        );
        if ownership.embedded_opencode() {
            let live = local_owner::owner_multi::build_http(profiles).await?;
            let current = live.clone();
            let server = herder_http::primary::Primary::live(move || current.primary());
            let handler = live.clone();
            return serve_http(
                listener, address, origin, web, cfg, insecure, local_workflow_rest, owner, Some(live),
                move || handler.primary(), server, Arc::new(Vec::new), ownership, oauth, ingress,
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
            local_workflow_rest,
            owner,
            None,
            move || handler.clone(),
            server.into(),
            no_readers,
            ownership,
            oauth.clone(),
            ingress,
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
        false,
        owner,
        Some(live),
        move || handler.server_handler(),
        server,
        readers,
        ownership,
        oauth,
        ingress,
    )
    .await
}

/// A personal cabinet already grants local processes owner access through MCP.
/// Do not apply that trust to a fleet listener or a cabinet with a public origin.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn allows_local_workflow_rest(
    local_cabinet: bool,
    auth_mode: &str,
    address: SocketAddr,
    origin: &str,
) -> bool {
    local_cabinet
        && auth_mode == "none"
        && address.ip().is_loopback()
        && origin == format!("http://{address}")
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
#[test]
fn workflow_rest_uses_local_owner_only_for_a_personal_loopback_cabinet() {
    let loopback = "127.0.0.1:18787".parse().unwrap();
    let local_origin = "http://127.0.0.1:18787";
    assert!(allows_local_workflow_rest(true, "none", loopback, local_origin));
    assert!(!allows_local_workflow_rest(false, "none", loopback, local_origin));
    assert!(!allows_local_workflow_rest(true, "oauth", loopback, local_origin));
    assert!(!allows_local_workflow_rest(
        true, "none", loopback, "https://agent.example.test",
    ));
    assert!(!allows_local_workflow_rest(
        true,
        "none",
        "0.0.0.0:18787".parse().unwrap(),
        "http://0.0.0.0:18787",
    ));
}

/// Pure: whether the session pages ask for the owner's sign-in. A single fixed profile has no
/// readers. A process that reads its owners anew may get a second one at any time, so it asks
/// from the start, even with one owner.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn guards_sessions(auth_mode: &str, readers: usize) -> bool {
    auth_mode == "oauth" || (auth_mode == "none" && readers > 0)
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
#[test]
fn session_pages_are_guarded_wherever_owners_may_join() {
    for (mode, readers, want) in [
        ("oauth", 0, true),
        ("none", 0, false),
        ("none", 1, true),
        ("none", 2, true),
        ("oidc", 2, false),
    ] {
        assert_eq!(guards_sessions(mode, readers), want, "{mode} {readers}");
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
async fn serve_http<S: ServerHandler + 'static>(
    listener: tokio::net::TcpListener,
    address: SocketAddr,
    origin: String,
    web: Option<PathBuf>,
    cfg: access::Config,
    insecure: bool,
    local_workflow_rest: bool,
    owner: herder::local_owner::scoped_profile::OwnerProfile,
    live: Option<local_owner::owner_multi::LiveOwners>,
    make_handler: impl Fn() -> S + Send + Sync + 'static,
    server: herder_http::primary::Primary,
    readers: preflight::Readers,
    ownership: &mut production::Ownership,
    oauth: Arc<oauth::OAuthService>,
    mut ingress: Option<public_ingress::Ingress>,
) -> Result<(), Box<dyn std::error::Error>> {
    let auth_mode = cfg.mode();
    let workflow_sso = matches!(auth_mode, "oauth" | "none").then(|| oauth.clone());
    let protect = access::prepare(cfg, address, insecure, oauth.clone())?;
    let host = origin
        .split_once("://")
        .ok_or("invalid origin")?
        .1
        .to_owned();
    let (middleware_host, middleware_origin) =
        public_ingress::cabinet_authority(ingress.is_some(), address, &host, &origin);
    let harness = owner.kind.clone();
    let node = owner.node.clone();
    let caller_node = node.clone();
    let sender = owner.caller_session.clone();
    let principal = owner.principal.clone();
    let instance = owner.instance.clone();
    let peer_profiles = owner.fleet_peers.clone();
    let home = std::env::home_dir().ok_or("owner home directory unavailable")?;
    let mut peers = vec![Arc::new(preflight::cabinet_peer(
        (node.clone(), instance.clone(), harness.clone()),
        server.clone(),
    ))];
    for peer in peer_profiles {
        peers.push(Arc::new(fleet_api::Peer::configured(peer)));
    }
    #[cfg(unix)]
    herder::application::fleet::meshd::neighbours::start(&node);
    #[cfg(unix)]
    let mesh_service_bound = meshd_service::serve(server.clone(), readers.clone());
    #[cfg(not(unix))]
    let mesh_service_bound = false;
    let fleet = Arc::new(fleet_api::Fleet {
        local_host: node.clone(),
        profile: instance,
        principal,
        sender,
        peers,
        local_peers: Some({ let readers = readers.clone(); Arc::new(move || preflight::cabinet_peers(readers())) }),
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
    let guard_sessions = guards_sessions(auth_mode, readers().len());
    let panel = panel::Panel {
        sources,
        server: server.clone(),
        harness: harness.clone(),
        host: node.clone(),
    };
    // Only the owner-scope OAuth gate proves access to private question resources.
    let questions=(auth_mode=="oauth").then(||panel::human_question_mcp::Questions::start(panel.clone(),oauth.clone()));
    let mailbox = herder::application::coordination::channel_store::ChannelStore::from_env();
    let mail_events = mailbox.clone().filter(|_| auth_mode == "oauth")
        .map(|store| mail_event_stream::MailEvents::new(store, oauth.clone()));
    let advertise_mail_events = mail_events.is_some();
    let factory = {
        // The owners are read anew for every request: a listed owner may join a running herder.
        let (node, instance, launched, readers) = (
            node.clone(),
            fleet.profile.clone(),
            fleet.sender.is_some(),
            readers.clone(),
        );
        let fleet = fleet.clone();
        let make_handler = Arc::new(make_handler);
        move || {
            Ok(neighbour_tools::Fleet::new(
                Arc::new(make_handler()),
                (&node, &instance),
                launched,
                &readers(),
                questions.clone(),
                fleet.clone(),
            ).with_mail_events(advertise_mail_events))
        }
    };
    let make_service = |host: &str, origin: &str| {
        StreamableHttpService::new(
            factory.clone(),
            Arc::new(LocalSessionManager::default()),
            public_ingress::mcp_http_config(host, origin),
        )
    };
    // The progress board calls the cabinet service in-process with the cabinet Host.
    let service = make_service(&middleware_host, &middleware_origin);
    let public_mcp = ingress
        .as_ref()
        .map(|_| Router::new().route_service("/mcp", make_service(&host, &origin)));
    let cache_identity = workflow_sso
        .clone()
        .map(|sso| browser_cache_identity::routes(fleet.clone(), sso))
        .unwrap_or_default();
    if let Some(store) = herder::application::coordination::channel_store::ChannelStore::from_env() {
        tokio::spawn(herder::application::coordination::worker_models::coding_rating::maintain(
            store.root().to_owned(),
        ));
    }
    let mut routes = Router::new()
        .merge(cache_identity)
        .merge(panel::progress_routes(service.clone(), workflow_sso.clone()))
        .merge(panel::question_push_routes(panel.clone(), workflow_sso.clone(), owner.principal.clone()))
        .nest_service("/mcp", service)
        .merge(preflight::routes(fleet.clone(), readers, production))
        .merge(fleet_api::cabinet(fleet.clone()))
        .merge(operator::routes(
            home,
            node.clone(),
            server.clone(),
            harness,
            workflow_sso.clone(),
            fleet,
            operator::McpAddresses {
                public: ingress.as_ref().map(|ingress| ingress.connection.clone()),
                mesh_service_bound,
            },
        ).layer(axum::Extension(panel::SessionStopRead::new(panel.clone(),guard_sessions,workflow_sso.clone()))))
        .merge(panel::routes(
            panel,
            workflow_sso,
            guard_sessions,
            auth_mode == "oauth",
            local_workflow_rest,
        ));
    if auth_mode == "oauth" && let Some(judge) = herder_http::next_steps::Judge::configured(Arc::new(wake_owners.clone())) {
        routes = routes.merge(judge.routes().route_layer(middleware::from_fn_with_state(oauth.clone(), panel::human_question_owner)));
    }
    if let Some(root) = web {
        let index = root.join("index.html");
        if !index.is_file() {
            return Err("web root must contain built index.html".into());
        }
        // The UI is a small client-side app. Only its known page paths get the
        // shell; API, MCP and unknown paths keep their existing routes/404s.
        for path in [
            "/unfinished", "/questions", "/workflows", "/jobs", "/search", "/machines", "/disks",
            "/statistics", "/limits", "/logs", "/projects", "/skills", "/settings", "/harnesses",
            "/hooks", "/autopilot", "/autocontinue", "/launch-policy",
        ] {
            routes = routes.route_service(path, ServeFile::new(index.clone()));
        }
        routes = routes.fallback_service(ServeDir::new(root));
    }
    if let Some(events) = mail_events {
        routes = routes.layer(middleware::from_fn_with_state(events, mail_event_stream::route));
    }
    let protected =
        protect(routes).layer(middleware::from_fn(move |request: Request, next: Next| {
            let host_allowed = request
                .headers()
                .get(header::HOST)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|s| s.eq_ignore_ascii_case(&middleware_host));
            let rejected_origin = request
                .headers()
                .get_all(header::ORIGIN)
                .iter()
                .find(|value| *value != middleware_origin.as_str())
                .map(|value| value.to_str().unwrap_or("none").to_owned());
            let origin_allowed = rejected_origin.is_none();
            let allowed = host_allowed && origin_allowed;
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
    let protected = match mailbox.clone() {
        Some(store) => protected.merge(herder_http::mailbox::router(store)),
        None => protected,
    };
    // Clients that watch the tool list keep a request open: it ends with the signal.
    let (close, closing) = tokio::sync::watch::channel(false);
    let publisher = ingress.as_mut().and_then(|ingress| ingress.publisher.take());
    let public = match (ingress, public_mcp) {
        (Some(ingress), Some(mcp)) => Some(ingress.routes(mcp, oauth.clone(), Closing(closing.clone()))?),
        _ => None,
    };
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
        if let Some(dir) = store.root().parent() {
            herder::application::limit_history::spawn(dir.to_path_buf());
        }
        herder::application::limit_resets::spawn(store.clone());
        herder::application::lease_turn::spawn(store.clone());
        herder_http::telegram_mirror::spawn(wake_owners.clone());
        herder_http::mailbox::spawn_waker(store, wake_owners);
    }
    if let Some((listener, _)) = &public {
        herder::qlog!("herder-http: MCP ingress at {}", listener.local_addr()?);
    }
    herder::qlog!("herder-http: listening on {address}");
    let publication = publisher.map(|publisher| publisher.start());
    let result = drain.serve((listener, app), public, shutdown, production::dismiss_runners).await;
    if let Some(publication) = publication {
        publication.stop().await;
    }
    ownership.drain = drain;
    result?;
    Ok(())
}

#[cfg(test)]
mod search_lifetime_test;
