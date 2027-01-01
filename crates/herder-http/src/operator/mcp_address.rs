//! Desired MCP addresses are not evidence of registration, DNS or TLS.
use super::document::Document;
use axum::{extract::State, http::StatusCode, middleware, routing::get, Json, Router};
use herder::application::fleet::meshd::wire::{is_endpoint_id, SERVICE};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{path::PathBuf, sync::Arc};

use crate::oauth::OAuthService;

pub(super) const RECORD: &str = ".local/state/agent-herder/settings/mcp-address.json";
pub(crate) const OPT_IN: &str = "AGENT_HERDER_MCP_ADDRESS_FROM_SETTINGS";

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    OwnFrp,
    Cloudflare,
    Ngrok,
    Existing,
    Mesh,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Address {
    kind: Kind,
    address: String,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct Saved {
    https: Option<Address>,
    mesh: Option<Address>,
}

#[derive(Clone)]
struct Settings {
    home: PathBuf,
    host: String,
    editable: bool,
    active_https: Option<String>,
}

type Failure = (StatusCode, Json<Value>);
type View = ([(&'static str, &'static str); 1], Json<Value>);
type Reply = Result<View, Failure>;

fn validate(input: Address) -> Option<Address> {
    let raw = input.address.trim();
    if raw.len() > 512 || raw.contains(|c: char| c.is_whitespace() || c.is_control() || c == '\\') {
        return None;
    }
    let address = match input.kind {
        Kind::Mesh => {
            let (key, service) = raw.strip_prefix("mesh://")?.split_once('/')?;
            if !is_endpoint_id(key) || service != SERVICE {
                return None;
            }
            raw.to_owned()
        }
        _ => {
            // Require a literal absolute HTTPS URL; the URL parser otherwise
            // also accepts forms like `https:host` and normalizes dot segments.
            let (_, rest) = raw.split_once("https://").filter(|(p, _)| p.is_empty())?;
            let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
            if authority.is_empty() || authority.contains('@') || !matches!(path, "" | "mcp") {
                return None;
            }
            let url = crate::oidc::endpoint(raw).ok()?;
            if url
                .domain()
                .is_some_and(|host| host.trim_end_matches('.').ends_with(".trycloudflare.com"))
            {
                return None;
            }
            format!("{}/mcp", url.origin().ascii_serialization())
        }
    };
    Some(Address {
        kind: input.kind,
        address,
    })
}

impl Saved {
    fn apply(&mut self, address: Address) {
        match address.kind {
            Kind::Mesh => self.mesh = Some(address),
            _ => self.https = Some(address),
        }
    }

    fn origin(self) -> Result<Option<String>, &'static str> {
        self.https
            .map(|address| {
                if matches!(address.kind, Kind::Mesh) {
                    return Err("invalid saved HTTPS address");
                }
                let validated = validate(address).ok_or("invalid saved HTTPS address")?;
                Ok(validated.address.trim_end_matches("/mcp").to_owned())
            })
            .transpose()
    }
}

fn storage() -> Failure {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"error":"address_store_unavailable"})),
    )
}

fn saved(doc: &Document) -> Result<Saved, Failure> {
    serde_json::from_value(doc.json(RECORD, json!({}))?).map_err(|_| storage())
}

pub(crate) fn saved_origin(home: PathBuf) -> Result<Option<String>, &'static str> {
    let doc =
        Document::open(home, String::new()).map_err(|_| "MCP address settings unavailable")?;
    saved(&doc)
        .map_err(|_| "MCP address settings unavailable")?
        .origin()
}

fn view(settings: &Settings, saved: Saved) -> View {
    (
        [("cache-control", "no-store, private")],
        Json(json!({
            "editable": settings.editable,
            "savedHttps": saved.https,
            "savedMesh": saved.mesh,
            "activeHttps": settings.active_https,
        })),
    )
}

async fn get_address(State(settings): State<Settings>) -> Reply {
    tokio::task::spawn_blocking(move || {
        let doc = Document::open(settings.home.clone(), settings.host.clone())?;
        Ok(view(&settings, saved(&doc)?))
    })
    .await
    .map_err(|_| storage())?
}

async fn set_address(State(settings): State<Settings>, Json(input): Json<Address>) -> Reply {
    if !settings.editable {
        return Err((
            StatusCode::CONFLICT,
            Json(json!({"error":"address_managed_by_service"})),
        ));
    }
    let address = validate(input).ok_or((
        StatusCode::BAD_REQUEST,
        Json(json!({"error":"invalid_mcp_address"})),
    ))?;
    tokio::task::spawn_blocking(move || {
        let mut doc = Document::open(settings.home.clone(), settings.host.clone())?;
        let mut values = saved(&doc)?;
        values.apply(address);
        doc.save(RECORD, &json!(values));
        doc.commit()?;
        Ok(view(&settings, values))
    })
    .await
    .map_err(|_| storage())?
}

pub(crate) fn routes(
    home: PathBuf,
    host: String,
    oauth: Arc<OAuthService>,
    editable: bool,
    local_cabinet: bool,
    oauth_active: bool,
) -> Router {
    let active_https = (oauth_active && oauth.resource().starts_with("https://"))
        .then(|| oauth.resource().to_owned());
    let routes = Router::new().route(
        "/api/settings/mcp-address",
        get(get_address).put(set_address),
    );
    let routes = if local_cabinet {
        routes
    } else {
        routes.route_layer(middleware::from_fn_with_state(
            oauth,
            crate::panel::human_question_owner,
        ))
    };
    routes.with_state(Settings {
        home,
        host,
        editable,
        active_https,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_canonical_mcp_endpoint_or_herder_mesh_service_is_saved() {
        let key = "a".repeat(64);
        let mesh = format!("mesh://{key}/herder");
        for (kind, raw, expected) in [
            (
                Kind::Existing,
                "https://example.test",
                Some("https://example.test/mcp"),
            ),
            (
                Kind::OwnFrp,
                "https://EXAMPLE.test:443/mcp",
                Some("https://example.test/mcp"),
            ),
            (
                Kind::Cloudflare,
                "https://example.test:7443/",
                Some("https://example.test:7443/mcp"),
            ),
            (Kind::Ngrok, "http://example.test/mcp", None),
            (
                Kind::Cloudflare,
                "https://random.trycloudflare.com/mcp",
                None,
            ),
            (Kind::Existing, "https://example.test/other/../mcp", None),
            (
                Kind::Existing,
                "https://example.test/mcp?token=hidden",
                None,
            ),
            (Kind::Existing, "https://example.test/mcp#fragment", None),
            (Kind::Existing, "https://@example.test/mcp", None),
            (Kind::Existing, "https:example.test", None),
            (Kind::Existing, "https:///example.test", None),
            (
                Kind::Existing,
                "https://example.test\\@example.org/mcp",
                None,
            ),
            (Kind::Mesh, "mesh://short/herder", None),
            (Kind::Mesh, &format!("mesh://{key}/herder?query"), None),
            (Kind::Mesh, mesh.as_str(), Some(mesh.as_str())),
        ] {
            let result = validate(Address {
                kind,
                address: raw.into(),
            });
            assert_eq!(
                result.as_ref().map(|value| value.address.as_str()),
                expected,
                "{raw}"
            );
        }
    }

    #[test]
    fn a_mesh_address_does_not_replace_the_oauth_origin() {
        assert_eq!(Saved::default().origin(), Ok(None));
        let mut state = Saved::default();
        let mesh = format!("mesh://{}/herder", "a".repeat(64));
        state.apply(Address {
            kind: Kind::Existing,
            address: "https://example.test/mcp".into(),
        });
        state.apply(Address {
            kind: Kind::Mesh,
            address: mesh.clone(),
        });
        assert_eq!(state.mesh.as_ref().unwrap().address, mesh);
        assert_eq!(state.origin(), Ok(Some("https://example.test".into())));
        assert!(Saved {
            https: Some(Address {
                kind: Kind::Mesh,
                address: mesh
            }),
            mesh: None
        }
        .origin()
        .is_err());
    }

    #[tokio::test]
    async fn saved_https_is_available_to_the_next_startup() {
        let home = tempfile::tempdir().unwrap();
        let settings = Settings {
            home: home.path().to_path_buf(),
            host: "test".into(),
            editable: true,
            active_https: None,
        };
        let (_, Json(receipt)) = set_address(
            State(settings),
            Json(Address {
                kind: Kind::Existing,
                address: "https://herder.example".into(),
            }),
        )
        .await
        .unwrap();
        assert_eq!(
            receipt["savedHttps"]["address"],
            "https://herder.example/mcp"
        );
        assert!(receipt["activeHttps"].is_null());
        assert_eq!(
            saved_origin(home.path().to_path_buf()),
            Ok(Some("https://herder.example".into()))
        );
    }

    #[test]
    fn view_never_substitutes_a_saved_address_for_the_active_issuer() {
        let settings = Settings {
            home: PathBuf::new(),
            host: String::new(),
            editable: true,
            active_https: None,
        };
        let saved = Saved {
            https: Some(Address {
                kind: Kind::Existing,
                address: "https://example.test/mcp".into(),
            }),
            mesh: None,
        };
        let (headers, Json(value)) = view(&settings, saved);
        assert_eq!(headers, [("cache-control", "no-store, private")]);
        assert!(value["activeHttps"].is_null());
        assert_eq!(value["savedHttps"]["address"], "https://example.test/mcp");
    }
}
