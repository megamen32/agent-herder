//! Create default private GitHub environments through the Codex Cloud backend.
use super::codex_cloud_accounts::Account;
use reqwest::{Client, Method, StatusCode};
use serde_json::{Value, json};

const WHAM: &str = "https://chatgpt.com/backend-api/wham";

#[derive(Debug)]
pub(super) struct Failure {
    pub code: &'static str,
    pub status: Option<u16>,
    pub unknown: bool,
}

impl Failure {
    fn new(code: &'static str) -> Self {
        Self {
            code,
            status: None,
            unknown: false,
        }
    }
    pub fn diagnostic(&self, account: &str) -> Value {
        let detail = match self.code {
            "github_connection_missing" => Some("GitHub connection not found for user"),
            "github_repository_access_denied" => Some(
                "Codex can’t access this repository. Confirm Codex has access on GitHub and try again.",
            ),
            _ => None,
        };
        json!({"account":account,"code":self.code,"httpStatus":self.status,"message":detail})
    }
}

struct Wham {
    http: Client,
    auth: String,
    account_id: String,
}

impl Wham {
    fn open(account: &Account) -> Option<Self> {
        let raw = std::fs::read(account.codex_home.join("auth.json")).ok()?;
        let auth: Value = serde_json::from_slice(&raw).ok()?;
        if auth["auth_mode"] != "chatgpt" {
            return None;
        }
        let tokens = auth.get("tokens")?;
        Some(Self {
            http: Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(std::time::Duration::from_secs(12))
                .build()
                .ok()?,
            auth: tokens["access_token"].as_str()?.to_owned(),
            account_id: tokens["account_id"].as_str()?.to_owned(),
        })
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: Option<Value>,
    ) -> Result<Value, Failure> {
        let creating = method == Method::POST;
        let mut request = self
            .http
            .request(method, format!("{WHAM}{path}"))
            .bearer_auth(&self.auth)
            .header("ChatGPT-Account-Id", &self.account_id)
            .header("User-Agent", "codex_cli_rs/0.170.0")
            .query(query);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let unknown = || Failure {
            code: "cloud_environment_create_unconfirmed",
            status: None,
            unknown: true,
        };
        let response = request.send().await.map_err(|_| {
            if creating {
                unknown()
            } else {
                Failure::new("cloud_environment_lookup_unavailable")
            }
        })?;
        let status = response.status();
        let data = response.json::<Value>().await;
        if !status.is_success() {
            if creating && (status.is_server_error() || status == StatusCode::CONFLICT) {
                return Err(Failure {
                    status: Some(status.as_u16()),
                    ..unknown()
                });
            }
            let detail = data.as_ref().ok().and_then(|value| {
                value["detail"]["message"]
                    .as_str()
                    .or(value["detail"].as_str())
            });
            let code = match detail {
                Some("GitHub connection not found for user") => "github_connection_missing",
                Some(
                    "Codex can’t access this repository. Confirm Codex has access on GitHub and try again.",
                ) => "github_repository_access_denied",
                _ => "cloud_environment_request_rejected",
            };
            return Err(Failure {
                code,
                status: Some(status.as_u16()),
                unknown: false,
            });
        }
        data.map_err(|_| {
            if creating {
                unknown()
            } else {
                Failure::new("cloud_environment_lookup_unavailable")
            }
        })
    }
}

pub(super) async fn ensure(account: &Account, repo: &str) -> Result<String, Failure> {
    let (owner, name) = repo
        .split_once('/')
        .ok_or_else(|| Failure::new("cloud_invalid_github_repo"))?;
    let api =
        Wham::open(account).ok_or_else(|| Failure::new("cloud_provisioning_auth_unavailable"))?;

    // Check again before POST, including after a prior unconfirmed create.
    let existing = match api
        .request(
            Method::GET,
            &format!("/environments/by-repo/github/{repo}"),
            &[],
            None,
        )
        .await
    {
        Ok(rows) => rows,
        Err(error) if error.code == "github_repository_access_denied" => {
            // Distinguish an unlinked account from an installation missing this repo.
            api.request(Method::GET, "/github/installations/v2", &[], None)
                .await?;
            return Err(error);
        }
        Err(error) => return Err(error),
    };
    let rows = existing
        .as_array()
        .ok_or_else(|| Failure::new("cloud_environment_lookup_unavailable"))?;
    if let Some(row) = rows
        .iter()
        .find(|row| row["label"].as_str() == Some(repo))
        .or(rows.first())
    {
        return row["id"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| Failure::new("cloud_environment_lookup_unavailable"));
    }

    let installations = api
        .request(Method::GET, "/github/installations/v2", &[], None)
        .await?;
    let installation = ["memberships", "other"]
        .into_iter()
        .filter_map(|key| installations[key].as_array())
        .flatten()
        .find(|row| {
            row["account_login"]
                .as_str()
                .is_some_and(|login| login.eq_ignore_ascii_case(owner))
        })
        .ok_or_else(|| Failure::new("github_repository_installation_missing"))?;
    let kind = installation["account_type"]
        .as_str()
        .ok_or_else(|| Failure::new("github_repository_installation_missing"))?;
    let repositories = api
        .request(
            Method::GET,
            "/github/repositories/search",
            &[
                ("account_login", owner),
                ("account_type", kind),
                ("query", name),
                ("page", "1"),
                ("per_page", "20"),
            ],
            None,
        )
        .await?;
    let id = repositories["repositories"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|row| {
            row["repository_full_name"]
                .as_str()
                .is_some_and(|full| full.eq_ignore_ascii_case(repo))
        })
        .and_then(|row| row["id"].as_str())
        .ok_or_else(|| Failure::new("github_repository_not_visible"))?;
    let result = api
        .request(
            Method::POST,
            "/environments",
            &[],
            Some(default_environment(repo, id)),
        )
        .await?;
    result["id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .ok_or(Failure {
            code: "cloud_environment_create_unconfirmed",
            status: None,
            unknown: true,
        })
}

fn default_environment(repo: &str, repo_id: &str) -> Value {
    // Mirrors Cloud settings' create form, using automatic setup and a private workspace.
    json!({
        "label":repo.chars().take(64).collect::<String>(),
        "description":"",
        "machine_id":"wham-public/wham-universal",
        "repos":[repo_id],
        "github_connector_id":null,
        "workspace_dir":"/workspace",
        "agent_network_access":{"mode":"off"},
        "setup":"",
        "maintenance_setup":"",
        "env_vars":{},
        "secrets_with_domains":[],
        "share_settings":"private",
        "share_targets":[],
        "auto_setup_settings":{"use_auto_setup":true},
        "cache_settings":{"post_setup_cache_enabled":true},
        "enable_authtranslator":false
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn codex_cloud_final_report_uses_the_last_assistant_message() {
        let result = json!({"current_assistant_turn":{"output_items":[
            {"type":"message","role":"assistant","content":[{"content_type":"text","text":"Earlier update"}]},
            {"type":"message","role":"assistant","content":[{"content_type":"text","text":"Final report"}]},
            {"type":"message","role":"user","content":[{"content_type":"text","text":"User input"}]}
        ]}});
        assert_eq!(assistant_report(&result), Some("Final report"));
        let worklog = json!({"current_assistant_turn":{"worklog":{"messages":[
            {"author":{"role":"assistant"},"content":{"parts":["Worklog report"]}},
            {"author":{"role":"user"},"content":{"parts":["User input"]}}
        ]}}});
        assert_eq!(assistant_report(&worklog), Some("Worklog report"));
    }

    #[test]
    fn codex_cloud_environment_defaults_use_private_exact_repo() {
        let body = default_environment("owner/project", "github-123");
        assert_eq!(body["label"], "owner/project");
        assert_eq!(body["repos"], json!(["github-123"]));
        assert_eq!(body["share_settings"], "private");
        assert_eq!(body["agent_network_access"]["mode"], "off");
        assert_eq!(body["auto_setup_settings"]["use_auto_setup"], true);
    }
}

#[cfg(test)]
mod live_probe {
    use super::*;
    #[tokio::test]
    #[ignore = "read-only WHAM connector and repository inventory smoke on this host"]
    async fn codex_cloud_live_provisioning_prerequisites() {
        let accounts = super::super::codex_cloud_accounts::accounts().unwrap();
        for account in accounts {
            let client = Wham::open(&account).unwrap();
            let result = client
                .request(
                    Method::GET,
                    "/environments/by-repo/github/megamen32/agent-herder",
                    &[],
                    None,
                )
                .await;
            match (account.name.as_str(), result) {
                ("default", Ok(rows)) => {
                    let rows = rows.as_array().unwrap();
                    println!("default repo environments={}", rows.len());
                }
                ("b11f7b1c", Err(error)) => {
                    assert_eq!(error.code, "github_repository_access_denied");
                    let connector = client
                        .request(Method::GET, "/github/installations/v2", &[], None)
                        .await
                        .unwrap_err();
                    println!("{}", connector.diagnostic(&account.name));
                    assert_eq!(connector.code, "github_connection_missing");
                    assert_eq!(connector.status, Some(400));
                }
                (name, result) => panic!(
                    "unexpected provisioning prerequisite for {name}: {:?}",
                    result.err().map(|error| error.diagnostic(name))
                ),
            }
        }
    }
}

const GENERIC_LABEL: &str = "agent-herder-generic";
const GPTADMIN_SETUP: &str = concat!(
    r#"set +x
umask 077
mkdir -p "$HOME/.herder-gptadmin"
printf '%s' "$HERDER_GPTADMIN_URL" > "$HOME/.herder-gptadmin/url"
printf '%s' "$HERDER_GPTADMIN_AUTHORIZATION" > "$HOME/.herder-gptadmin/authorization"
cat > "$HOME/.herder-gptadmin/client.py" <<'HERDER_GPTADMIN_CLIENT'
"#,
    include_str!("codex_cloud_gptadmin.py"),
    "HERDER_GPTADMIN_CLIENT\n",
);

#[derive(serde::Deserialize)]
struct HubConfig {
    url: String,
    authorization: String,
}

fn hub_config() -> Option<HubConfig> {
    let codex_home = super::codex_cloud_accounts::default_home()?;
    let directory = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| codex_home.with_file_name(".config"));
    let file = directory.join("agent-herder/codex-cloud-gptadmin.json");
    use std::os::unix::fs::PermissionsExt;
    let metadata = std::fs::symlink_metadata(&file).ok()?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o077 != 0 {
        return None;
    }
    let config: HubConfig = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
    let url = reqwest::Url::parse(&config.url).ok()?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || url.query().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || !config
            .authorization
            .strip_prefix("Bearer ")
            .is_some_and(|token| !token.is_empty() && token.bytes().all(|b| b.is_ascii_graphic()))
    {
        return None;
    }
    Some(config)
}

pub(super) async fn ensure_generic(account: &Account) -> Result<String, Failure> {
    let api =
        Wham::open(account).ok_or_else(|| Failure::new("cloud_provisioning_auth_unavailable"))?;
    let existing = api.request(Method::GET, "/environments", &[], None).await?;
    let environments = existing
        .as_array()
        .ok_or_else(|| Failure::new("cloud_environment_lookup_unavailable"))?;
    if let Some(id) = environments
        .iter()
        .find(|row| row["label"] == GENERIC_LABEL)
        .and_then(|row| row["id"].as_str())
    {
        return Ok(id.to_owned());
    }
    let hub = hub_config().ok_or_else(|| Failure::new("cloud_gptadmin_config_unavailable"))?;
    let mut body = default_environment(GENERIC_LABEL, "");
    body["repos"] = json!([]);
    body["agent_network_access"] = json!({"mode":"on","preset_allowlist":"all"});
    body["setup"] = json!(GPTADMIN_SETUP);
    body["cache_settings"] = json!({"post_setup_cache_enabled":false});
    body["env_vars"] = json!({"HERDER_GPTADMIN_URL":hub.url});
    body["secrets_with_domains"] = json!([{
        "name":"HERDER_GPTADMIN_AUTHORIZATION", "domain":null, "value":hub.authorization
    }]);
    // Some accounts have no GitHub connector. Try repo-less provisioning first.
    let created = match api
        .request(Method::POST, "/environments", &[], Some(body.clone()))
        .await
    {
        Ok(value) => value,
        Err(error) if !error.unknown => {
            let repositories = api
                .request(
                    Method::GET,
                    "/github/list-repositories",
                    &[("page", "1"), ("per_page", "20")],
                    None,
                )
                .await?;
            let anchor = environments
                .iter()
                .filter_map(|row| row["repos"].as_array())
                .flatten()
                .filter_map(Value::as_str)
                .find(|repo| repo.starts_with("github-"))
                .or_else(|| {
                    repositories["repositories"]
                        .as_array()?
                        .iter()
                        .find(|row| row["default_branch"] == "main")
                        .or_else(|| repositories["repositories"].as_array()?.first())?["id"]
                        .as_str()
                })
                .ok_or_else(|| Failure::new("cloud_generic_anchor_unavailable"))?;
            body["repos"] = json!([anchor]);
            api.request(Method::POST, "/environments", &[], Some(body))
                .await?
        }
        Err(error) => return Err(error),
    };
    created["id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .ok_or(Failure {
            code: "cloud_environment_create_unconfirmed",
            status: None,
            unknown: true,
        })
}

pub(super) async fn final_report(home: &std::path::Path, task: &str) -> Option<String> {
    let account = Account {
        name: String::new(),
        codex_home: home.to_owned(),
    };
    let api = Wham::open(&account)?;
    let result = api
        .request(Method::GET, &format!("/tasks/{task}"), &[], None)
        .await
        .ok()?;
    let mut report = assistant_report(&result)?.to_owned();
    if let Some(config) = hub_config() {
        if let Some(token) = config.authorization.strip_prefix("Bearer ") {
            report = report.replace(token, "[redacted]");
        }
    }
    Some(report.chars().take(3500).collect())
}

fn assistant_report(result: &Value) -> Option<&str> {
    let turn = &result["current_assistant_turn"];
    let output = turn["output_items"]
        .as_array()
        .into_iter()
        .flatten()
        .rev()
        .filter(|item| item["type"] == "message" && item["role"] != "user")
        .filter_map(|item| item["content"].as_array())
        .flatten()
        .find_map(|part| {
            (part["content_type"] == "text")
                .then(|| part["text"].as_str())
                .flatten()
                .filter(|text| !text.trim().is_empty())
        });
    output.or_else(|| {
        turn["worklog"]["messages"]
            .as_array()?
            .iter()
            .rev()
            .filter(|msg| msg["author"]["role"] == "assistant")
            .filter_map(|msg| msg["content"]["parts"].as_array())
            .flatten()
            .find_map(|part| {
                part.as_str()
                    .or_else(|| part["text"].as_str())
                    .filter(|text| !text.trim().is_empty())
            })
    })
}
