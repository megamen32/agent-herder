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
