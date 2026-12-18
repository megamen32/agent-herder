use crate::auth_trace::RequestId;
use axum::{
    Form, Json, Router,
    extract::{
        Query, RawQuery, State,
        rejection::{BytesRejection, FormRejection, QueryRejection},
    },
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};

/// A refusal: `wire` is the error code the client sees, `reason` is the stable
/// internal code the journal shows.
#[derive(Clone, Debug)]
pub(crate) struct Denied {
    wire: String,
    reason: &'static str,
}

impl Denied {
    fn new(wire: &str, reason: &'static str) -> Self {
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

const REGISTER: (&str, &str) = ("register", "/oauth/register");
const AUTHORIZE: (&str, &str) = ("authorize", "/oauth/authorize");
const CONSENT: (&str, &str) = ("consent", "/oauth/consent");
const TOKEN: (&str, &str) = ("token", "/oauth/token");
const REVOKE: (&str, &str) = ("revoke", "/oauth/revoke");
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::{
    collections::HashMap,
    fs::{File, Metadata, OpenOptions},
    io::{self, Write},
    path::PathBuf,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::Mutex;
use uuid::Uuid;

pub const OWNER_SCOPE: &str = "agent-herder:owner";
pub const OFFLINE_SCOPE: &str = "offline_access";
const ACCESS_TTL: u64 = 15 * 60;
const REFRESH_TTL: u64 = 30 * 24 * 60 * 60;
const CODE_TTL: u64 = 120;
const TRANSACTION_TTL: u64 = 600;
const LOCAL_ACCESS_TTL: u64 = 365 * 24 * 60 * 60;
pub(crate) const OWNER_SSO_CHECK: &str = "http://127.0.0.1:18991/check";
const OWNER_SSO_LOGIN: &str = "https://auth.bezrabotnyi.com/login";

#[derive(Clone)]
pub struct OAuthService {
    path: PathBuf,
    pub(crate) legacy_registry: Option<PathBuf>,
    issuer: String,
    resource: String,
    state: Arc<Mutex<Option<CachedStore>>>,
    operation: Arc<Mutex<()>>,
    owner_subject: Arc<Mutex<String>>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Store {
    clients: Vec<Client>,
    transactions: Vec<Transaction>,
    codes: Vec<Code>,
    grants: Vec<Grant>,
    access: Vec<Token>,
    refresh: Vec<Refresh>,
}

struct CachedStore {
    version: StoreVersion,
    state: Arc<Store>,
}

#[derive(PartialEq, Eq)]
struct StoreVersion {
    modified: SystemTime,
    len: u64,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
}

impl StoreVersion {
    fn read(file: &Metadata) -> io::Result<Self> {
        Ok(Self {
            modified: file.modified()?,
            len: file.len(),
            #[cfg(unix)]
            identity: (file.dev(), file.ino(), file.ctime(), file.ctime_nsec()),
        })
    }
}
#[derive(Clone, Serialize, Deserialize)]
struct Client {
    client_id: String,
    client_name: String,
    redirect_uri: String,
    /// More redirect URIs from one registration (e.g. claude.ai and claude.com).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    extra_redirect_uris: Vec<String>,
    created_at: u64,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacyRegistry {
    schema_version: u32,
    clients: Vec<LegacyRegistration>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacyRegistration {
    client_id: String,
    redirect_uri: String,
}
impl Client {
    fn accepts(&self, requested: &str) -> bool {
        std::iter::once(&self.redirect_uri)
            .chain(&self.extra_redirect_uris)
            .any(|registered| same_redirect(registered, requested))
    }
    fn redirect_uris(&self) -> Vec<&String> {
        std::iter::once(&self.redirect_uri)
            .chain(&self.extra_redirect_uris)
            .collect()
    }
}
#[derive(Clone, Serialize, Deserialize)]
struct Transaction {
    hash: String,
    client_id: String,
    redirect_uri: String,
    challenge: String,
    resource: String,
    scopes: Vec<String>,
    state_hash: String,
    expires_at: u64,
}
#[derive(Clone, Serialize, Deserialize)]
struct Code {
    hash: String,
    client_id: String,
    redirect_uri: String,
    challenge: String,
    resource: String,
    scopes: Vec<String>,
    subject: String,
    expires_at: u64,
}
#[derive(Clone, Serialize, Deserialize)]
struct Grant {
    id: String,
    client_id: String,
    subject: String,
    issuer: String,
    audience: String,
    scopes: Vec<String>,
    revoked: bool,
}
#[derive(Clone, Serialize, Deserialize)]
struct Token {
    hash: String,
    grant_id: String,
    expires_at: u64,
    revoked: bool,
}
#[derive(Clone, Serialize, Deserialize)]
struct Refresh {
    hash: String,
    grant_id: String,
    expires_at: u64,
    used: bool,
    revoked: bool,
}

#[derive(Clone, Deserialize)]
struct AuthorizeQuery {
    client_id: String,
    redirect_uri: String,
    response_type: String,
    code_challenge: String,
    code_challenge_method: String,
    // RFC 8707: clients SHOULD send it; when absent the single resource applies.
    resource: Option<String>,
    state: String,
    scope: Option<String>,
}
#[derive(Deserialize)]
struct RegisterForm {
    redirect_uris: Vec<String>,
    client_name: Option<String>,
    token_endpoint_auth_method: Option<String>,
    grant_types: Option<Vec<String>>,
    response_types: Option<Vec<String>>,
    application_type: Option<String>,
}
#[derive(Deserialize)]
struct TokenForm {
    grant_type: String,
    // Public clients send it in the body; some send it via HTTP Basic instead.
    #[serde(default)]
    client_id: String,
    code: Option<String>,
    redirect_uri: Option<String>,
    code_verifier: Option<String>,
    refresh_token: Option<String>,
    resource: Option<String>,
    scope: Option<String>,
}
#[derive(Deserialize)]
struct RevokeForm {
    client_id: String,
    token: String,
}

impl OAuthService {
    pub fn new(path: PathBuf, issuer: String, resource: String) -> Self {
        Self {
            path,
            legacy_registry: None,
            issuer,
            resource,
            state: Arc::new(Mutex::new(None)),
            operation: Arc::new(Mutex::new(())),
            owner_subject: Arc::new(Mutex::new("agent-herder-owner".into())),
        }
    }
    pub fn issuer(&self) -> &str {
        &self.issuer
    }
    pub fn resource(&self) -> &str {
        &self.resource
    }
    pub(crate) async fn owner_subject(&self) -> String {
        self.owner_subject.lock().await.clone()
    }
    pub async fn set_owner_subject(&self, subject: String) {
        *self.owner_subject.lock().await = subject;
    }
    /// Absent resource means this server's only resource; a trailing slash is
    /// the same resource (clients normalise the URL the user typed).
    fn resource_matches(&self, value: Option<&str>) -> bool {
        value.is_none_or(|v| v.trim_end_matches('/') == self.resource.trim_end_matches('/'))
    }
    pub fn routes(self: Arc<Self>) -> Router {
        Router::new()
            .route("/.well-known/oauth-authorization-server", get(as_metadata))
            // RFC 8414 path-insertion form some clients probe for an issuer
            // derived from the resource URL.
            .route(
                "/.well-known/oauth-authorization-server/mcp",
                get(as_metadata),
            )
            .route("/oauth/register", post(register))
            .route("/oauth/authorize", get(authorize))
            .route("/oauth/consent", post(consent))
            .route("/oauth/token", post(token))
            .route("/oauth/revoke", post(revoke))
            .with_state(self)
    }
    async fn load(&self) -> Result<Arc<Store>, String> {
        use tokio::io::AsyncReadExt;
        let mut guard = self.state.lock().await;
        let version = match tokio::fs::metadata(&self.path).await {
            Ok(meta) => StoreVersion::read(&meta).map_err(|_| "oauth_store_unavailable")?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                *guard = None;
                return Ok(Arc::new(Store::default()));
            }
            Err(_) => return Err("oauth_store_unavailable".into()),
        };
        if let Some(cached) = guard.as_ref().filter(|cached| cached.version == version) {
            return Ok(Arc::clone(&cached.state));
        }
        // A writer may have replaced the path after stat. Cache the version of
        // the opened file, which is the one the bytes actually came from.
        let mut file = tokio::fs::File::open(&self.path)
            .await
            .map_err(|_| "oauth_store_unavailable")?;
        let meta = file.metadata().await.map_err(|_| "oauth_store_unavailable")?;
        let version = StoreVersion::read(&meta).map_err(|_| "oauth_store_unavailable")?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .await
            .map_err(|_| "oauth_store_unavailable")?;
        let state = Arc::new(serde_json::from_slice(&bytes).map_err(|_| "oauth_store_invalid")?);
        *guard = Some(CachedStore {
            version,
            state: Arc::clone(&state),
        });
        Ok(state)
    }

    async fn begin_write(&self) -> Result<(File, Store), String> {
        // Lock a stable sidecar: the data inode changes with every commit.
        let mut path = self.path.as_os_str().to_os_string();
        path.push(".lock");
        let path = PathBuf::from(path);
        let lock = tokio::task::spawn_blocking(move || {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut options = OpenOptions::new();
            options.read(true).write(true).create(true).truncate(false);
            #[cfg(unix)]
            options.mode(0o600);
            let lock = options.open(path)?;
            lock.lock()?;
            Ok::<_, io::Error>(lock)
        })
        .await
        .map_err(|_| "oauth_store_unavailable")?
        .map_err(|_| "oauth_store_unavailable")?;
        Ok((lock, (*self.load().await?).clone()))
    }

    async fn save(&self, lock: File, state: Store) -> Result<(), String> {
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || {
            // Hold the lock through atomic replacement even if the request is cancelled.
            let _lock = lock;
            let bytes = serde_json::to_vec_pretty(&state).map_err(io::Error::other)?;
            let tmp = path.with_extension(format!("tmp-{}", Uuid::new_v4()));
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            options.mode(0o600);
            let mut file = options.open(&tmp)?;
            let result = file
                .write_all(&bytes)
                .and_then(|()| std::fs::rename(&tmp, path));
            if result.is_err() {
                let _ = std::fs::remove_file(tmp);
            }
            result
        })
        .await
        .map_err(|_| "oauth_store_unavailable")?
        .map_err(|_| "oauth_store_unavailable")?;
        Ok(())
    }
    async fn register_client(&self, form: RegisterForm) -> Result<Value, Denied> {
        let _operation = self.operation.lock().await;
        // Lenient by RFC 7591 §3.2.1: the server may replace requested metadata
        // and answers with what it registered (public client, code + refresh).
        if form.redirect_uris.is_empty()
            || form.redirect_uris.len() > 8
            || !form.redirect_uris.iter().all(|uri| allowed_redirect_uri(uri))
            || form.token_endpoint_auth_method.as_deref().is_some_and(|v| {
                !matches!(v, "none" | "client_secret_post" | "client_secret_basic")
            })
            || form.grant_types.as_deref().is_some_and(|v| {
                !v.iter().any(|item| item == "authorization_code")
                    || v
                        .iter()
                        .any(|item| item != "authorization_code" && item != "refresh_token")
            })
            || form
                .response_types
                .as_deref()
                .is_some_and(|v| v != ["code"])
            || form
                .application_type
                .as_deref()
                .is_some_and(|v| v != "web" && v != "native")
        {
            return Err("invalid_client_metadata".into());
        }
        let mut uris = form.redirect_uris.into_iter();
        let redirect_uri = uris.next().unwrap_or_default();
        let extra_redirect_uris: Vec<String> = uris.collect();
        let (lock, mut state) = self.begin_write().await?;
        let client = Client {
            client_id: format!("ahc_{}", random_token()),
            client_name: form
                .client_name
                .unwrap_or_else(|| "ChatGPT custom MCP".into()),
            redirect_uri,
            extra_redirect_uris,
            created_at: now(),
        };
        state.clients.push(client.clone());
        self.save(lock, state).await?;
        Ok(
            json!({"client_id":client.client_id,"client_id_issued_at":client.created_at,"client_name":client.client_name,"redirect_uris":client.redirect_uris(),"grant_types":["authorization_code","refresh_token"],"response_types":["code"],"token_endpoint_auth_method":"none"}),
        )
    }
    async fn begin(&self, q: AuthorizeQuery, headers: &HeaderMap) -> Result<String, Denied> {
        let _operation = self.operation.lock().await;
        let invalid = if q.response_type != "code" {
            Some("response_type_unsupported")
        } else if !allowed_redirect_uri(&q.redirect_uri) {
            Some("redirect_invalid")
        } else if q.code_challenge_method != "S256" || q.code_challenge.len() != 43 {
            Some("pkce_invalid")
        } else if !self.resource_matches(q.resource.as_deref()) {
            Some("resource_mismatch")
        } else if q.state.is_empty() {
            Some("state_missing")
        } else {
            None
        };
        if let Some(reason) = invalid {
            return Err(Denied::new("invalid_request", reason));
        }
        let scopes = scopes(q.scope.as_deref())?;
        self.check_owner(headers).await?;
        let (lock, mut state) = self.begin_write().await?;
        match state.clients.iter().find(|c| c.client_id == q.client_id) {
            Some(client) if !client.accepts(&q.redirect_uri) => {
                return Err(Denied::new("invalid_client", "redirect_mismatch"));
            }
            Some(_) => (),
            None => self.check_legacy_registration(&q).await?,
        }
        let transaction = random_token();
        state.transactions.push(Transaction {
            hash: hash(&transaction),
            client_id: q.client_id,
            redirect_uri: q.redirect_uri,
            challenge: q.code_challenge,
            resource: self.resource.clone(),
            scopes,
            state_hash: hash(&q.state),
            expires_at: now() + TRANSACTION_TTL,
        });
        self.save(lock, state).await?;
        Ok(transaction)
    }
    async fn check_legacy_registration(&self, q: &AuthorizeQuery) -> Result<(), Denied> {
        use tokio::io::AsyncReadExt;
        let unknown = || Denied::new("invalid_client", "client_unknown");
        let Some(path) = &self.legacy_registry else {
            return Err(unknown());
        };
        let mut file = match tokio::fs::File::open(path).await {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Err(unknown()),
            Err(_) => return Err("oauth_store_unavailable".into()),
        };
        let meta = file
            .metadata()
            .await
            .map_err(|_| "oauth_store_unavailable")?;
        #[cfg(not(unix))]
        return Err(unknown());
        #[cfg(unix)]
        if !meta.is_file() || meta.permissions().mode() & 0o077 != 0 {
            return Err("oauth_store_invalid".into());
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .await
            .map_err(|_| "oauth_store_unavailable")?;
        let registry: LegacyRegistry =
            serde_json::from_slice(&bytes).map_err(|_| "oauth_store_invalid")?;
        if registry.schema_version != 1 {
            return Err(unknown());
        }
        let mut registrations = registry
            .clients
            .iter()
            .filter(|c| c.client_id == q.client_id)
            .peekable();
        if registrations.peek().is_none() {
            return Err(unknown());
        }
        if registrations.any(|c| c.redirect_uri == q.redirect_uri) {
            Ok(())
        } else {
            Err(Denied::new("invalid_client", "redirect_mismatch"))
        }
    }
    pub(crate) async fn check_owner(&self, headers: &HeaderMap) -> Result<(), Denied> {
        let owner = headers
            .get(header::COOKIE)
            .and_then(|v| v.to_str().ok())
            .filter(|v| !v.is_empty())
            .ok_or(Denied::from("owner_sso_required"))?;
        let endpoint =
            std::env::var("AGENT_HERDER_SSO_CHECK_URL").unwrap_or_else(|_| OWNER_SSO_CHECK.into());
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(std::time::Duration::from_secs(3))
            .build()
            .map_err(|_| "owner_sso_unavailable")?;
        let response = client
            .get(endpoint)
            .header(header::COOKIE, owner)
            .send()
            .await
            .map_err(|_| "owner_sso_unavailable")?;
        let identity = response.headers().get("X-GPTAdmin-User").and_then(|v| v.to_str().ok());
        if response.status() != StatusCode::NO_CONTENT {
            return Err(Denied::new("owner_sso_required", "owner_sso_rejected"));
        }
        if identity != Some(self.owner_subject().await.as_str()) {
            return Err(Denied::new("owner_sso_required", "owner_sso_identity_mismatch"));
        }
        Ok(())
    }
    async fn approve(
        &self,
        form: &HashMap<String, String>,
        headers: &HeaderMap,
    ) -> Result<(String, String), Denied> {
        let _operation = self.operation.lock().await;
        self.check_owner(headers).await?;
        let transaction = form
            .get("transaction")
            .ok_or(Denied::from("invalid_authorization_transaction"))?;
        let client_id = form
            .get("client_id")
            .ok_or(Denied::from("invalid_authorization_transaction"))?;
        let redirect = form
            .get("redirect_uri")
            .ok_or(Denied::from("invalid_authorization_transaction"))?;
        let state_value = form
            .get("state")
            .ok_or(Denied::from("invalid_authorization_transaction"))?;
        let (lock, mut state) = self.begin_write().await?;
        let row = state
            .transactions
            .iter()
            .position(|t| {
                t.hash == hash(transaction)
                    && t.client_id == *client_id
                    && t.redirect_uri == *redirect
                    && t.state_hash == hash(state_value)
                    && t.expires_at > now()
            })
            .ok_or(Denied::from("invalid_authorization_transaction"))?;
        let tx = state.transactions.remove(row);
        let redirect_uri = tx.redirect_uri.clone();
        let subject = self.owner_subject.lock().await.clone();
        let code = random_token();
        state.codes.push(Code {
            hash: hash(&code),
            client_id: tx.client_id,
            redirect_uri: tx.redirect_uri,
            challenge: tx.challenge,
            resource: tx.resource,
            scopes: tx.scopes,
            subject,
            expires_at: now() + CODE_TTL,
        });
        self.save(lock, state).await?;
        Ok((code, redirect_uri))
    }
    async fn exchange(&self, form: TokenForm) -> Result<Value, Denied> {
        let _operation = self.operation.lock().await;
        let (lock, mut state) = self.begin_write().await?;
        let code_value = form
            .code
            .as_deref()
            .ok_or_else(|| Denied::new("invalid_grant", "code_invalid"))?;
        let index = state
            .codes
            .iter()
            .position(|c| c.hash == hash(code_value))
            .ok_or_else(|| Denied::new("invalid_grant", "code_invalid"))?;
        let code = state.codes[index].clone();
        // The wire error stays "invalid_grant"; the reason tells the journal
        // which of the checks refused, without changing the auth decision.
        let reason = if code.client_id != form.client_id {
            Some("client_mismatch")
        } else if form.redirect_uri.as_deref() != Some(&code.redirect_uri) {
            Some("redirect_mismatch")
        } else if !self.resource_matches(form.resource.as_deref()) || code.resource != self.resource
        {
            Some("resource_mismatch")
        } else if !form
            .code_verifier
            .as_deref()
            .is_some_and(|verifier| verify_pkce(verifier, &code.challenge))
        {
            Some("pkce_failed")
        } else if form
            .scope
            .as_deref()
            .is_some_and(|scope| !same_scopes(scope, &code.scopes))
        {
            Some("scope_mismatch")
        } else {
            None
        };
        if let Some(reason) = reason {
            return Err(Denied::new("invalid_grant", reason));
        }
        state.codes.remove(index);
        let grant = Grant {
            id: Uuid::new_v4().to_string(),
            client_id: code.client_id,
            subject: code.subject,
            issuer: self.issuer.clone(),
            audience: code.resource,
            scopes: code.scopes,
            revoked: false,
        };
        let access = random_token();
        let refresh = random_token();
        let now = now();
        state.grants.push(grant.clone());
        state.access.push(Token {
            hash: hash(&access),
            grant_id: grant.id.clone(),
            expires_at: now + ACCESS_TTL,
            revoked: false,
        });
        state.refresh.push(Refresh {
            hash: hash(&refresh),
            grant_id: grant.id,
            expires_at: now + REFRESH_TTL,
            used: false,
            revoked: false,
        });
        self.save(lock, state).await?;
        Ok(
            json!({"access_token":access,"token_type":"Bearer","expires_in":ACCESS_TTL,"refresh_token":refresh,"scope":grant.scopes.join(" ")}),
        )
    }
    async fn refresh(&self, form: TokenForm) -> Result<Value, Denied> {
        let _operation = self.operation.lock().await;
        let (lock, mut state) = self.begin_write().await?;
        let invalid = || Denied::new("invalid_grant", "refresh_invalid");
        let digest = hash(form.refresh_token.as_deref().ok_or_else(invalid)?);
        let index = state
            .refresh
            .iter()
            .position(|r| r.hash == digest && !r.revoked && r.expires_at > now())
            .ok_or_else(invalid)?;
        let grant_id = state.refresh[index].grant_id.clone();
        let grant = state
            .grants
            .iter()
            .find(|g| g.id == grant_id && g.client_id == form.client_id && !g.revoked)
            .cloned()
            .ok_or_else(|| Denied::new("invalid_grant", "refresh_grant_rejected"))?;
        if state.refresh[index].used {
            for grant in &mut state.grants {
                if grant.id == grant_id {
                    grant.revoked = true;
                }
            }
            for access in &mut state.access {
                if access.grant_id == grant_id {
                    access.revoked = true;
                }
            }
            for refresh in &mut state.refresh {
                if refresh.grant_id == grant_id {
                    refresh.revoked = true;
                }
            }
            self.save(lock, state).await?;
            return Err(Denied::new("invalid_grant", "refresh_replayed"));
        }
        if form
            .scope
            .as_deref()
            .is_some_and(|scope| !same_scopes(scope, &grant.scopes))
        {
            return Err(Denied::new("invalid_grant", "scope_mismatch"));
        }
        state.refresh[index].used = true;
        let access = random_token();
        let refresh = random_token();
        let current = now();
        state.access.push(Token {
            hash: hash(&access),
            grant_id: grant.id.clone(),
            expires_at: current + ACCESS_TTL,
            revoked: false,
        });
        state.refresh.push(Refresh {
            hash: hash(&refresh),
            grant_id: grant.id,
            expires_at: current + REFRESH_TTL,
            used: false,
            revoked: false,
        });
        self.save(lock, state).await?;
        Ok(
            json!({"access_token":access,"token_type":"Bearer","expires_in":ACCESS_TTL,"refresh_token":refresh,"scope":grant.scopes.join(" ")}),
        )
    }
    /// The client a valid access token belongs to. The grant registry is the
    /// only source of that name, so an opaque token never invents one.
    pub async fn verify_access_token(&self, value: &str) -> Result<Option<String>, &'static str> {
        let state = self
            .load()
            .await
            .map_err(|error| Denied::from(error).reason)?;
        let digest = hash(value);
        Ok(state
            .access
            .iter()
            .find(|t| t.hash == digest && !t.revoked && t.expires_at > now())
            .and_then(|t| {
                state.grants.iter().find(|g| {
                    g.id == t.grant_id
                        && !g.revoked
                        && g.issuer == self.issuer
                        && g.audience == self.resource
                        && g.scopes.iter().any(|s| s == OWNER_SCOPE)
                })
            })
            .map(|grant| grant.client_id.clone()))
    }

    pub async fn issue_local_token(&self, subject: &str) -> Result<String, String> {
        let _operation = self.operation.lock().await;
        let (lock, mut state) = self.begin_write().await?;
        let grant = Grant {
            id: Uuid::new_v4().to_string(),
            client_id: "local-token".into(),
            subject: subject.into(),
            issuer: self.issuer.clone(),
            audience: self.resource.clone(),
            scopes: vec![OWNER_SCOPE.into()],
            revoked: false,
        };
        let access = random_token();
        state.grants.push(grant.clone());
        state.access.push(Token {
            hash: hash(&access),
            grant_id: grant.id,
            expires_at: now() + LOCAL_ACCESS_TTL,
            revoked: false,
        });
        self.save(lock, state).await?;
        Ok(access)
    }
}

async fn as_metadata(State(service): State<Arc<OAuthService>>) -> Json<Value> {
    Json(json!({
        "issuer": service.issuer,
        "authorization_response_iss_parameter_supported": true,
        "authorization_endpoint": format!("{}/oauth/authorize", service.issuer),
        "token_endpoint": format!("{}/oauth/token", service.issuer),
        "registration_endpoint": format!("{}/oauth/register", service.issuer),
        "revocation_endpoint": format!("{}/oauth/revoke", service.issuer),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "token_endpoint_auth_methods_supported": ["none"],
        "code_challenge_methods_supported": ["S256"],
        "scopes_supported": [OWNER_SCOPE, OFFLINE_SCOPE],
    }))
}
async fn register(
    State(service): State<Arc<OAuthService>>,
    request_id: RequestId,
    headers: HeaderMap,
    body: Result<axum::body::Bytes, BytesRejection>,
) -> Response {
    let body = match body {
        Ok(body) => body,
        Err(error) => {
            return request_id.respond(
                "oauth",
                REGISTER,
                "invalid_request",
                None,
                error.into_response(),
            );
        }
    };
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("application/json"));
    if !content_type {
        let response = (
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            Json(json!({"error":"invalid_client_metadata","error_description":"application/json is required"})),
        )
            .into_response();
        return request_id.respond("oauth", REGISTER, "invalid_request", None, response);
    }
    // Keep RFC 7591 error responses without putting parser text in the journal.
    let form: RegisterForm = match serde_json::from_slice(&body) {
        Ok(form) => form,
        Err(error) => {
            let response = (
                StatusCode::BAD_REQUEST,
                Json(json!({"error":"invalid_client_metadata","error_description":error.to_string()})),
            )
                .into_response();
            return request_id.respond("oauth", REGISTER, "invalid_request", None, response);
        }
    };
    match service.register_client(form).await {
        Ok(value) => {
            let response = (StatusCode::CREATED, Json(&value)).into_response();
            request_id.respond(
                "oauth",
                REGISTER,
                "client_registered",
                value["client_id"].as_str(),
                response,
            )
        }
        Err(error) => {
            let response =
                (StatusCode::BAD_REQUEST, Json(json!({"error":error.wire}))).into_response();
            request_id.respond("oauth", REGISTER, error.reason, None, response)
        }
    }
}
async fn authorize(
    State(service): State<Arc<OAuthService>>,
    request_id: RequestId,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
    query: Result<Query<AuthorizeQuery>, QueryRejection>,
) -> Response {
    let Query(query) = match query {
        Ok(query) => query,
        Err(error) => {
            return request_id.respond(
                "oauth",
                AUTHORIZE,
                "invalid_request",
                None,
                error.into_response(),
            );
        }
    };
    let client_id = query.client_id.clone();
    let state_value = query.state.clone();
    let redirect_uri = query.redirect_uri.clone();
    let (reason, response) = match service.begin(query, &headers).await {
        Ok(transaction) => {
            let response = Html(format!(
            "<html><body><h1>Connect BezHarness</h1><form method=\"post\" action=\"/oauth/consent\"><input type=\"hidden\" name=\"transaction\" value=\"{transaction}\"><input type=\"hidden\" name=\"client_id\" value=\"{}\"><input type=\"hidden\" name=\"redirect_uri\" value=\"{}\"><input type=\"hidden\" name=\"state\" value=\"{}\"><button>Allow</button></form></body></html>",
            html_escape(&client_id),
            html_escape(&redirect_uri),
            html_escape(&state_value),
        ))
        .into_response();
            ("authorization_started", response)
        }
        Err(error) if error.wire == "owner_sso_required" => {
            // Send the browser to owner SSO ourselves: a proxy-level redirect
            // puts the authorize URL into `rd` unencoded, so the SSO keeps only
            // the part before the first `&` and the flow comes back broken.
            let back = format!(
                "{}/oauth/authorize?{}",
                service.issuer(),
                raw.unwrap_or_default()
            );
            let login = std::env::var("AGENT_HERDER_SSO_LOGIN_URL")
                .unwrap_or_else(|_| OWNER_SSO_LOGIN.into());
            match reqwest::Url::parse_with_params(&login, [("rd", back.as_str())]) {
                Ok(url) => (error.reason, Redirect::to(url.as_str()).into_response()),
                Err(_) => ("owner_sso_redirect_invalid", oauth_error(error)),
            }
        }
        Err(error) => (error.reason, oauth_error(error)),
    };
    request_id.respond("oauth", AUTHORIZE, reason, Some(&client_id), response)
}
async fn consent(
    State(service): State<Arc<OAuthService>>,
    request_id: RequestId,
    headers: HeaderMap,
    form: Result<Form<HashMap<String, String>>, FormRejection>,
) -> Response {
    let Form(form) = match form {
        Ok(form) => form,
        Err(error) => {
            return request_id.respond(
                "oauth",
                CONSENT,
                "invalid_request",
                None,
                error.into_response(),
            );
        }
    };
    let client = form.get("client_id").map(String::as_str);
    let (reason, response) = match service.approve(&form, &headers).await {
        Ok((code, redirect_uri)) => {
            let (Some(state), Ok(mut location)) =
                (form.get("state"), reqwest::Url::parse(&redirect_uri))
            else {
                let error = Denied::from("invalid_authorization_transaction");
                return request_id.respond(
                    "oauth",
                    CONSENT,
                    error.reason,
                    client,
                    oauth_error(error),
                );
            };
            let response_param = |key: &str| matches!(key, "code" | "state" | "iss");
            if let Some(query) = location.query()
                && location.query_pairs().any(|(key, _)| response_param(&key))
            {
                // Use decoded names to spot collisions, retaining the original bytes of other pairs.
                let mut decoded = location.query_pairs();
                let retained = query
                    .split('&')
                    .filter(|pair| {
                        pair.is_empty() || decoded.next().is_some_and(|(key, _)| !response_param(&key))
                    })
                    .collect::<Vec<_>>()
                    .join("&");
                location.set_query((!retained.is_empty()).then_some(&retained));
            }
            location
                .query_pairs_mut()
                .append_pair("code", &code)
                .append_pair("state", state)
                .append_pair("iss", service.issuer());
            (
                "consent_granted",
                // The callback must receive a GET, not the owner's consent POST.
                Redirect::to(location.as_str()).into_response(),
            )
        }
        Err(error) => (error.reason, oauth_error(error)),
    };
    request_id.respond("oauth", CONSENT, reason, client, response)
}
async fn token(
    State(service): State<Arc<OAuthService>>,
    request_id: RequestId,
    headers: HeaderMap,
    form: Result<Form<TokenForm>, FormRejection>,
) -> Response {
    let Form(mut form) = match form {
        Ok(form) => form,
        Err(error) => {
            return request_id.respond(
                "oauth",
                TOKEN,
                "invalid_request",
                None,
                error.into_response(),
            );
        }
    };
    if form.client_id.is_empty() {
        match basic_client_id(&headers) {
            Some(id) => form.client_id = id,
            None => {
                let response = (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({"error":"invalid_client"})),
                )
                    .into_response();
                let reason = if headers.contains_key(header::AUTHORIZATION) {
                    "malformed_client_authorization"
                } else {
                    "missing_client_id"
                };
                return request_id.respond("oauth", TOKEN, reason, None, response);
            }
        }
    }
    let client_id = form.client_id.clone();
    let result = if form.grant_type == "authorization_code" {
        service.exchange(form).await
    } else if form.grant_type == "refresh_token" {
        service.refresh(form).await
    } else {
        Err(Denied::new(
            "unsupported_grant_type",
            "unsupported_grant_type",
        ))
    };
    let (reason, response) = match result {
        Ok(value) => ("token_issued", Json(value).into_response()),
        Err(error) => (
            error.reason,
            (StatusCode::BAD_REQUEST, Json(json!({"error":error.wire}))).into_response(),
        ),
    };
    request_id.respond("oauth", TOKEN, reason, Some(&client_id), response)
}

pub(crate) fn oauth_error(error: Denied) -> Response {
    let status = match error.wire.as_str() {
        "owner_sso_required" => StatusCode::UNAUTHORIZED,
        "owner_sso_unavailable" => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::BAD_REQUEST,
    };
    (status, Json(json!({"error":error.wire}))).into_response()
}
async fn revoke(
    State(service): State<Arc<OAuthService>>,
    request_id: RequestId,
    form: Result<Form<RevokeForm>, FormRejection>,
) -> Response {
    let Form(form) = match form {
        Ok(form) => form,
        Err(error) => {
            return request_id.respond(
                "oauth",
                REVOKE,
                "invalid_request",
                None,
                error.into_response(),
            );
        }
    };
    let _operation = service.operation.lock().await;
    let reason = match service.begin_write().await {
        Ok((lock, mut state)) => {
            let digest = hash(&form.token);
            let grant_id = state
                .access
                .iter()
                .find(|token| token.hash == digest)
                .map(|token| token.grant_id.clone())
                .or_else(|| {
                    state
                        .refresh
                        .iter()
                        .find(|token| token.hash == digest)
                        .map(|token| token.grant_id.clone())
                });
            if let Some(grant_id) = grant_id.filter(|id| {
                state
                    .grants
                    .iter()
                    .any(|grant| grant.id == *id && grant.client_id == form.client_id)
            }) {
                for grant in &mut state.grants {
                    if grant.id == grant_id {
                        grant.revoked = true;
                    }
                }
                for token in &mut state.access {
                    if token.grant_id == grant_id {
                        token.revoked = true;
                    }
                }
                for token in &mut state.refresh {
                    if token.grant_id == grant_id {
                        token.revoked = true;
                    }
                }
                match service.save(lock, state).await {
                    Ok(()) => "token_revoked",
                    Err(error) => Denied::from(error).reason,
                }
            } else {
                "no_matching_grant"
            }
        }
        Err(error) => Denied::from(error).reason,
    };
    request_id.respond(
        "oauth",
        REVOKE,
        reason,
        Some(&form.client_id),
        StatusCode::OK.into_response(),
    )
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn allowed_redirect_uri(value: &str) -> bool {
    let Ok(uri) = reqwest::Url::parse(value) else {
        return false;
    };
    if uri.username() != "" || uri.password().is_some() || uri.fragment().is_some() {
        return false;
    }
    match uri.scheme() {
        "https" => uri.host_str().is_some(),
        "http" => matches!(
            uri.host_str(),
            Some("127.0.0.1" | "localhost" | "[::1]" | "::1")
        ),
        _ => false,
    }
}

/// Loopback redirects (RFC 8252 §7.3) match regardless of port: native
/// clients such as Claude Code pick an ephemeral port per session.
fn same_redirect(registered: &str, requested: &str) -> bool {
    if registered == requested {
        return true;
    }
    let (Ok(mut a), Ok(mut b)) = (
        reqwest::Url::parse(registered),
        reqwest::Url::parse(requested),
    ) else {
        return false;
    };
    let loopback = |u: &reqwest::Url| {
        u.scheme() == "http" && matches!(u.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
    };
    if !loopback(&a) || !loopback(&b) {
        return false;
    }
    let _ = a.set_port(None);
    let _ = b.set_port(None);
    a == b
}

fn basic_client_id(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, encoded) = value.split_once(char::is_whitespace)?;
    if !scheme.eq_ignore_ascii_case("Basic") {
        return None;
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded.trim())
        .ok()?;
    let text = String::from_utf8(decoded).ok()?;
    let id = text.split(':').next()?.trim();
    (!id.is_empty()).then(|| id.to_owned())
}

fn random_token() -> String {
    let bytes = *Uuid::new_v4().as_bytes();
    URL_SAFE_NO_PAD.encode([bytes, *Uuid::new_v4().as_bytes()].concat())
}
fn hash(value: &str) -> String {
    Sha256::digest(value.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}
fn verify_pkce(verifier: &str, challenge: &str) -> bool {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())) == challenge
}
fn scopes(value: Option<&str>) -> Result<Vec<String>, String> {
    let mut values: Vec<String> = value
        .unwrap_or(OWNER_SCOPE)
        .split_ascii_whitespace()
        .map(str::to_owned)
        .collect();
    if !values.iter().any(|s| s == OWNER_SCOPE) {
        return Err("invalid_scope".into());
    }
    if !values.iter().any(|s| s == OFFLINE_SCOPE) {
        values.push(OFFLINE_SCOPE.into());
    }
    if values
        .iter()
        .all(|s| s == OWNER_SCOPE || s == OFFLINE_SCOPE)
    {
        Ok(values)
    } else {
        Err("invalid_scope".into())
    }
}
fn same_scopes(value: &str, expected: &[String]) -> bool {
    let mut actual: Vec<&str> = value.split_ascii_whitespace().collect();
    actual.sort_unstable();
    let mut wanted: Vec<&str> = expected.iter().map(String::as_str).collect();
    wanted.sort_unstable();
    actual == wanted
}
fn html_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHATGPT_REDIRECT: &str = "https://chatgpt.com/connector_platform_oauth_redirect";

    #[tokio::test]
    async fn warm_readers_see_grants_from_independent_writers() {
        let root = tempfile::tempdir().unwrap();
        let service = || {
            OAuthService::new(
                root.path().join("oauth.json"),
                "https://agent.example".into(),
                "https://agent.example/mcp".into(),
            )
        };
        let (reader, first, second) = (service(), service(), service());
        for service in [&reader, &first, &second] {
            assert_eq!(service.verify_access_token("fixture-missing").await.unwrap(), None);
        }
        let (one, two) = tokio::join!(
            first.issue_local_token("owner"),
            second.issue_local_token("owner"),
        );
        let (one, two) = (one.unwrap(), two.unwrap());
        let cold = service();
        assert!(
            cold.verify_access_token(&one).await.unwrap().is_some()
                && cold.verify_access_token(&two).await.unwrap().is_some(),
            "a writer lost the other writer's grant"
        );
        assert!(
            reader.verify_access_token(&one).await.unwrap().is_some()
                && reader.verify_access_token(&two).await.unwrap().is_some(),
            "warm verifier missed a committed grant"
        );
        assert!(Arc::ptr_eq(&reader.load().await.unwrap(), &reader.load().await.unwrap()));
        let response = revoke(
            State(Arc::new(first)),
            RequestId::new(),
            Ok(Form(RevokeForm {
                client_id: "local-token".into(),
                token: one.clone(),
            })),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(reader.verify_access_token(&one).await.unwrap(), None);
        assert!(reader.verify_access_token(&two).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn pkce_exchange_persists_and_refresh_replay_revokes_grant() {
        let root = tempfile::tempdir().unwrap();
        let open = || {
            OAuthService::new(
                root.path().join("oauth.json"),
                "https://agent.example".into(),
                "https://agent.example/mcp".into(),
            )
        };
        let (service, other) = (open(), open());
        let client = service
            .register_client(RegisterForm {
                redirect_uris: vec![CHATGPT_REDIRECT.into()],
                client_name: Some("test".into()),
                token_endpoint_auth_method: Some("none".into()),
                grant_types: None,
                response_types: None,
                application_type: None,
            })
            .await
            .unwrap();
        let client_id = client["client_id"].as_str().unwrap().to_owned();
        let verifier = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-._~";
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let (lock, mut state) = service.begin_write().await.unwrap();
        state.codes.push(Code {
            hash: hash("code"),
            client_id: client_id.clone(),
            redirect_uri: CHATGPT_REDIRECT.into(),
            challenge,
            resource: service.resource.clone(),
            scopes: vec![OWNER_SCOPE.into(), OFFLINE_SCOPE.into()],
            subject: "owner".into(),
            expires_at: now() + CODE_TTL,
        });
        service.save(lock, state).await.unwrap();
        let (tokens, bearer) = tokio::join!(
            service.exchange(TokenForm {
                grant_type: "authorization_code".into(),
                client_id: client_id.clone(),
                code: Some("code".into()),
                redirect_uri: Some(CHATGPT_REDIRECT.into()),
                code_verifier: Some(verifier.into()),
                refresh_token: None,
                resource: Some(service.resource.clone()),
                scope: None,
            }),
            other.issue_local_token("owner"),
        );
        let tokens = tokens.unwrap();
        let bearer = bearer.unwrap();
        let access = tokens["access_token"].as_str().unwrap();
        let refresh = tokens["refresh_token"].as_str().unwrap().to_owned();
        assert_eq!(
            service.verify_access_token(access).await.unwrap(),
            Some(client_id.clone())
        );
        let rotated = other
            .refresh(TokenForm {
                grant_type: "refresh_token".into(),
                client_id: client_id.clone(),
                code: None,
                redirect_uri: None,
                code_verifier: None,
                refresh_token: Some(refresh.clone()),
                resource: Some(service.resource.clone()),
                scope: None,
            })
            .await
            .unwrap();
        assert_ne!(rotated["refresh_token"], refresh);
        assert!(
            service
                .refresh(TokenForm {
                    grant_type: "refresh_token".into(),
                    client_id,
                    code: None,
                    redirect_uri: None,
                    code_verifier: None,
                    refresh_token: Some(refresh),
                    resource: Some(service.resource.clone()),
                    scope: None
                })
                .await
                .is_err()
        );
        assert_eq!(service.verify_access_token(access).await.unwrap(), None);
        assert!(other.verify_access_token(&bearer).await.unwrap().is_some());
    }

    async fn serve(router: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn connector_callbacks_complete_with_the_discovered_issuer() {
        let sso = serve(Router::new().route(
            "/check",
            get(|headers: HeaderMap| async move {
                if headers.get(header::COOKIE).is_some_and(|c| c == "sso=ok") {
                    (StatusCode::NO_CONTENT, [("X-GPTAdmin-User", "owner")]).into_response()
                } else {
                    StatusCode::UNAUTHORIZED.into_response()
                }
            }),
        ))
        .await;
        // SAFETY: the only test in this crate that reads these variables.
        unsafe {
            std::env::set_var("AGENT_HERDER_SSO_CHECK_URL", format!("{sso}/check"));
            std::env::set_var("AGENT_HERDER_SSO_LOGIN_URL", "https://sso.example/login");
        }
        let root = tempfile::tempdir().unwrap();
        let mut service = OAuthService::new(
            root.path().join("oauth.json"),
            "https://agent.example".into(),
            "https://agent.example/mcp".into(),
        );
        service.legacy_registry = Some(root.path().join("mcp-oauth-tokens.json"));
        let service = Arc::new(service);
        service.set_owner_subject("owner".into()).await;
        let base = serve(service.clone().routes()).await;
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();

        let mut discovery = Vec::new();
        for path in [
            "/.well-known/oauth-authorization-server",
            "/.well-known/oauth-authorization-server/mcp",
        ] {
            let meta: Value = http
                .get(format!("{base}{path}"))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(meta["issuer"], "https://agent.example");
            discovery.push(meta);
        }

        const CLAUDE: &str = "https://claude.ai/api/mcp/auth_callback";
        let reg = http
            .post(format!("{base}/oauth/register"))
            .json(&json!({"client_name":"Claude","redirect_uris":[CLAUDE],"grant_types":["authorization_code","refresh_token"],"response_types":["code"],"token_endpoint_auth_method":"client_secret_post","scope":"agent-herder:owner offline_access"}))
            .send()
            .await
            .unwrap();
        assert_eq!(reg.status(), StatusCode::CREATED);
        let reg: Value = reg.json().await.unwrap();
        assert_eq!(reg["token_endpoint_auth_method"], "none");
        let client_id = reg["client_id"].as_str().unwrap().to_owned();
        let callback = format!(
            "{}/callback",
            serve(Router::new().route("/callback", get(|| async { StatusCode::NO_CONTENT }),)).await
        );
        let browser = reqwest::Client::builder().no_proxy().build().unwrap();
        let legacy = root.path().join("mcp-oauth-tokens.json");
        std::fs::write(&legacy, json!({"schemaVersion":1,"clients":[{"clientId":"ahc_fixture","redirectUri":CHATGPT_REDIRECT},{"clientId":"ahc_loopback","redirectUri":callback}]}).to_string()).unwrap();
        std::fs::set_permissions(&legacy, std::fs::Permissions::from_mode(0o600)).unwrap();
        for (client_id, redirect, accepted) in [
            ("ahc_loopback".into(), callback.as_str(), true),
            (client_id, CLAUDE, true),
            ("ahc_fixture".into(), CHATGPT_REDIRECT, true),
            ("ahc_fixture".into(), CLAUDE, false),
            ("ahc_unknown".into(), CHATGPT_REDIRECT, false),
        ] {
            let verifier = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-._~";
            let state = "fixture+state /=%";
            let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
            let mut authorize = reqwest::Url::parse(&format!("{base}/oauth/authorize")).unwrap();
            authorize
                .query_pairs_mut()
                .append_pair("response_type", "code")
                .append_pair("client_id", &client_id)
                .append_pair("redirect_uri", redirect)
                .append_pair("code_challenge", &challenge)
                .append_pair("code_challenge_method", "S256")
                .append_pair("state", state)
                .append_pair("scope", "agent-herder:owner offline_access");
            if redirect == CHATGPT_REDIRECT {
                authorize
                    .query_pairs_mut()
                    .append_pair("resource", service.resource());
            }

            // Not signed in: we redirect to SSO with the whole authorize URL in rd.
            let anon = http.get(authorize.clone()).send().await.unwrap();
            assert_eq!(anon.status(), StatusCode::SEE_OTHER);
            let login =
                reqwest::Url::parse(anon.headers()[header::LOCATION].to_str().unwrap()).unwrap();
            let rd = login
                .query_pairs()
                .find(|(k, _)| k == "rd")
                .unwrap()
                .1
                .into_owned();
            assert!(rd.starts_with("https://agent.example/oauth/authorize?"));
            assert!(rd.contains(&client_id) && rd.contains("code_challenge_method=S256"));

            let page = http
                .get(authorize)
                .header(header::COOKIE, "sso=ok")
                .send()
                .await
                .unwrap();
            if !accepted {
                assert_eq!(page.status(), StatusCode::BAD_REQUEST);
                assert!(!page.headers().contains_key(header::LOCATION));
                assert_eq!(
                    page.json::<Value>().await.unwrap()["error"],
                    "invalid_client"
                );
                continue;
            }
            assert_eq!(page.status(), StatusCode::OK);
            let html = page.text().await.unwrap();
            assert!(html.contains("<h1>Connect BezHarness</h1>"));
            let transaction = html
                .split_once("name=\"transaction\" value=\"")
                .and_then(|(_, rest)| rest.split('"').next())
                .unwrap()
                .to_owned();
            let form = [
                ("transaction", transaction.as_str()),
                ("client_id", client_id.as_str()),
                ("redirect_uri", redirect),
                ("state", state),
            ];
            let denied = http
                .post(format!("{base}/oauth/consent"))
                .form(&form)
                .send()
                .await
                .unwrap();
            assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
            assert!(!denied.headers().contains_key(header::LOCATION));
            let mut tampered = form;
            tampered[3].1 = "wrong-state";
            let invalid = http
                .post(format!("{base}/oauth/consent"))
                .header(header::COOKIE, "sso=ok")
                .form(&tampered)
                .send()
                .await
                .unwrap();
            assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
            assert!(!invalid.headers().contains_key(header::LOCATION));
            let back_status = if redirect == callback {
                &browser
            } else {
                &http
            };
            let consent = back_status
                .post(format!("{base}/oauth/consent"))
                .header(header::COOKIE, "sso=ok")
                .form(&form)
                .send()
                .await
                .unwrap();
            let back = if redirect == callback {
                assert_eq!(
                    consent.status(),
                    StatusCode::NO_CONTENT,
                    "callback must receive GET, not the consent POST"
                );
                consent.url().clone()
            } else {
                assert_eq!(consent.status(), StatusCode::SEE_OTHER);
                reqwest::Url::parse(consent.headers()[header::LOCATION].to_str().unwrap()).unwrap()
            };
            let mut returned_redirect = back.clone();
            returned_redirect.set_query(None);
            assert_eq!(returned_redirect.as_str(), redirect);
            let returned_issuers: Vec<_> = back
                .query_pairs()
                .filter_map(|(k, v)| (k == "iss").then_some(v))
                .collect();
            assert_eq!(returned_issuers, [service.issuer()]);
            let returned_states: Vec<_> = back
                .query_pairs()
                .filter_map(|(k, v)| (k == "state").then_some(v))
                .collect();
            assert_eq!(returned_states, [state]);
            let code = back
                .query_pairs()
                .find(|(k, _)| k == "code")
                .unwrap()
                .1
                .into_owned();

            let mut exchange = vec![
                ("grant_type", "authorization_code"),
                ("code", code.as_str()),
                ("redirect_uri", redirect),
                ("code_verifier", verifier),
            ];
            let token = http.post(format!("{base}/oauth/token"));
            let token = if redirect == CHATGPT_REDIRECT {
                exchange.extend([
                    ("client_id", client_id.as_str()),
                    ("resource", service.resource()),
                ]);
                let mut wrong_resource = exchange.clone();
                wrong_resource.last_mut().unwrap().1 = "https://agent.example/other";
                let rejected = http
                    .post(format!("{base}/oauth/token"))
                    .form(&wrong_resource)
                    .send()
                    .await
                    .unwrap();
                assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);
                token
            } else {
                token.basic_auth(&client_id, Some(""))
            };
            let tokens = token.form(&exchange).send().await.unwrap();
            assert_eq!(tokens.status(), StatusCode::OK);
            let tokens: Value = tokens.json().await.unwrap();
            assert_eq!(
                service
                    .verify_access_token(tokens["access_token"].as_str().unwrap())
                    .await
                    .unwrap()
                    .as_deref(),
                Some(client_id.as_str())
            );
        }
        for meta in discovery {
            assert_eq!(meta["authorization_response_iss_parameter_supported"], true);
        }
    }

    #[test]
    fn loopback_redirect_ignores_port() {
        assert!(same_redirect("http://localhost:3118/callback", "http://localhost:4200/callback"));
        assert!(same_redirect("http://127.0.0.1/callback", "http://127.0.0.1:9/callback"));
        assert!(!same_redirect("http://localhost:1/callback", "http://localhost:1/other"));
        assert!(!same_redirect("https://a.example:1/cb", "https://a.example:2/cb"));
    }

    #[test]
    fn basic_client_id_accepts_case_insensitive_auth_scheme() {
        let mut headers = HeaderMap::new();
        let encoded = base64::engine::general_purpose::STANDARD.encode("registered-client:");
        headers.insert(header::AUTHORIZATION, format!("BASIC {encoded}").parse().unwrap());

        assert_eq!(basic_client_id(&headers).as_deref(), Some("registered-client"));
    }
}
