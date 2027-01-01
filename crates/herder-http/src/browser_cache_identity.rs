use std::sync::Arc;

use axum::{
    http::{header, HeaderMap},
    response::IntoResponse,
    routing::get,
    Json, Router,
};
use herder::application::fleet::browser_scope;
use herder_http::fleet_api::Fleet;
use serde_json::json;

use crate::oauth::{oauth_error, OAuthService};

/// Independent of peer discovery: the browser must not use a previous profile
/// or a read-only panel login as proof of the current cache owner.
pub(crate) fn routes(fleet: Arc<Fleet>, sso: Arc<OAuthService>) -> Router {
    Router::new().route(
        "/api/fleet/cache-identity",
        get(move |headers: HeaderMap| {
            let fleet = fleet.clone();
            let sso = sso.clone();
            async move {
                let response = match sso.verified_owner(&headers).await {
                    Ok(_) => {
                        // SSO proves the owner; fleet profile and principal name the authorized listing.
                        Json(json!({
                            "scope": browser_scope(&fleet.profile, &fleet.principal),
                            "localHostId": fleet.local_host,
                        }))
                        .into_response()
                    }
                    Err(failure) => oauth_error(failure),
                };
                ([(header::CACHE_CONTROL, "no-store")], response)
            }
        }),
    )
}
