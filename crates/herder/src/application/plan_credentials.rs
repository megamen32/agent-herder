//! Quota credentials gathered from the stores where the user already signed
//! in: herder's own env/file, OpenCode's `auth.json`, OmniRoute connections
//! and OpenCodex accounts. A token never leaves this module: an account is
//! published under an opaque `backend_id`, only the `*_entries` readers do
//! I/O, and every choice (dedupe, ordering, parsing) is a pure function.
use super::account_names::email;
use super::router_quota::backend_id;
use crate::adapters::opencode_auth::Stored;
use crate::application::read_cache::{self, Memo, sqlite_files};
use serde_json::Value;
use std::{path::PathBuf, sync::OnceLock, time::Instant};

/// One provider read runs per account; a runaway store must not turn one lens
/// reading into a request storm.
pub const MAX_ACCOUNTS: usize = 16;

#[derive(Debug, Clone, PartialEq)]
pub struct Credential {
    pub backend_id: String,
    pub token: String,
    pub account: Option<String>,
    /// The herder-own key (env, file or OpenCode) whose answer is today's
    /// headline; store-discovered accounts never take that place.
    pub primary: bool,
    /// The name its store gives it, never an e-mail.
    pub label: Option<String>,
    pub email: Option<String>,
}

/// One store row reduced to a token and, for Codex, the ChatGPT account id.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Entry {
    pub id: String,
    pub token: Option<String>,
    pub account: Option<String>,
    pub label: Option<String>,
    pub email: Option<String>,
}

impl Entry {
    /// Under the name of its store, which people also use for the e-mail.
    fn named(mut self, name: Option<&str>) -> Self {
        let name = name.map(str::trim).filter(|n| !n.is_empty());
        self.email = name.and_then(email).or(self.email);
        self.label = name.filter(|n| !n.contains('@')).map(str::to_owned).or(self.label);
        self
    }
}

fn setting(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|s| !s.trim().is_empty())
}

/// Pure: one store entry becomes a credential with a token-derived opaque id.
fn cred(entry: Entry, primary: bool) -> Option<Credential> {
    let token = entry.token?.trim().to_owned();
    (!token.is_empty()).then(|| Credential {
        backend_id: backend_id("key", &token),
        token,
        account: entry.account,
        primary,
        label: entry.label,
        email: entry.email,
    })
}

/// Pure: the same token found in several stores is one account; the first
/// (highest-priority) source wins, order preserved, pool size capped. A name
/// or an e-mail only a later source knows is kept.
pub fn dedupe(entries: Vec<Credential>) -> Vec<Credential> {
    let mut rows: Vec<Credential> = Vec::new();
    for entry in entries {
        if let Some(first) = rows.iter_mut().find(|row| row.token == entry.token) {
            first.label = first.label.take().or(entry.label);
            first.email = first.email.take().or(entry.email);
        } else {
            rows.push(entry);
        }
    }
    rows.truncate(MAX_ACCOUNTS);
    rows
}

/// Pure: OmniRoute connection rows (id, access_token, api_key) -> entries.
/// An OAuth row carries the access token, an apikey row the api key. A key
/// the router keeps encrypted is of no use here: its account is read by the
/// router itself (`plan_accounts`).
pub fn omni_entries(rows: &[(String, Option<String>, Option<String>)]) -> Vec<Entry> {
    rows.iter()
        .filter(|(_, access, api)| ![access, api].into_iter().flatten().any(|t| t.starts_with("enc:")))
        .map(|(id, access, api)| Entry {
            id: id.clone(),
            token: access
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_owned)
                .or_else(|| {
                    api.as_deref()
                        .map(str::trim)
                        .filter(|t| !t.is_empty())
                        .map(str::to_owned)
                }),
            ..Entry::default()
        })
        .collect()
}

/// Pure: OpenCodex `codex-accounts.json` -> live account entries. A deleted
/// account has `deletedAt` and usually no credential left; both are skipped.
pub fn ocx_entries(raw: &Value) -> Vec<Entry> {
    raw.as_object()
        .map(|accounts| {
            accounts
                .iter()
                .filter(|(_, v)| v.get("deletedAt").is_none())
                .map(|(id, v)| Entry {
                    id: id.clone(),
                    token: v
                        .pointer("/credential/accessToken")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    account: v
                        .pointer("/credential/chatgptAccountId")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    ..Entry::default()
                })
                .collect()
        })
        .unwrap_or_default()
}

fn claims(token: &str) -> Option<Value> {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    let decoded = URL_SAFE_NO_PAD.decode(token.split('.').nth(1)?).ok()?;
    serde_json::from_slice(&decoded).ok()
}

/// Pure: the ChatGPT account id carried by a Codex access token (JWT).
pub fn chatgpt_account(token: &str) -> Option<String> {
    claims(token)?["https://api.openai.com/auth"]["chatgpt_account_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Pure: fill in the ChatGPT account id from the token when the store has
/// none, and the e-mail the token names.
pub fn with_chatgpt_accounts(mut rows: Vec<Credential>) -> Vec<Credential> {
    for row in &mut rows {
        row.account = row
            .account
            .clone()
            .or_else(|| chatgpt_account(&row.token));
        let named = claims(&row.token).and_then(|c| email(c["https://api.openai.com/profile"]["email"].as_str()?));
        row.email = row.email.take().or(named);
    }
    rows
}

/// Pure: a provider with plain keys: the one herder uses first, then every
/// other OpenCode has, then the router's.
pub fn collect_keys(own: Option<String>, opencode: &[Stored], omni: Vec<Entry>) -> Vec<Credential> {
    let first = opencode.first().map(|row| row.key.clone());
    let own = own.or(first).map(|token| Entry { id: "herder".into(), token: Some(token), ..Entry::default() });
    let stored = opencode.iter().map(|row| Entry { id: row.integration.clone(), token: Some(row.key.clone()), ..Entry::default() }.named(Some(&row.label)));
    let mut rows: Vec<Credential> = own.and_then(|entry| cred(entry, true)).into_iter().collect();
    rows.extend(stored.chain(omni).filter_map(|entry| cred(entry, false)));
    dedupe(rows)
}

/// Pure: the Codex pool is the CLI login first, then OmniRoute OAuth tokens,
/// then OpenCodex account credentials.
pub fn collect_codex(cli: Option<Entry>, omni: Vec<Entry>, ocx: Vec<Entry>) -> Vec<Credential> {
    let mut rows = Vec::new();
    if let Some(entry) = cli {
        rows.extend(cred(entry, true));
    }
    for entry in omni.into_iter().chain(ocx) {
        rows.extend(cred(entry, false));
    }
    dedupe(rows)
}

/// Herder's own GLM key, in the order read_provider has always used: env,
/// token file, then the OpenCode entry under the same aliases OpenChamber
/// reads. None of these is printed anywhere.
pub fn herder_glm_key() -> Option<String> {
    ["ANTHROPIC_AUTH_TOKEN", "ZAI_API_KEY", "GLM_API_KEY"]
        .into_iter()
        .find_map(setting)
        .or_else(|| {
            String::from_utf8(crate::adapters::quota_providers::credential_file(
                &std::path::PathBuf::from(setting("AGENT_HERDER_GLM_TOKEN_FILE")?),
            )?)
            .ok()
        })
        .filter(|t| !t.trim().is_empty())
        .or_else(|| crate::adapters::opencode_auth::read("glm", |p| {
            crate::adapters::quota_providers::credential_file(p)
        }))
}

/// The Codex CLI login (`~/.codex/auth.json`), unchanged source, now as an
/// entry so the pool builder can dedupe it against the stores.
pub fn codex_cli_entry(home: Option<&std::path::Path>) -> Option<Entry> {
    let path = home
        .map(|p| p.join("auth.json"))
        .or_else(|| setting("QUOTA_LENS_CODEX_AUTH").map(PathBuf::from))
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".codex/auth.json")))?;
    let data: Value = serde_json::from_slice(
        &crate::adapters::quota_providers::credential_file(&path)?,
    )
    .ok()?;
    let token = data.pointer("/tokens/access_token")?.as_str()?.to_owned();
    let account = data
        .pointer("/tokens/account_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| chatgpt_account(&token));
    Some(Entry {
        id: "codex-cli".into(),
        token: Some(token),
        account,
        ..Entry::default()
    })
}

fn load(db: &rusqlite::Connection, provider: &str) -> rusqlite::Result<Vec<Entry>> {
    let mut stmt = db.prepare(
        "SELECT id, access_token, api_key FROM provider_connections
         WHERE provider=?1 AND is_active=1 ORDER BY priority, id LIMIT ?2",
    )?;
    let rows = stmt.query_map(
        rusqlite::params![provider, MAX_ACCOUNTS as i64],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        },
    )?;
    Ok(omni_entries(&rows.collect::<Result<Vec<_>, _>>()?))
}

/// Effectful edge: OmniRoute's connection store, read-only. An absent or
/// unreadable store yields no entries; it is not a fact about the provider.
fn memo() -> &'static Memo<Vec<Entry>> {
    static MEMO: OnceLock<Memo<Vec<Entry>>> = OnceLock::new();
    MEMO.get_or_init(|| Memo::new("omniroute credentials"))
}

pub async fn omniroute_entries(provider: &'static str) -> Vec<Entry> {
    tokio::task::spawn_blocking(move || {
        let file = super::router_quota::path("OMNIROUTE_HOME", ".omniroute", "storage.sqlite")?;
        if !file.is_file() {
            return None;
        }
        memo()
            .get(
                &format!("omniroute_entries:{provider}"),
                &sqlite_files(&file),
                read_cache::settings_period("omnirouteStore", "reconcileSeconds", 1800, 60, 86400),
                Instant::now(),
                || {
                    let db = rusqlite::Connection::open_with_flags(
                        &file,
                        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
                    )
                    .map_err(|_| ())?;
                    db.busy_timeout(std::time::Duration::from_millis(150))
                        .map_err(|_| ())?;
                    load(&db, provider).map_err(|_| ())
                },
            )
            .ok()
    })
    .await
    .ok()
    .flatten()
    .unwrap_or_default()
}

/// Effectful edge: OpenCodex's own account store.
pub async fn opencodex_entries() -> Vec<Entry> {
    tokio::task::spawn_blocking(|| {
        let file = super::router_quota::path("OPENCODEX_HOME", ".opencodex", "codex-accounts.json")?;
        serde_json::from_slice::<Value>(&crate::adapters::quota_providers::credential_file(&file)?)
            .ok()
    })
    .await
    .ok()
    .flatten()
    .map(|raw| ocx_entries(&raw))
    .unwrap_or_default()
}

#[cfg(test)]
#[path = "plan_credentials_tests.rs"]
mod tests;
