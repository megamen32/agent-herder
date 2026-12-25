use super::*;
use axum::response::Response;
use serde::Deserialize;
use serde_json::json;
use std::{path::Path, time::Duration};

const BOT_ID: u64 = 136622811;
const BOT_LOGIN: &str = "coderabbitai[bot]";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    repo: String,
    repository_id: u64,
    reply_author_id: u64,
    worktree: PathBuf,
    gate: String,
    token_file: PathBuf,
    #[cfg(debug_assertions)]
    fixture_api: Option<String>,
}

pub struct CodeRabbit {
    config: Config,
    api: String,
    client: reqwest::Client,
}

impl CodeRabbit {
    pub fn open(path: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        let config: Config = serde_json::from_slice(&std::fs::read(path)?)?;
        let safe_segment = |name: &str| {
            !name.is_empty()
                && name != "."
                && !name.contains("..")
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        };
        if !config
            .repo
            .split_once('/')
            .is_some_and(|(owner, repo)| safe_segment(owner) && safe_segment(repo))
            || config.repository_id == 0
            || !(1..(1 << 53)).contains(&config.reply_author_id)
            || !config.worktree.is_absolute()
            || !config.worktree.is_dir()
            || !config.token_file.is_absolute()
            || config.gate.trim().is_empty()
        {
            return Err(
                "invalid CodeRabbit repository, reply author, worktree, gate or token file".into(),
            );
        }
        let api = "https://api.github.com".to_owned();
        #[cfg(debug_assertions)]
        let api = if let Some(fixture) = &config.fixture_api {
            let url = reqwest::Url::parse(fixture)?;
            if url.scheme() != "http"
                || url.host_str() != Some("127.0.0.1")
                || url.path() != "/"
                || !url.username().is_empty()
                || url.password().is_some()
                || url.fragment().is_some()
                || url.query().is_some()
                || url.port().is_none()
            {
                return Err(
                    "CodeRabbit fixture must be a loopback HTTP origin with an explicit port"
                        .into(),
                );
            }
            url.origin().ascii_serialization()
        } else {
            api
        };
        Ok(Self {
            config,
            api,
            client: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(8))
                .user_agent("agent-herder")
                .build()?,
        })
    }

    pub(super) async fn receive(
        &self,
        server: &Primary,
        headers: &HeaderMap,
        payload: &Value,
    ) -> Option<Response> {
        let (pr, comment_id) = self.event_ids(payload)?;
        let work = tokio::time::timeout(Duration::from_secs(8), self.lookup(pr, comment_id)).await;
        let args = match work {
            Ok(Ok(args)) => args?,
            _ => {
                return Some(
                    (StatusCode::BAD_GATEWAY, "CodeRabbit GitHub lookup failed").into_response(),
                );
            }
        };
        let Some(delivery) = headers
            .get("X-GitHub-Delivery")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| uuid::Uuid::parse_str(v).ok())
        else {
            return Some(
                (
                    StatusCode::BAD_REQUEST,
                    "missing or invalid GitHub delivery ID",
                )
                    .into_response(),
            );
        };
        Some(
            match server
                .now()
                .coderabbit_finding(
                    self.config.repository_id,
                    comment_id,
                    delivery.to_string(),
                    args,
                )
                .await
            {
                Some(result) if result.is_error != Some(true) => {
                    (StatusCode::ACCEPTED, axum::Json(result.structured_content)).into_response()
                }
                Some(result)
                    if result
                        .structured_content
                        .as_ref()
                        .is_some_and(|value| value["code"] == "coderabbit_delivery_conflict") =>
                {
                    (
                        StatusCode::CONFLICT,
                        "GitHub delivery ID already belongs to a different finding",
                    )
                        .into_response()
                }
                _ => (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "CodeRabbit workflow unavailable",
                )
                    .into_response(),
            },
        )
    }

    fn event_ids(&self, payload: &Value) -> Option<(u64, u64)> {
        let comment = &payload["comment"];
        if payload["action"] != "created"
            || payload["repository"]["id"].as_u64() != Some(self.config.repository_id)
            || !is_bot(&payload["sender"])
            || !is_bot(&comment["user"])
            || !comment["in_reply_to_id"].is_null()
        {
            return None;
        }
        let pr = payload["pull_request"]["number"].as_u64()?;
        let comment_id = comment["id"].as_u64()?;
        (pr != 0 && comment_id != 0).then_some((pr, comment_id))
    }

    async fn lookup(
        &self,
        pr: u64,
        comment_id: u64,
    ) -> Result<Option<Value>, Box<dyn std::error::Error + Send + Sync>> {
        let token = tokio::fs::read_to_string(&self.config.token_file).await?;
        let token = token.trim();
        if token.is_empty() {
            return Err("empty GitHub lookup token".into());
        }
        let base = format!("{}/repos/{}", self.api, self.config.repo);
        let get = |url: String| {
            self.client
                .get(url)
                .bearer_auth(token)
                .header("Accept", "application/vnd.github+json")
        };
        let pull_url = format!("{base}/pulls/{pr}");
        let response = get(pull_url.clone()).send().await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let pull: Value = response.error_for_status()?.json().await?;
        let Some(branch) = pull["head"]["ref"]
            .as_str()
            .filter(|branch| safe_branch(branch))
        else {
            return Ok(None);
        };
        if pull["number"].as_u64() != Some(pr)
            || pull["state"] != "open"
            || pull["draft"] != false
            || pull["base"]["repo"]["id"].as_u64() != Some(self.config.repository_id)
            || pull["head"]["repo"]["id"].as_u64() != Some(self.config.repository_id)
        {
            return Ok(None);
        }
        let Some(node) = pull["head"]["repo"]["node_id"]
            .as_str()
            .filter(|node| !node.is_empty())
        else {
            return Ok(None);
        };
        let Some(head) = pull["head"]["sha"]
            .as_str()
            .filter(|sha| herder::pr_patch::oid(sha))
        else {
            return Ok(None);
        };
        if pull["base"]["repo"]["node_id"] != node {
            return Ok(None);
        }
        let mut outstanding = None;
        for page in 1..=100 {
            let response = get(format!("{pull_url}/comments?per_page=100&page={page}"))
                .send()
                .await?;
            if response.status() == StatusCode::NOT_FOUND {
                return Ok(None);
            }
            let comments: Vec<Value> = response.error_for_status()?.json().await?;
            for comment in &comments {
                let body = comment["body"].as_str().unwrap_or_default();
                if disposes_finding(comment, comment_id, self.config.reply_author_id) {
                    return Ok(None);
                }
                if comment["id"].as_u64() == Some(comment_id) {
                    outstanding = (is_bot(&comment["user"])
                        && comment["in_reply_to_id"].is_null()
                        && body.len() <= herder::pr_patch::MAX_FINDING_BYTES
                        && body.starts_with("<!-- coderabbit-ai-generated:v1 -->")
                        && !body.to_ascii_lowercase().contains("addressed in commit"))
                    .then(
                        || json!({"path": comment["path"], "line": comment["line"], "body": body}),
                    );
                }
            }
            if comments.len() < 100 {
                return Ok(outstanding.map(|finding| {
                    json!({
                        "repo": self.config.repo, "pr": pr, "branch": branch,
                        "worktree": self.config.worktree, "repository_node_id": node,
                        "head_oid": head, "finding": finding,
                    })
                }));
            }
        }
        Err("GitHub review comment pagination limit reached".into())
    }
}

fn is_bot(user: &Value) -> bool {
    user["id"].as_u64() == Some(BOT_ID) && user["login"] == BOT_LOGIN && user["type"] == "Bot"
}

fn disposes_finding(reply: &Value, comment_id: u64, reply_author_id: u64) -> bool {
    let user = &reply["user"];
    if reply["in_reply_to_id"].as_u64() != Some(comment_id)
        || !(is_bot(user) || user["id"].as_u64() == Some(reply_author_id))
    {
        return false;
    }
    let body = reply["body"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    body.starts_with("fixed in ")
        || body.starts_with("not fixed:")
        || body.contains("addressed in commit")
}

fn safe_branch(branch: &str) -> bool {
    branch.starts_with(|c: char| c.is_ascii_alphanumeric())
        && branch.len() <= 255
        && !branch.contains("..")
        && !branch.ends_with('.')
        && branch.split('/').all(|segment| {
            !segment.is_empty()
                && !segment.starts_with('.')
                && !segment.ends_with(".lock")
                && segment
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disposition_requires_the_exact_parent_and_a_trusted_author() {
        let reply =
            |parent, user| json!({"in_reply_to_id":parent,"user":user,"body":"Fixed in abc"});
        assert!(!disposes_finding(&reply(31, json!({"id":99})), 31, 53));
        assert!(!disposes_finding(&reply(32, json!({"id":53})), 31, 53));
        assert!(disposes_finding(&reply(31, json!({"id":53})), 31, 53));
        assert!(disposes_finding(
            &reply(31, json!({"id":BOT_ID,"type":"Bot","login":BOT_LOGIN})),
            31,
            53
        ));
    }
}
