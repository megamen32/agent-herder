use axum::{
    Form, Json, Router,
    extract::{Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::{
    collections::HashMap,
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
const OWNER_SSO_CHECK: &str = "http://127.0.0.1:18991/check";

#[derive(Clone)]
pub struct OAuthService {
    path: PathBuf,
    issuer: String,
    resource: String,
    state: Arc<Mutex<Option<Store>>>,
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
#[derive(Clone, Serialize, Deserialize)]
struct Client {
    client_id: String,
    client_name: String,
    redirect_uri: String,
    created_at: u64,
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
    resource: String,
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
    client_id: String,
    code: Option<String>,
    redirect_uri: Option<String>,
    code_verifier: Option<String>,
    refresh_token: Option<String>,
    resource: String,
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
    pub async fn set_owner_subject(&self, subject: String) {
        *self.owner_subject.lock().await = subject;
    }
    pub fn routes(self: Arc<Self>) -> Router {
        Router::new()
            .route("/.well-known/oauth-authorization-server", get(as_metadata))
            .route("/oauth/register", post(register))
            .route("/oauth/authorize", get(authorize))
            .route("/oauth/consent", post(consent))
            .route("/oauth/token", post(token))
            .route("/oauth/revoke", post(revoke))
            .with_state(self)
    }
    async fn load(&self) -> Result<Store, String> {
        let mut guard = self.state.lock().await;
        if let Some(state) = guard.clone() {
            return Ok(state);
        }
        let state = match tokio::fs::read(&self.path).await {
            Ok(bytes) => {
                serde_json::from_slice(&bytes).map_err(|_| "oauth_store_invalid".to_owned())?
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Store::default(),
            Err(_) => return Err("oauth_store_unavailable".into()),
        };
        *guard = Some(state.clone());
        Ok(state)
    }
    async fn save(&self, state: Store) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|_| "oauth_store_unavailable")?;
        }
        let tmp = self.path.with_extension(format!("tmp-{}", Uuid::new_v4()));
        tokio::fs::write(
            &tmp,
            serde_json::to_vec_pretty(&state).map_err(|_| "oauth_store_unavailable")?,
        )
        .await
        .map_err(|_| "oauth_store_unavailable")?;
        #[cfg(unix)]
        tokio::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))
            .await
            .map_err(|_| "oauth_store_unavailable")?;
        tokio::fs::rename(&tmp, &self.path)
            .await
            .map_err(|_| "oauth_store_unavailable")?;
        *self.state.lock().await = Some(state);
        Ok(())
    }
    async fn register_client(&self, form: RegisterForm) -> Result<Value, String> {
        let _operation = self.operation.lock().await;
        if form.redirect_uris.len() != 1
            || !allowed_redirect_uri(&form.redirect_uris[0])
            || form
                .token_endpoint_auth_method
                .as_deref()
                .is_some_and(|v| v != "none")
            || form.grant_types.as_deref().is_some_and(|v| {
                v.len() != 2
                    || !v.iter().any(|item| item == "authorization_code")
                    || !v.iter().any(|item| item == "refresh_token")
            })
            || form
                .response_types
                .as_deref()
                .is_some_and(|v| v != ["code"])
            || form.application_type.as_deref().is_some_and(|v| v != "web")
        {
            return Err("invalid_client_metadata".into());
        }
        let redirect_uri = form.redirect_uris[0].clone();
        let mut state = self.load().await?;
        let client = Client {
            client_id: format!("ahc_{}", random_token()),
            client_name: form
                .client_name
                .unwrap_or_else(|| "ChatGPT custom MCP".into()),
            redirect_uri,
            created_at: now(),
        };
        state.clients.push(client.clone());
        self.save(state).await?;
        Ok(
            json!({"client_id":client.client_id,"client_id_issued_at":client.created_at,"client_name":client.client_name,"redirect_uris":[client.redirect_uri],"grant_types":["authorization_code","refresh_token"],"response_types":["code"],"token_endpoint_auth_method":"none"}),
        )
    }
    async fn begin(&self, q: AuthorizeQuery, headers: &HeaderMap) -> Result<String, String> {
        let _operation = self.operation.lock().await;
        if q.response_type != "code"
            || !allowed_redirect_uri(&q.redirect_uri)
            || q.code_challenge_method != "S256"
            || q.code_challenge.len() != 43
            || q.resource != self.resource
            || q.state.is_empty()
        {
            return Err("invalid_request".into());
        }
        let scopes = scopes(q.scope.as_deref())?;
        self.check_owner(headers).await?;
        let mut state = self.load().await?;
        let client_row = state
            .clients
            .iter()
            .find(|c| c.client_id == q.client_id && c.redirect_uri == q.redirect_uri)
            .ok_or("invalid_client")?;
        let transaction = random_token();
        state.transactions.push(Transaction {
            hash: hash(&transaction),
            client_id: client_row.client_id.clone(),
            redirect_uri: q.redirect_uri,
            challenge: q.code_challenge,
            resource: q.resource,
            scopes,
            state_hash: hash(&q.state),
            expires_at: now() + TRANSACTION_TTL,
        });
        self.save(state).await?;
        Ok(transaction)
    }
    async fn check_owner(&self, headers: &HeaderMap) -> Result<(), String> {
        let owner = headers
            .get(header::COOKIE)
            .and_then(|v| v.to_str().ok())
            .filter(|v| !v.is_empty())
            .ok_or("owner_sso_required")?;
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
        let identity = response
            .headers()
            .get("X-GPTAdmin-User")
            .and_then(|value| value.to_str().ok());
        let expected = self.owner_subject.lock().await;
        if response.status() != StatusCode::NO_CONTENT || identity != Some(expected.as_str()) {
            return Err("owner_sso_required".into());
        }
        Ok(())
    }
    async fn approve(
        &self,
        form: HashMap<String, String>,
        headers: &HeaderMap,
    ) -> Result<(String, String), String> {
        let _operation = self.operation.lock().await;
        self.check_owner(headers).await?;
        let transaction = form
            .get("transaction")
            .ok_or("invalid_authorization_transaction")?;
        let client_id = form
            .get("client_id")
            .ok_or("invalid_authorization_transaction")?;
        let redirect = form
            .get("redirect_uri")
            .ok_or("invalid_authorization_transaction")?;
        let state_value = form
            .get("state")
            .ok_or("invalid_authorization_transaction")?;
        let mut state = self.load().await?;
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
            .ok_or("invalid_authorization_transaction")?;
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
        self.save(state).await?;
        Ok((code, redirect_uri))
    }
    async fn exchange(&self, form: TokenForm) -> Result<Value, String> {
        let _operation = self.operation.lock().await;
        let mut state = self.load().await?;
        let code_value = form.code.as_deref().ok_or("invalid_grant")?;
        let index = state
            .codes
            .iter()
            .position(|c| c.hash == hash(code_value))
            .ok_or("invalid_grant")?;
        let code = state.codes[index].clone();
        if code.client_id != form.client_id
            || form.redirect_uri.as_deref() != Some(&code.redirect_uri)
            || form.resource != code.resource
            || !verify_pkce(
                form.code_verifier.as_deref().ok_or("invalid_grant")?,
                &code.challenge,
            )
            || form
                .scope
                .as_deref()
                .is_some_and(|scope| !same_scopes(scope, &code.scopes))
        {
            return Err("invalid_grant".into());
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
        self.save(state).await?;
        Ok(
            json!({"access_token":access,"token_type":"Bearer","expires_in":ACCESS_TTL,"refresh_token":refresh,"scope":grant.scopes.join(" ")}),
        )
    }
    async fn refresh(&self, form: TokenForm) -> Result<Value, String> {
        let _operation = self.operation.lock().await;
        let mut state = self.load().await?;
        let digest = hash(form.refresh_token.as_deref().ok_or("invalid_grant")?);
        let index = state
            .refresh
            .iter()
            .position(|r| r.hash == digest && !r.revoked && r.expires_at > now())
            .ok_or("invalid_grant")?;
        let grant_id = state.refresh[index].grant_id.clone();
        let grant = state
            .grants
            .iter()
            .find(|g| g.id == grant_id && g.client_id == form.client_id && !g.revoked)
            .cloned()
            .ok_or("invalid_grant")?;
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
            self.save(state).await?;
            return Err("invalid_grant".into());
        }
        if form
            .scope
            .as_deref()
            .is_some_and(|scope| !same_scopes(scope, &grant.scopes))
        {
            return Err("invalid_grant".into());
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
        self.save(state).await?;
        Ok(
            json!({"access_token":access,"token_type":"Bearer","expires_in":ACCESS_TTL,"refresh_token":refresh,"scope":grant.scopes.join(" ")}),
        )
    }
    pub async fn verify_access_token(&self, value: &str) -> bool {
        let state = match self.load().await {
            Ok(s) => s,
            Err(_) => return false,
        };
        state
            .access
            .iter()
            .find(|t| t.hash == hash(value) && !t.revoked && t.expires_at > now())
            .and_then(|t| {
                state.grants.iter().find(|g| {
                    g.id == t.grant_id
                        && !g.revoked
                        && g.issuer == self.issuer
                        && g.audience == self.resource
                        && g.scopes.iter().any(|s| s == OWNER_SCOPE)
                })
            })
            .is_some()
    }

    pub async fn issue_local_token(&self, subject: &str) -> Result<String, String> {
        let _operation = self.operation.lock().await;
        let mut state = self.load().await?;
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
        self.save(state).await?;
        Ok(access)
    }
}

async fn as_metadata(State(service): State<Arc<OAuthService>>) -> Json<Value> {
    Json(
        json!({"issuer":service.issuer,"authorization_endpoint":format!("{}/oauth/authorize",service.issuer),"token_endpoint":format!("{}/oauth/token",service.issuer),"registration_endpoint":format!("{}/oauth/register",service.issuer),"revocation_endpoint":format!("{}/oauth/revoke",service.issuer),"response_types_supported":["code"],"grant_types_supported":["authorization_code","refresh_token"],"token_endpoint_auth_methods_supported":["none"],"code_challenge_methods_supported":["S256"],"scopes_supported":[OWNER_SCOPE,OFFLINE_SCOPE]}),
    )
}
async fn register(
    State(service): State<Arc<OAuthService>>,
    Json(form): Json<RegisterForm>,
) -> Response {
    match service.register_client(form).await {
        Ok(value) => (StatusCode::CREATED, Json(value)).into_response(),
        Err(error) => (StatusCode::BAD_REQUEST, Json(json!({"error":error}))).into_response(),
    }
}
async fn authorize(
    State(service): State<Arc<OAuthService>>,
    headers: HeaderMap,
    Query(query): Query<AuthorizeQuery>,
) -> Response {
    let client_id = query.client_id.clone();
    let state_value = query.state.clone();
    let redirect_uri = query.redirect_uri.clone();
    match service.begin(query, &headers).await {
        Ok(transaction) => Html(format!(
            "<html><body><h1>Connect Agent Herder</h1><form method=\"post\" action=\"/oauth/consent\"><input type=\"hidden\" name=\"transaction\" value=\"{transaction}\"><input type=\"hidden\" name=\"client_id\" value=\"{}\"><input type=\"hidden\" name=\"redirect_uri\" value=\"{}\"><input type=\"hidden\" name=\"state\" value=\"{}\"><button>Allow</button></form></body></html>",
            html_escape(&client_id),
            html_escape(&redirect_uri),
            html_escape(&state_value),
        ))
        .into_response(),
        Err(error) => oauth_error(error),
    }
}
async fn consent(
    State(service): State<Arc<OAuthService>>,
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    match service.approve(form.clone(), &headers).await {
        Ok((code, redirect_uri)) => {
            let Some(state) = form.get("state") else {
                return oauth_error("invalid_authorization_transaction".into());
            };
            let Ok(mut location) = reqwest::Url::parse(&redirect_uri) else {
                return oauth_error("invalid_authorization_transaction".into());
            };
            location
                .query_pairs_mut()
                .append_pair("code", &code)
                .append_pair("state", state)
                .append_pair("iss", service.issuer());
            Redirect::temporary(location.as_str()).into_response()
        }
        Err(error) => oauth_error(error),
    }
}
async fn token(State(service): State<Arc<OAuthService>>, Form(form): Form<TokenForm>) -> Response {
    let result = if form.grant_type == "authorization_code" {
        service.exchange(form).await
    } else if form.grant_type == "refresh_token" {
        service.refresh(form).await
    } else {
        Err("unsupported_grant_type".into())
    };
    match result {
        Ok(value) => Json(value).into_response(),
        Err(error) => (StatusCode::BAD_REQUEST, Json(json!({"error":error}))).into_response(),
    }
}

fn oauth_error(error: String) -> Response {
    let status = match error.as_str() {
        "owner_sso_required" => StatusCode::UNAUTHORIZED,
        "owner_sso_unavailable" => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::BAD_REQUEST,
    };
    (status, Json(json!({"error":error}))).into_response()
}
async fn revoke(
    State(service): State<Arc<OAuthService>>,
    Form(form): Form<RevokeForm>,
) -> Response {
    let _operation = service.operation.lock().await;
    if let Ok(mut state) = service.load().await {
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
            let _ = service.save(state).await;
        }
    }
    StatusCode::OK.into_response()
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
    async fn pkce_exchange_persists_and_refresh_replay_revokes_grant() {
        let root = tempfile::tempdir().unwrap();
        let service = OAuthService::new(
            root.path().join("oauth.json"),
            "https://agent.example".into(),
            "https://agent.example/mcp".into(),
        );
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
        let mut state = service.load().await.unwrap();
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
        service.save(state).await.unwrap();
        let tokens = service
            .exchange(TokenForm {
                grant_type: "authorization_code".into(),
                client_id: client_id.clone(),
                code: Some("code".into()),
                redirect_uri: Some(CHATGPT_REDIRECT.into()),
                code_verifier: Some(verifier.into()),
                refresh_token: None,
                resource: service.resource.clone(),
                scope: None,
            })
            .await
            .unwrap();
        let access = tokens["access_token"].as_str().unwrap();
        let refresh = tokens["refresh_token"].as_str().unwrap().to_owned();
        assert!(service.verify_access_token(access).await);
        let rotated = service
            .refresh(TokenForm {
                grant_type: "refresh_token".into(),
                client_id: client_id.clone(),
                code: None,
                redirect_uri: None,
                code_verifier: None,
                refresh_token: Some(refresh.clone()),
                resource: service.resource.clone(),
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
                    resource: service.resource.clone(),
                    scope: None
                })
                .await
                .is_err()
        );
        assert!(!service.verify_access_token(access).await);
    }
}
