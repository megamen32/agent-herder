//! Loopback origin for a tunnel. It serves MCP and OAuth, not the cabinet.
mod publication;
pub(crate) use publication::Status as PublicationStatus;
use crate::{access, auth_trace, oauth::OAuthService};
use axum::{
    extract::Request,
    http::{header, HeaderMap, StatusCode},
    middleware::{self, Next},
    response::IntoResponse,
    Extension, Router,
};
use herder::mcp::catalog_watch::Closing;
use rmcp::transport::streamable_http_server::StreamableHttpServerConfig;
use serde::Serialize;
use std::{net::SocketAddr, path::Path, sync::Arc};
use tokio::{net::TcpListener, sync::watch};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Provider {
    Managed,
    Frp,
    Cloudflare,
    Ngrok,
    Existing,
}

#[derive(Clone)]
pub struct Connection {
    pub provider: Provider,
    pub url: String,
    pub publication: Option<watch::Receiver<PublicationStatus>>,
}

pub struct Ingress {
    pub listener: TcpListener,
    pub connection: Connection,
    pub publisher: Option<publication::Publisher>,
}

fn plan(
    setting: &str,
    cabinet: SocketAddr,
    origin: &str,
    auth_mode: &str,
) -> Result<(SocketAddr, Provider), &'static str> {
    let (provider, address) = setting
        .split_once('@')
        .ok_or("--mcp-ingress expects PROVIDER@LOOPBACK:PORT")?;
    let provider = match provider {
        "managed" => Provider::Managed,
        "frp" => Provider::Frp,
        "cloudflare" => Provider::Cloudflare,
        "ngrok" => Provider::Ngrok,
        "existing" => Provider::Existing,
        _ => return Err("unknown --mcp-ingress provider"),
    };
    let address: SocketAddr = address
        .parse()
        .map_err(|_| "invalid --mcp-ingress address")?;
    if !cabinet.ip().is_loopback() || !address.ip().is_loopback() {
        return Err("--mcp-ingress requires loopback cabinet and ingress listeners");
    }
    if !origin.starts_with("https://") || auth_mode != "oauth" {
        return Err("--mcp-ingress requires HTTPS --public-origin and built-in MCP OAuth");
    }
    Ok((address, provider))
}

impl Ingress {
    pub async fn bind(
        setting: &str,
        cabinet: SocketAddr,
        origin: &str,
        auth: &access::Config,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let (address, provider) = plan(setting, cabinet, origin, auth.mode())?;
        let listener = TcpListener::bind(address).await?;
        Ok(Self {
            listener,
            connection: Connection {
                provider,
                url: format!("{origin}/mcp"),
                publication: None,
            },
            publisher: None,
        })
    }

    pub fn enable_publication(&mut self, path: &Path, origin: &str, cabinet: SocketAddr) {
        let result = self
            .listener
            .local_addr()
            .map_err(Into::into)
            .and_then(|ingress| {
                publication::Publisher::load(
                    path,
                    self.connection.provider,
                    origin,
                    [cabinet.port(), ingress.port()],
                )
            });
        match result {
            Ok((publisher, view)) => {
                self.publisher = Some(publisher);
                self.connection.publication = Some(view);
            }
            Err(error) => {
                // Leave the cabinet and explicit MCP ingress running; never fall back
                // to starting a different public transport.
                herder::qlog!("herder-http: MCP publication not started: {error}");
                self.connection.publication = Some(watch::channel(PublicationStatus::ConfigError).1);
            }
        }
    }

    pub fn routes(
        self,
        mcp: Router,
        oauth: Arc<OAuthService>,
        closing: Closing,
    ) -> Result<(TcpListener, Router), Box<dyn std::error::Error>> {
        let origin = oauth.issuer().to_owned();
        let authority = origin
            .strip_prefix("https://")
            .ok_or("invalid HTTPS MCP issuer")?
            .to_owned();
        let cfg = access::Config::OAuth {
            issuer: origin.clone(),
            resource: oauth.resource().to_owned(),
        };
        let protect = access::prepare(cfg, self.listener.local_addr()?, false, oauth.clone())?;
        let app = protect(mcp)
            .merge(oauth.routes())
            .layer(middleware::from_fn(move |request: Request, next: Next| {
                let allowed = matches_origin(request.headers(), &authority, &origin);
                async move {
                    if allowed {
                        next.run(request).await
                    } else {
                        StatusCode::MISDIRECTED_REQUEST.into_response()
                    }
                }
            }))
            .layer(Extension(closing))
            .layer(middleware::from_fn(auth_trace::request_id));
        Ok((self.listener, app))
    }
}

/// With no dedicated ingress, keep the cabinet on the configured origin.
pub(crate) fn cabinet_authority(
    dedicated_ingress: bool,
    address: SocketAddr,
    public_host: &str,
    public_origin: &str,
) -> (String, String) {
    if dedicated_ingress {
        (address.to_string(), format!("http://{address}"))
    } else {
        (public_host.to_owned(), public_origin.to_owned())
    }
}

pub(crate) fn mcp_http_config(host: &str, origin: &str) -> StreamableHttpServerConfig {
    StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_allowed_hosts([host])
        .with_allowed_origins([origin])
}

/// A missing Origin is ordinary for an MCP client. If the browser supplies one,
/// it must match the Host we expect on this listener.
fn matches_origin(headers: &HeaderMap, authority: &str, origin: &str) -> bool {
    let mut hosts = headers.get_all(header::HOST).iter();
    hosts
        .next()
        .and_then(|host| host.to_str().ok())
        .is_some_and(|host| host.eq_ignore_ascii_case(authority))
        && hosts.next().is_none()
        && headers
            .get_all(header::ORIGIN)
            .iter()
            .all(|offered| offered == origin)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn only_a_loopback_origin_for_the_authenticated_https_route() {
        let local = "127.0.0.1:18787".parse().unwrap();
        let public = "https://herder.example";
        for (setting, provider) in [
            ("managed", Provider::Managed),
            ("frp", Provider::Frp),
            ("cloudflare", Provider::Cloudflare),
            ("ngrok", Provider::Ngrok),
            ("existing", Provider::Existing),
        ] {
            let input = format!("{setting}@[::1]:18788");
            assert_eq!(
                plan(&input, local, public, "oauth"),
                Ok(("[::1]:18788".parse().unwrap(), provider))
            );
        }
        for (input, cabinet, origin, auth) in [
            ("unknown@127.0.0.1:18788", local, public, "oauth"),
            ("existing@0.0.0.0:18788", local, public, "oauth"),
            (
                "existing@127.0.0.1:18788",
                "0.0.0.0:18787".parse().unwrap(),
                public,
                "oauth",
            ),
            (
                "existing@127.0.0.1:18788",
                local,
                "http://127.0.0.1",
                "oauth",
            ),
            ("existing@127.0.0.1:18788", local, public, "none"),
            ("existing@127.0.0.1:18788", local, public, "forward"),
        ] {
            assert!(plan(input, cabinet, origin, auth).is_err(), "{input}");
        }
    }

    #[test]
    fn cabinet_progress_and_public_mcp_use_their_own_authorities() {
        let host = "herder.example";
        let origin = "https://herder.example";
        let public = mcp_http_config(host, origin);
        assert_eq!(public.allowed_hosts, [host]);
        assert_eq!(public.allowed_origins, [origin]);

        for (split, address, cabinet_host, cabinet_origin) in [
            (false, "127.0.0.1:18787", host, origin),
            (
                true,
                "127.0.0.1:18787",
                "127.0.0.1:18787",
                "http://127.0.0.1:18787",
            ),
            (true, "[::1]:18787", "[::1]:18787", "http://[::1]:18787"),
        ] {
            let (host, origin) = cabinet_authority(split, address.parse().unwrap(), host, origin);
            let cabinet = mcp_http_config(&host, &origin);
            assert_eq!(cabinet.allowed_hosts, [cabinet_host]);
            assert_eq!(cabinet.allowed_origins, [cabinet_origin]);
        }
    }

    #[tokio::test]
    async fn tunnel_origin_serves_oauth_and_requires_the_bearer_for_mcp() {
        let home = tempfile::tempdir().unwrap();
        let host = "herder.example";
        let origin = format!("https://{host}");
        let url = format!("{origin}/mcp");
        let oauth = Arc::new(OAuthService::new(
            home.path().join("oauth.json"),
            origin,
            url.clone(),
        ));
        let cfg = access::Config::OAuth {
            issuer: oauth.issuer().into(),
            resource: oauth.resource().into(),
        };
        let ingress = Ingress::bind(
            "existing@127.0.0.1:0",
            "127.0.0.1:18787".parse().unwrap(),
            oauth.issuer(),
            &cfg,
        )
        .await
        .unwrap();
        let bearer = oauth.issue_local_token("agent-herder-owner").await.unwrap();
        let (_close, closing) = tokio::sync::watch::channel(false);
        let mcp = Router::new().route(
            "/mcp",
            axum::routing::any(|| async { StatusCode::NO_CONTENT }),
        );
        let (listener, routes) = ingress.routes(mcp, oauth, Closing(closing)).unwrap();
        let target = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let response = client
            .post(format!("{target}/mcp"))
            .header(header::HOST, host)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let response = client
            .post(format!("{target}/mcp"))
            .header(header::HOST, host)
            .bearer_auth(bearer)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let response = client
            .get(format!("{target}/.well-known/oauth-protected-resource/mcp"))
            .header(header::HOST, host)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body: serde_json::Value = response.json().await.unwrap();
        assert_eq!(body["resource"], url);
        for path in ["/mcp/", "/api/sessions", "/settings"] {
            let response = client
                .get(format!("{target}{path}"))
                .header(header::HOST, host)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        }
        let response = client
            .get(format!("{target}/.well-known/oauth-authorization-server"))
            .header(header::HOST, "other.example")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::MISDIRECTED_REQUEST);
        server.abort();
    }

    #[test]
    fn public_headers_cannot_select_the_local_cabinet_origin() {
        let mut headers = HeaderMap::new();
        let host = "herder.example";
        let origin = "https://herder.example";
        assert!(!matches_origin(&headers, host, origin));
        headers.insert(header::HOST, HeaderValue::from_static("HeRder.Example"));
        assert!(matches_origin(&headers, host, origin));
        headers.insert(header::ORIGIN, HeaderValue::from_static(origin));
        assert!(matches_origin(&headers, host, origin));
        headers.append(
            header::ORIGIN,
            HeaderValue::from_static("http://127.0.0.1:18787"),
        );
        assert!(!matches_origin(&headers, host, origin));
        headers.remove(header::ORIGIN);
        headers.append(header::HOST, HeaderValue::from_static("127.0.0.1:18787"));
        assert!(!matches_origin(&headers, host, origin));
    }
}
