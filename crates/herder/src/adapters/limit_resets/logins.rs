//! Finds the sign-ins this host already has. Nothing here signs in anew. The
//! Claude CLI renews its own token; the one of MiniMax Code is renewed here.
use super::{Provider, listed, minimax_login, omniroute::{self, Router}, send};
use crate::{
    adapters::quota_providers::credential_file,
    application::{
        limit_resets::Failure,
        plan_credentials::{self, Entry},
        router_quota::backend_id,
        switched_off::SwitchedOff,
    },
};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// What a request is signed with.
#[derive(Clone)]
pub enum Access {
    Claude { token: String, org: String, dir: PathBuf },
    Codex { token: String, account: String },
    Zai { token: String },
    MiniMax { token: String },
    OmniCodex { router: Router, connection: String },
}

/// Where the access comes from. Files are read again right before use, because
/// the program that owns them renews the token.
#[derive(Clone)]
pub enum Source {
    Ready(Access),
    ClaudeDir(PathBuf),
    MiniMaxFile(PathBuf),
}

#[derive(Clone)]
pub struct Login {
    /// Stable while the account stays the same; carries no secret.
    pub id: String,
    pub provider: &'static str,
    pub label: String,
    pub source: Source,
}

impl Login {
    fn ready(provider: &'static str, id: String, label: String, access: Access) -> Self {
        Self { id, provider, label, source: Source::Ready(access) }
    }

    /// Whether looking its limits up costs a model turn.
    pub fn look_is_a_turn(&self) -> bool {
        matches!(self.source, Source::ClaudeDir(_) | Source::Ready(Access::Claude { .. }))
    }

    pub async fn open(&self, provider: &Provider, now: i64) -> Result<Access, Failure> {
        match &self.source {
            Source::Ready(access) => Ok(access.clone()),
            Source::ClaudeDir(dir) => {
                crate::adapters::claude::login::renew(&claude_cli(), dir).await;
                claude_access(&json_file(&dir.join(".credentials.json")).unwrap_or_default(), dir, now)
            }
            Source::MiniMaxFile(path) => {
                let renewal = minimax_login::renew(&provider.http, &provider.ends.minimax_account, path, now).await;
                // A token that still lives is used, whatever the renewal said.
                minimax_access(json_file(path).as_ref(), now).map_err(|dead| minimax_reason(renewal, dead))
            }
        }
    }
}

pub(crate) fn claude_cli() -> PathBuf {
    std::env::var_os("HERDER_CLAUDE_WEB_CLI").unwrap_or_else(|| "claude".into()).into()
}

fn json_file(path: &Path) -> Option<Value> {
    serde_json::from_slice(&credential_file(path)?).ok()
}

/// Pure: the organization a Claude sign-in belongs to.
fn claude_org(credentials: &Value) -> Option<&str> {
    [&credentials["organizationUuid"], &credentials["claudeAiOauth"]["organizationUuid"]]
        .into_iter()
        .find_map(Value::as_str)
        .filter(|org| !org.is_empty() && org.chars().all(|c| c.is_ascii_hexdigit() || c == '-'))
}

/// Pure. Whether the sign-in is lost is decided by the same `standing` as the
/// sign-in card: only the end of the refresh token is. An access token that ran
/// out while the refresh token is good is `access_renewing`: signed in, limits
/// not known right now; Claude Code renews it by itself at its next start, and
/// herder never renews it, since two holders of one refresh token end the sign-in.
fn claude_access(credentials: &Value, dir: &Path, now: i64) -> Result<Access, Failure> {
    use crate::adapters::claude::signin::{Standing, decide::{access_ran_out, standing}};
    match standing(Some(credentials), now) {
        Standing::NeedsSignIn { ended_by_time: true } => return Err(Failure::new("login_expired")),
        Standing::NeedsSignIn { ended_by_time: false } => return Err(Failure::new("login_required")),
        Standing::SignedIn { .. } => {}
    }
    let Some(org) = claude_org(credentials) else { return Err(Failure::new("login_required")) };
    if access_ran_out(Some(credentials), now) {
        return Err(Failure::new("access_renewing"));
    }
    let token = credentials["claudeAiOauth"]["accessToken"].as_str().unwrap_or_default();
    Ok(Access::Claude { token: token.into(), org: org.into(), dir: dir.into() })
}

fn minimax_access(auth: Option<&Value>, now: i64) -> Result<Access, Failure> {
    let records = auth.and_then(|auth| auth["records"].as_object());
    let newest = records
        .into_iter()
        .flat_map(|records| records.values())
        .filter_map(|record| Some((record["expiresAtMs"].as_i64().unwrap_or(i64::MAX), record["accessToken"].as_str()?)))
        .max_by_key(|(expires, _)| *expires);
    match newest {
        None => Err(Failure::new("login_required")),
        Some((expires, _)) if expires <= now => Err(Failure::new("login_expired")),
        Some((_, token)) => Ok(Access::MiniMax { token: token.into() }),
    }
}

/// Pure: why there is no live token. A server that could not be asked, or a lock
/// held by MiniMax Code, passes by itself; a refused renewal needs the owner.
fn minimax_reason(renewal: Result<(), Failure>, dead: Failure) -> Failure {
    match renewal {
        Err(failure) if failure.reason != "auth" && failure.reason != "http_400" => failure,
        _ => dead,
    }
}

/// Pure: one login per organization, the one that stays valid longest.
fn claude_logins(found: Vec<(PathBuf, Value)>) -> Vec<Login> {
    let mut best: Vec<(String, i64, PathBuf)> = Vec::new();
    for (dir, credentials) in found {
        let Some(org) = claude_org(&credentials) else { continue };
        let expires = credentials["claudeAiOauth"]["expiresAt"].as_i64().unwrap_or(0);
        match best.iter_mut().find(|(known, ..)| known == org) {
            Some(row) if row.1 < expires => *row = (org.into(), expires, dir),
            Some(_) => {}
            None => best.push((org.into(), expires, dir)),
        }
    }
    best.into_iter()
        .map(|(org, _, dir)| {
            let name = dir.file_name().unwrap_or_default().to_string_lossy().trim_start_matches('.').to_owned();
            Login {
                id: backend_id("claude", &org),
                provider: "claude",
                label: format!("Claude ({name})"),
                source: Source::ClaudeDir(dir),
            }
        })
        .collect()
}

/// Pure: one login per ChatGPT account, the first source wins.
fn codex_logins(cli: Option<Entry>, router: Vec<Entry>) -> Vec<Login> {
    let mut seen = std::collections::HashSet::new();
    let cli = cli.into_iter().map(|entry| (entry, "Codex CLI"));
    cli.chain(router.into_iter().map(|entry| (entry, "OpenCodex")))
        .filter_map(|(entry, place)| {
            let token = entry.token?;
            let account = entry.account.or_else(|| plan_credentials::chatgpt_account(&token))?;
            let id = backend_id("codex", &account);
            seen.insert(id.clone()).then(|| {
                let label = format!("ChatGPT ({place}, {})", short(&id));
                Login::ready("codex", id, label, Access::Codex { token, account })
            })
        })
        .collect()
}

/// Pure: the end of an opaque id, enough to tell two accounts apart.
fn short(id: &str) -> &str {
    id.get(id.len().saturating_sub(6)..).unwrap_or(id)
}

/// Pure: active connections of one provider as (id, name for the owner, key).
/// A name with an address in it is not repeated.
fn connections(body: &Value) -> Vec<(String, String, Option<String>)> {
    body["connections"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["isActive"] != false)
        .filter_map(|row| {
            let id = row["id"].as_str()?;
            let name = row["name"].as_str().filter(|name| !name.trim().is_empty() && !name.contains('@'));
            let name = name.unwrap_or_else(|| id.get(..8).unwrap_or(id));
            let key = row["apiKey"].as_str().filter(|key| !key.contains('*') && !key.starts_with("enc:"));
            Some((id.into(), name.into(), key.map(str::to_owned)))
        })
        .collect()
}

/// Pure: the first source of a key wins.
fn zai_logins(own: Option<String>, routed: Vec<(String, String, Option<String>)>) -> Vec<Login> {
    let own = own.map(|key| ("OpenCode".to_owned(), key));
    let mut seen = std::collections::HashSet::new();
    own.into_iter()
        .chain(routed.into_iter().filter_map(|(_, name, key)| Some((format!("OmniRoute {name}"), key?))))
        .filter_map(|(place, token)| {
            let token = token.trim().to_owned();
            let id = backend_id("zai", &token);
            seen.insert(id.clone())
                .then(|| Login::ready("zai", id, format!("Z.AI ({place})"), Access::Zai { token }))
        })
        .collect()
}

/// The Claude profile folders herder knows; also listed on the sign-in page.
/// A profile the owner switched off on the site is left out.
pub(crate) fn claude_dirs() -> Vec<PathBuf> {
    let dirs = claude_folders(
        std::env::var("HERDER_CLAUDE_WEB_CONFIG_DIRS").ok().as_deref(),
        std::env::var("HERDER_CLAUDE_WEB_CONFIG_DIR").ok().as_deref(),
        std::env::var("HOME").ok().as_deref(),
    );
    shown(dirs, &crate::application::switched_off::load())
}

/// Pure: the folders of the profiles that are not switched off. The site
/// knows a profile as `claude:<folder>`.
fn shown(dirs: Vec<PathBuf>, off: &SwitchedOff) -> Vec<PathBuf> {
    dirs.into_iter().filter(|dir| profile_is_on(dir, off)).collect()
}

/// Claude Web and the local CLI share the sign-in card's profile identity.
pub(crate) fn profile_is_on(dir: &Path, off: &SwitchedOff) -> bool {
    use crate::adapters::claude::signin::profile_id;
    !off.account(&format!("claude:{}", profile_id(dir)))
}

/// Pure: named settings are the complete list; the home fallback is used only
/// when no Claude folder was configured.
fn claude_folders(listed: Option<&str>, single: Option<&str>, home: Option<&str>) -> Vec<PathBuf> {
    let named: Vec<PathBuf> = listed.unwrap_or_default().split(':').chain(single)
        .filter(|dir| !dir.is_empty()).map(PathBuf::from).collect();
    if !named.is_empty() { return named; }
    home.map(|home| PathBuf::from(home).join(".claude")).into_iter().collect()
}

fn minimax_login() -> Option<Login> {
    let path = PathBuf::from(std::env::var_os("HOME")?).join(".minimax/auth/prod/en/mcode-public/auth.json");
    let planned = || crate::adapters::opencode_auth::read("minimax", credential_file).is_some();
    (path.is_file() || planned()).then(|| Login {
        id: "minimax".into(),
        provider: "minimax",
        label: "MiniMax".into(),
        source: Source::MiniMaxFile(path),
    })
}

fn router() -> Option<Router> {
    let file = crate::application::router_quota::path("OMNIROUTE_HOME", ".omniroute", ".env")?;
    let text = crate::adapters::opencodex_live_quota::read_small(&file, 256 * 1024)?;
    let (port, key) = crate::adapters::omniroute_credits::settings(&text)?;
    Some(Router { base: format!("http://127.0.0.1:{port}"), key })
}

/// Every account of this host, each once. A store that cannot be read adds
/// nothing; the accounts it had stay in the journal and are reported there.
pub async fn logins(provider: &Provider) -> Vec<Login> {
    let router = router();
    let mut routed = Vec::new();
    let mut omni = Vec::new();
    if let Some(router) = router {
        let ask = |name| listed_connections(provider, &router, name);
        let (glm, codex) = tokio::join!(ask("glm"), ask("codex"));
        routed = glm;
        omni = codex
            .into_iter()
            .map(|(connection, name, _)| {
                let access = Access::OmniCodex { router: router.clone(), connection: connection.clone() };
                Login::ready("codex", backend_id("omni", &connection), format!("ChatGPT (OmniRoute {name})"), access)
            })
            .collect();
    }
    let found = claude_dirs().into_iter().filter_map(|dir| {
        let credentials = json_file(&dir.join(".credentials.json"))?;
        Some((dir, credentials))
    });
    let mut all = claude_logins(found.collect());
    all.extend(codex_logins(plan_credentials::codex_cli_entry(None), plan_credentials::opencodex_entries().await));
    all.extend(omni);
    all.extend(zai_logins(plan_credentials::herder_glm_key(), routed));
    all.extend(minimax_login());
    let off = crate::application::switched_off::load();
    all.into_iter().filter(|login| !off.account(&format!("{}:{}", login.provider, login.id))).collect()
}

async fn listed_connections(
    provider: &Provider,
    router: &Router,
    name: &str,
) -> Vec<(String, String, Option<String>)> {
    let answer = send(omniroute::connections(&provider.http, router, name)).await;
    listed(answer).map(|body| connections(&body)).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_profile_left_out_of_the_named_folders_is_off() {
        let dirs = |listed, single| claude_folders(listed, single, Some("/h"));
        assert_eq!(dirs(Some("/h/.claude-rc2"), None), [PathBuf::from("/h/.claude-rc2")]);
        assert_eq!(dirs(Some("/a::/b"), Some("/c")), ["/a", "/b", "/c"].map(PathBuf::from));
        assert_eq!(dirs(None, None), [PathBuf::from("/h/.claude")]);
        assert_eq!(dirs(Some(""), None), [PathBuf::from("/h/.claude")]);
        assert!(claude_folders(None, None, None).is_empty());
    }

    #[test]
    fn each_account_is_found_once() {
        let claude = |org: &str, at: i64| json!({"organizationUuid": org, "claudeAiOauth": {"accessToken": "t", "expiresAt": at}});
        let found = vec![
            ("/h/.claude-web2".into(), claude("e1-6c", 0)),
            ("/h/.claude-web".into(), claude("e1-6c", 9)),
            ("/h/.claude-rc2".into(), claude("9c-39", 9)),
            ("/h/.claude".into(), json!({})),
        ];
        let labels: Vec<_> = claude_logins(found).into_iter().map(|login| login.label).collect();
        assert_eq!(labels, ["Claude (claude-web)", "Claude (claude-rc2)"]);

        let entry = |token: &str, account: &str| Entry {
            id: "x".into(),
            token: Some(token.into()),
            account: Some(account.into()), ..Entry::default() };
        let codex = codex_logins(Some(entry("a", "one")), vec![entry("b", "one"), entry("c", "two")]);
        assert_eq!(codex.len(), 2);
        assert!(codex[0].label.contains("Codex CLI") && codex[1].label.contains("OpenCodex"));

        let rows = connections(&json!({"connections": [
            {"id": "92e0c5d1-x", "name": "me@example.com", "apiKey": "k1"},
            {"id": "578511e3-x", "name": "second", "apiKey": "k2"},
            {"id": "off", "isActive": false, "apiKey": "k3"},
            {"id": "maskedXX", "apiKey": "k4****"},
        ]}));
        let labels: Vec<_> = zai_logins(Some("k2".into()), rows).into_iter().map(|login| login.label).collect();
        assert_eq!(labels, ["Z.AI (OpenCode)", "Z.AI (OmniRoute 92e0c5d1)"]);
    }

    #[test]
    fn a_switched_off_profile_is_not_a_folder_herder_knows() {
        let dirs = || vec![PathBuf::from("/h/.claude"), PathBuf::from("/h/.claude-web"), PathBuf::from("/h/.claude-rc2")];
        let names = |accounts: &[&str]| {
            let off = SwitchedOff::read(Some(&json!({ "accounts": accounts })));
            shown(dirs(), &off).iter().map(|dir| dir.file_name().unwrap().to_string_lossy().into_owned()).collect::<Vec<_>>()
        };
        assert_eq!(names(&[]), [".claude", ".claude-web", ".claude-rc2"]);
        // The folder that is always added (`~/.claude`) leaves the same way as a listed one.
        assert_eq!(names(&["claude:.claude", "claude:.claude-web2"]), [".claude-web", ".claude-rc2"]);
    }

    /// Only the end of the refresh token is a lost sign-in. An access token that
    /// ran out is renewed by Claude Code itself at its next start.
    #[test]
    fn a_claude_sign_in_is_lost_only_with_its_refresh_token() {
        const NOW: i64 = 2_000_000;
        let dir = Path::new("/h/.claude-web");
        let reason = |oauth: Value| {
            claude_access(&json!({"organizationUuid": "9c", "claudeAiOauth": oauth}), dir, NOW).err().map(|f| f.reason)
        };
        for (case, oauth, expected) in [
            ("both live", json!({"accessToken":"a","refreshToken":"r","expiresAt":NOW+1,"refreshTokenExpiresAt":NOW+9}), None),
            ("access ran out, refresh good", json!({"accessToken":"a","refreshToken":"r","expiresAt":NOW,"refreshTokenExpiresAt":NOW+9}), Some("access_renewing")),
            ("access ran out, refresh end unknown", json!({"accessToken":"a","refreshToken":"r","expiresAt":NOW-1}), Some("access_renewing")),
            ("access cleared, refresh good", json!({"accessToken":"","refreshToken":"r","refreshTokenExpiresAt":NOW+9}), Some("access_renewing")),
            ("refresh ran out", json!({"accessToken":"a","refreshToken":"r","expiresAt":NOW+1,"refreshTokenExpiresAt":NOW}), Some("login_expired")),
            ("no refresh, access ran out", json!({"accessToken":"a","expiresAt":NOW-1}), Some("login_expired")),
            ("cleared at the time limit", json!({"accessToken":"","refreshToken":"","loginEnded":"time_limit"}), Some("login_expired")),
            ("cleared otherwise", json!({"accessToken":"","refreshToken":""}), Some("login_required")),
            ("long-lived token", json!({"accessToken":"a"}), None),
        ] {
            assert_eq!(reason(oauth).as_deref(), expected, "{case}");
        }
        let no_org = json!({"claudeAiOauth": {"accessToken":"a","refreshToken":"r","expiresAt":NOW+1}});
        assert_eq!(claude_access(&no_org, dir, NOW).err().map(|f| f.reason).as_deref(), Some("login_required"));
        assert_eq!(claude_access(&Value::Null, dir, NOW).err().map(|f| f.reason).as_deref(), Some("login_required"));
    }

    #[test]
    fn a_dead_sign_in_is_named_before_any_request() {
        let reason = |access: Result<Access, Failure>| access.err().map(|failure| failure.reason);
        let minimax = |at: i64| json!({"records": {"a": {"accessToken": "t", "expiresAtMs": at}}});
        assert_eq!(reason(minimax_access(None, 5)).as_deref(), Some("login_required"));
        assert_eq!(reason(minimax_access(Some(&minimax(5)), 5)).as_deref(), Some("login_expired"));
        assert_eq!(reason(minimax_access(Some(&minimax(6)), 5)), None);
        for (renewal, expected) in [
            (Ok(()), "login_expired"),
            (Err(Failure::new("http_400")), "login_expired"),
            (Err(Failure::new("provider_unreachable")), "provider_unreachable"),
        ] {
            assert_eq!(minimax_reason(renewal, Failure::new("login_expired")).reason, expected);
        }
    }
}
