//! Shared request, reply and error shapes for the fleet cabinet API.

use super::*;

/// Bound by the protected launcher. The browser cannot supply an endpoint or principal.
pub type Reply = Pin<Box<dyn Future<Output = Result<Value, &'static str>> + Send>>;
pub struct Peer {
    pub host: String,
    pub instance: String,
    pub harness: String,
    pub call: Box<dyn Fn(&'static str, Value) -> Reply + Send + Sync>,
}
pub struct Fleet {
    pub local_host: String,
    pub profile: String,
    pub principal: String,
    pub sender: Option<herder::mcp::catalog::DeliveryPeer>,
    pub peers: Vec<Arc<Peer>>,
    pub local_peers: Option<Arc<dyn Fn() -> Vec<Peer> + Send + Sync>>,
}

pub(super) type Params = HashMap<String, String>;
pub(super) type ApiError = (StatusCode, Json<Value>);
pub(super) fn invalid(reason: &'static str) -> ApiError {
    let mut body = json!({"reason":reason,"error":reason});
    if let Some(message) = herder::application::fleet::compat::message(reason) {
        body["message"] = json!(message);
    }
    (StatusCode::BAD_REQUEST, Json(body))
}

pub(super) fn field<'a>(value: &'a Value, key: &str) -> Result<&'a str, ApiError> {
    value[key]
        .as_str()
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(|| invalid("fleet_invalid_request"))
}
