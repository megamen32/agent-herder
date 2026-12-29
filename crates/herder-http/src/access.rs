use crate::oauth::OAuthService;
use crate::oidc;
use axum::{
    Json, Router,
    extract::{ConnectInfo, Request, State},
    http::{HeaderName, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use ipnet::IpNet;
use serde::Deserialize;
use serde_json::json;
use std::{net::SocketAddr, sync::Arc};

use crate::auth_trace::{self, RequestId};

#[derive(Deserialize, Default)]
#[serde(tag = "mode", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Config {
    #[default]
    None,
    ForwardAuth {
        header: String,
        identity: String,
        trusted_proxies: Vec<String>,
    },
    Oidc(oidc::Config),
    OAuth {
        issuer: String,
        resource: String,
    },
}

impl Config {
    pub fn mode(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::ForwardAuth { .. } => "forward",
            Self::Oidc(_) => "oidc",
            Self::OAuth { .. } => "oauth",
        }
    }
}
enum Gate {
    Forward {
        header: HeaderName,
        identity: HeaderValue,
        proxies: Vec<IpNet>,
    },
    Bearer {
        verifier: Box<oidc::Verifier>,
        challenge: HeaderValue,
    },
    Opaque {
        oauth: Arc<OAuthService>,
        challenge: HeaderValue,
    },
}
pub fn prepare(
    cfg: Config,
    addr: SocketAddr,
    insecure: bool,
    oauth: Arc<OAuthService>,
) -> Result<impl FnOnce(Router) -> Router, &'static str> {
    let mut public = None;
    let gate = match cfg {
        Config::None if herder_http::startup::permits_mode_none(addr,insecure) => None,
        Config::None => return Err("non-loopback mode none requires --insecure-no-auth"),
        _ if insecure => return Err("--insecure-no-auth requires mode none"),
        Config::ForwardAuth {
            header,
            identity,
            trusted_proxies,
        } => {
            if identity.trim().is_empty() || trusted_proxies.is_empty() {
                return Err("forward-auth requires identity and trusted proxies");
            }
            Some(Gate::Forward {
                header: header.parse().map_err(|_| "invalid identity header")?,
                identity: identity.parse().map_err(|_| "invalid identity value")?,
                proxies: trusted_proxies
                    .into_iter()
                    .map(|value| {
                        value
                            .parse::<IpNet>()
                            .or_else(|_| value.parse::<std::net::IpAddr>().map(IpNet::from))
                            .map_err(|_| "invalid trusted proxy address or CIDR")
                    })
                    .collect::<Result<_, _>>()?,
            })
        }
        Config::Oidc(config) => {
            let resource =
                oidc::endpoint(&config.resource).map_err(|_| "invalid public resource URL")?;
            let metadata_path = format!(
                "/.well-known/oauth-protected-resource{}",
                resource.path().trim_end_matches('/')
            );
            let challenge = format!(
                "Bearer resource_metadata=\"{}{}\"",
                resource.origin().ascii_serialization(),
                metadata_path
            );
            let mut metadata = json!({"resource":config.resource,"authorization_servers":[config.issuer],"bearer_methods_supported":["header"]});
            if let Some(scope) = &config.required_scope {
                metadata["scopes_supported"] = json!([scope])
            }
            let verifier = oidc::Verifier::new(config).map_err(|_| "invalid OIDC configuration")?;
            let gate = Gate::Bearer {
                verifier: Box::new(verifier),
                challenge: challenge.parse().map_err(|_| "invalid challenge")?,
            };
            public = Some((metadata_path, metadata));
            Some(gate)
        }
        Config::OAuth { issuer, resource } => {
            if issuer != oauth.issuer() || resource != oauth.resource() {
                return Err("oauth configuration does not match public origin");
            }
            let origin = oidc::endpoint(&resource)
                .map_err(|_| "invalid public resource URL")?
                .origin()
                .ascii_serialization();
            let challenge = format!(
                "Bearer resource_metadata=\"{origin}/.well-known/oauth-protected-resource/mcp\""
            )
            .parse()
            .map_err(|_| "invalid challenge")?;
            public = Some((
                "/.well-known/oauth-protected-resource/mcp".into(),
                json!({
                    "resource": resource,
                    "authorization_servers": [issuer],
                    "scopes_supported": ["agent-herder:owner", "offline_access"],
                    "bearer_methods_supported": ["header"],
                }),
            ));
            Some(Gate::Opaque { oauth, challenge })
        }
    };
    Ok(move |mut app: Router| {
        if let Some(gate) = gate {
            app = app.layer(middleware::from_fn_with_state(Arc::new(gate), check));
        }
        if let Some((path, metadata)) = public {
            let handler = get(move || async move { Json(metadata) });
            let root = "/.well-known/oauth-protected-resource";
            app = app.route(root, handler.clone());
            if path != root {
                app = app.route(&path, handler)
            }
        }
        app
    })
}
fn single<'a>(headers: &'a axum::http::HeaderMap, name: &HeaderName) -> Option<&'a HeaderValue> {
    let mut values = headers.get_all(name).iter();
    let first = values.next()?;
    values.next().is_none().then_some(first)
}
async fn check(State(gate): State<Arc<Gate>>, request: Request, next: Next) -> Response {
    let mcp = request.uri().path() == "/mcp";
    if matches!(gate.as_ref(), Gate::Opaque { .. }) && !mcp {
        return next.run(request).await;
    }
    let request_id = mcp.then(|| RequestId::from_request(&request));
    let (status, reason, client) = match gate.as_ref() {
        Gate::Forward {
            header,
            identity,
            proxies,
        } => {
            let trusted = request
                .extensions()
                .get::<ConnectInfo<SocketAddr>>()
                .is_some_and(|peer| proxies.iter().any(|net| net.contains(&peer.0.ip())));
            if !trusted {
                (Some(StatusCode::FORBIDDEN), "trusted_proxy_rejected", None)
            } else {
                match single(request.headers(), header) {
                    None => (Some(StatusCode::UNAUTHORIZED), "identity_missing", None),
                    Some(v) if v != identity => {
                        (Some(StatusCode::FORBIDDEN), "identity_mismatch", None)
                    }
                    _ => (None, "auth_accepted", None),
                }
            }
        }
        Gate::Bearer { verifier, .. } => {
            let token = single(request.headers(), &header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.split_once(' '))
                .filter(|(s, t)| {
                    s.eq_ignore_ascii_case("Bearer") && !t.is_empty() && t.len() <= 16384
                });
            match token {
                Some((_, t)) => match verifier.verify(t).await {
                    Ok(true) => (None, "auth_accepted", None),
                    Ok(false) => (Some(StatusCode::FORBIDDEN), "bearer_rejected", None),
                    Err(()) => (Some(StatusCode::UNAUTHORIZED), "verifier_unavailable", None),
                },
                None => (
                    Some(StatusCode::UNAUTHORIZED),
                    bearer_reason(request.headers()),
                    None,
                ),
            }
        }
        Gate::Opaque { oauth, .. } => {
            let token = single(request.headers(), &header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.split_once(' '))
                .filter(|(scheme, token)| {
                    scheme.eq_ignore_ascii_case("Bearer") && !token.is_empty()
                })
                .map(|(_, token)| token);
            match token {
                Some(token) => match oauth.verify_access_token(token).await {
                    Ok(Some(client)) => (None, "auth_accepted", Some(client)),
                    Ok(None) => (
                        Some(StatusCode::UNAUTHORIZED),
                        if auth_trace::looks_like_placeholder(token) {
                            "placeholder_credential"
                        } else {
                            "bearer_rejected"
                        },
                        None,
                    ),
                    Err(reason) => (Some(StatusCode::UNAUTHORIZED), reason, None),
                },
                None => (
                    Some(StatusCode::UNAUTHORIZED),
                    bearer_reason(request.headers()),
                    None,
                ),
            }
        }
    };
    let mode = match gate.as_ref() {
        Gate::Opaque { .. } => "oauth",
        Gate::Bearer { .. } => "oidc",
        Gate::Forward { .. } => "forward",
    };
    let response = if let Some(status) = status {
        let code = if status == StatusCode::FORBIDDEN {
            "forbidden"
        } else {
            "unauthorized"
        };
        let mut response = (status, Json(json!({"code":code, "effect":"none"}))).into_response();
        if let Gate::Bearer { challenge, .. } | Gate::Opaque { challenge, .. } = gate.as_ref() {
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, challenge.clone());
        }
        response
    } else {
        next.run(request).await
    };
    match request_id {
        Some(id) => id.respond(
            mode,
            ("mcp_entry", "/mcp"),
            reason,
            client.as_deref(),
            response,
        ),
        None => response,
    }
}

/// Tell a missing credential from a malformed one without recording either.
fn bearer_reason(headers: &axum::http::HeaderMap) -> &'static str {
    if headers.contains_key(header::AUTHORIZATION) {
        "malformed_authorization"
    } else {
        "missing_bearer"
    }
}
