use super::*;

/// A refusal: `wire` is the error code the client sees, `reason` is the stable
/// internal code the journal shows.
#[derive(Clone, Debug)]
pub(crate) struct Denied {
    pub(super) wire: String,
    pub(super) reason: &'static str,
}

impl Denied {
    pub(super) fn new(wire: &str, reason: &'static str) -> Self {
        Denied {
            wire: wire.to_owned(),
            reason,
        }
    }
}

impl From<&str> for Denied {
    fn from(wire: &str) -> Self {
        wire.to_owned().into()
    }
}

impl From<String> for Denied {
    fn from(wire: String) -> Self {
        let reason = match wire.as_str() {
            "invalid_client_metadata" => "registration_rejected",
            "invalid_request" => "invalid_request",
            "invalid_scope" => "invalid_scope",
            "owner_sso_required" => "owner_sso_required",
            "owner_sso_unavailable" => "owner_sso_unavailable",
            "invalid_authorization_transaction" => "transaction_invalid",
            "invalid_grant" => "token_rejected",
            "oauth_store_unavailable" => "store_unavailable",
            "oauth_store_invalid" => "store_invalid",
            _ => "oauth_rejected",
        };
        Denied { wire, reason }
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct Store {
    pub(super) clients: Vec<Client>,
    pub(super) transactions: Vec<Transaction>,
    pub(super) codes: Vec<Code>,
    pub(super) grants: Vec<Grant>,
    pub(super) access: Vec<Token>,
    pub(super) refresh: Vec<Refresh>,
}

pub(super) struct CachedStore {
    pub(super) version: StoreVersion,
    pub(super) state: Arc<Store>,
}

#[derive(PartialEq, Eq)]
pub(super) struct StoreVersion {
    pub(super) modified: SystemTime,
    pub(super) len: u64,
    #[cfg(unix)]
    pub(super) identity: (u64, u64, i64, i64),
}

impl StoreVersion {
    pub(super) fn read(file: &Metadata) -> io::Result<Self> {
        Ok(Self {
            modified: file.modified()?,
            len: file.len(),
            #[cfg(unix)]
            identity: (file.dev(), file.ino(), file.ctime(), file.ctime_nsec()),
        })
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Client {
    pub(super) client_id: String,
    pub(super) client_name: String,
    pub(super) redirect_uri: String,
    /// More redirect URIs from one registration (e.g. claude.ai and claude.com).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) extra_redirect_uris: Vec<String>,
    pub(super) created_at: u64,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct LegacyRegistry {
    pub(super) schema_version: u32,
    pub(super) clients: Vec<LegacyRegistration>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct LegacyRegistration {
    pub(super) client_id: String,
    pub(super) redirect_uri: String,
}
impl Client {
    pub(super) fn accepts(&self, requested: &str) -> bool {
        std::iter::once(&self.redirect_uri)
            .chain(&self.extra_redirect_uris)
            .any(|registered| same_redirect(registered, requested))
    }
    pub(super) fn redirect_uris(&self) -> Vec<&String> {
        std::iter::once(&self.redirect_uri)
            .chain(&self.extra_redirect_uris)
            .collect()
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Transaction {
    pub(super) hash: String,
    pub(super) client_id: String,
    pub(super) redirect_uri: String,
    pub(super) challenge: String,
    pub(super) resource: String,
    pub(super) scopes: Vec<String>,
    pub(super) state_hash: String,
    pub(super) expires_at: u64,
}
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Code {
    pub(super) hash: String,
    pub(super) client_id: String,
    pub(super) redirect_uri: String,
    pub(super) challenge: String,
    pub(super) resource: String,
    pub(super) scopes: Vec<String>,
    pub(super) subject: String,
    pub(super) expires_at: u64,
}
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Grant {
    pub(super) id: String,
    pub(super) client_id: String,
    pub(super) subject: String,
    pub(super) issuer: String,
    pub(super) audience: String,
    pub(super) scopes: Vec<String>,
    pub(super) revoked: bool,
}
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Token {
    pub(super) hash: String,
    pub(super) grant_id: String,
    pub(super) expires_at: u64,
    pub(super) revoked: bool,
}
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Refresh {
    pub(super) hash: String,
    pub(super) grant_id: String,
    pub(super) expires_at: u64,
    pub(super) used: bool,
    pub(super) revoked: bool,
}

#[derive(Clone, Deserialize)]
pub(super) struct AuthorizeQuery {
    pub(super) client_id: String,
    pub(super) redirect_uri: String,
    pub(super) response_type: String,
    pub(super) code_challenge: String,
    pub(super) code_challenge_method: String,
    // RFC 8707: clients SHOULD send it; when absent the single resource applies.
    pub(super) resource: Option<String>,
    pub(super) state: String,
    pub(super) scope: Option<String>,
}
#[derive(Deserialize)]
pub(super) struct RegisterForm {
    pub(super) redirect_uris: Vec<String>,
    pub(super) client_name: Option<String>,
    pub(super) token_endpoint_auth_method: Option<String>,
    pub(super) grant_types: Option<Vec<String>>,
    pub(super) response_types: Option<Vec<String>>,
    pub(super) application_type: Option<String>,
}
#[derive(Deserialize)]
pub(super) struct TokenForm {
    pub(super) grant_type: String,
    // Public clients send it in the body; some send it via HTTP Basic instead.
    #[serde(default)]
    pub(super) client_id: String,
    pub(super) code: Option<String>,
    pub(super) redirect_uri: Option<String>,
    pub(super) code_verifier: Option<String>,
    pub(super) refresh_token: Option<String>,
    pub(super) resource: Option<String>,
    pub(super) scope: Option<String>,
}
#[derive(Deserialize)]
pub(super) struct RevokeForm {
    pub(super) client_id: String,
    pub(super) token: String,
}
