//! Launch and reconcile Codex Cloud tasks through the scoped owner MCP.

use super::{
    ScopedAuthority,
    codex_cloud_accounts::{self as profiles, Match, cli},
    codex_cloud_provision,
};
use crate::{
    application::{
        claude_web_parent::{ClaudeCliCloudSessionSender, ClaudeWebParent, is_claude_web},
        codex_cloud::{Status, transition},
        completion::{Admission, CompletionCore, ParentSink},
    },
    domain::{address::SessionRef, completion::ChildCompletion},
    mcp::catalog::DeliveryPeer,
    store::intents::SettingAdmission,
};
use rmcp::model::{CallToolResult, Tool};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc, time::Duration};

pub(super) const TOOL: &str = "launch_codex_cloud";
pub(super) const LIST: &str = "list_codex_cloud_accounts";
const SCOPE: &str = "codex-cloud-v1";

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Launch {
    repo: Option<String>,
    env_id: Option<String>,
    account: Option<String>,
    branch: Option<String>,
    attempts: Option<u8>,
    prompt: String,
    name: String,
    sender: DeliveryPeer,
}

#[derive(Serialize, Deserialize)]
struct Job {
    url: String,
    #[serde(default = "default_account")]
    account: String,
    #[serde(default)]
    codex_home: Option<PathBuf>,
    name: String,
    sender: DeliveryPeer,
    status: Status,
    poll_at: u64,
    delay: u64,
    message: Option<String>,
    delivered: bool,
}

fn default_account() -> String {
    profiles::DEFAULT.into()
}

pub(super) fn tool(name: &str) -> Option<Tool> {
    if name == LIST {
        return Some(Tool::new(
            LIST,
            "List configured Codex Cloud accounts and environment counts.",
            Arc::new(
                json!({"type":"object","properties":{},"additionalProperties":false})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        ));
    }
    if name != TOOL {
        return None;
    }
    let schema =
        serde_json::to_value(schemars::schema_for!(Launch)).expect("serializable tool schema");
    Some(Tool::new(
        TOOL,
        "Submit an OpenAI-hosted Codex task by GitHub owner/repo or Codex envId. Herder polls and reports completion to the Claude Web sender.",
        Arc::new(schema.as_object().expect("object schema").clone()),
    ))
}

fn now() -> u64 {
    chrono::Utc::now().timestamp_millis().max(0) as u64
}

fn github_repo(input: &str) -> Option<(&str, &str)> {
    let repo = input
        .strip_prefix("https://github.com/")
        .or_else(|| input.strip_prefix("git@github.com:"))
        .unwrap_or(input);
    let repo = repo
        .trim_end_matches('/')
        .strip_suffix(".git")
        .unwrap_or(repo.trim_end_matches('/'));
    let (owner, name) = repo.split_once('/')?;
    [owner, name]
        .iter()
        .all(|part| {
            !matches!(*part, "" | "." | "..")
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
        .then_some((owner, name))
}

pub(super) async fn list() -> CallToolResult {
    let Some(accounts) = profiles::accounts() else {
        return error("invalid_cloud_accounts_registry", "none");
    };
    let rows = futures_util::future::join_all(accounts.into_iter().map(|account| async move {
        let inventory = profiles::discover(&account.codex_home, None).await;
        json!({"name":account.name,"accountIdPrefix":inventory.account_id_prefix,"environmentCount":inventory.count})
    })).await;
    CallToolResult::structured(json!({"accounts":rows}))
}

fn quota_rejection(output: &std::process::Output) -> bool {
    if output.status.success() || !output.stdout.is_empty() {
        return false;
    }
    let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
    stderr.lines().any(|line| {
        [
            "429 too many requests",
            "status code 429",
            "usage limit reached",
            "quota exceeded",
            "insufficient_quota",
            "serveroverloaded",
            "server_overloaded",
            "model is at capacity",
        ]
        .iter()
        .any(|marker| line.contains(marker))
    })
}

fn task_address(stdout: &[u8]) -> Option<(String, String)> {
    let url = reqwest::Url::parse(std::str::from_utf8(stdout).ok()?.trim()).ok()?;
    let id = url.path().strip_prefix("/codex/tasks/")?;
    if url.scheme() != "https"
        || url.host_str() != Some("chatgpt.com")
        || id.is_empty()
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
    {
        return None;
    }
    Some((id.into(), url.into()))
}

fn error(code: &str, effect: &str) -> CallToolResult {
    CallToolResult::structured_error(json!({"code":code,"effect":effect}))
}

pub(super) async fn launch(authority: &ScopedAuthority, args: Value) -> CallToolResult {
    let Ok(args) = serde_json::from_value::<Launch>(args) else {
        return error("invalid_cloud_launch", "none");
    };
    if args.name.trim().is_empty()
        || args.prompt.trim().is_empty()
        || args.prompt == "-"
        || args.attempts == Some(0)
        || !is_claude_web(&args.sender)
    {
        return error("invalid_cloud_launch", "none");
    }
    // Confirm the fenced store is writable before submitting to the remote CLI.
    if authority
        .callback_store(|writer| writer.get_setting(SCOPE, ""))
        .ok()
        .and_then(Result::ok)
        .is_none()
    {
        return error("cloud_store_unavailable", "none");
    }
    let Some(mut accounts) = profiles::accounts() else {
        return error("invalid_cloud_accounts_registry", "none");
    };
    accounts.retain(|account| {
        args.account
            .as_ref()
            .is_none_or(|name| account.name == *name)
    });
    if accounts.is_empty() {
        return error("unknown_cloud_account", "none");
    }
    let repo = args
        .repo
        .as_deref()
        .map(str::trim)
        .filter(|repo| !repo.is_empty());
    let explicit_env = args
        .env_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty());
    let repo_key = repo
        .and_then(github_repo)
        .map(|(owner, name)| format!("{owner}/{name}"));
    let Some(target) = explicit_env.or(repo_key.as_deref()).or(repo) else {
        return error("cloud_repo_or_env_id_required", "none");
    };
    let repo_lookup = if explicit_env.is_none() {
        repo_key.as_deref()
    } else {
        None
    };
    let candidates = if explicit_env.is_some() && args.account.is_some() {
        vec![(accounts.remove(0), Match::Found(target.to_owned()))]
    } else {
        futures_util::future::join_all(accounts.into_iter().map(|account| async move {
            let matched = profiles::lookup(&account, repo_lookup, target).await;
            (account, matched)
        }))
        .await
    };
    let (matched, remaining): (Vec<_>, Vec<_>) = candidates
        .into_iter()
        .partition(|(_, result)| matches!(result, Match::Found(_)));
    let mut provisioning = Vec::new();
    let branch = args.branch.map(|branch| format!("--branch={branch}"));
    let attempts = args
        .attempts
        .map(|attempts| format!("--attempts={attempts}"));
    let mut submitted = None;
    let mut quota = false;
    for (account, matched) in matched.into_iter().chain(remaining) {
        let environment = match matched {
            Match::Found(env) => env,
            lookup if repo_lookup.is_some() => {
                match codex_cloud_provision::ensure(
                    &account,
                    repo_lookup.expect("canonical GitHub repo"),
                )
                .await
                {
                    Ok(env) => env,
                    Err(failure) => {
                        provisioning.push(failure.diagnostic(&account.name));
                        if failure.unknown {
                            return CallToolResult::structured_error(json!({
                                "code":failure.code, "effect":"unknown", "provisioning":provisioning
                            }));
                        }
                        if !quota
                            && matches!(lookup, Match::Unknown)
                            && matches!(
                                failure.code,
                                "cloud_provisioning_auth_unavailable"
                                    | "cloud_environment_lookup_unavailable"
                            )
                        {
                            target.to_owned()
                        } else {
                            continue;
                        }
                    }
                }
            }
            Match::Unknown if !quota => target.to_owned(),
            _ => continue,
        };
        let env = format!("--env={environment}");
        let mut command = vec!["exec", &env];
        command.extend(branch.as_deref());
        command.extend(attempts.as_deref());
        command.extend(["--", args.prompt.as_str()]);
        let Some(output) = cli(&account.codex_home, repo_key.as_deref(), &command).await else {
            return error("cloud_submission_unconfirmed", "unknown");
        };
        if quota_rejection(&output) {
            quota = true;
            continue;
        }
        let Some((id, url)) = output
            .status
            .success()
            .then(|| task_address(&output.stdout))
            .flatten()
        else {
            return error("cloud_submission_unconfirmed", "unknown");
        };
        submitted = Some((id, url, account));
        break;
    }
    let Some((id, url, account)) = submitted else {
        return CallToolResult::structured_error(json!({
            "code": if quota { "cloud_account_quota_exhausted" } else { "cloud_environment_not_found" },
            "effect":"none",
            "provisioning":provisioning
        }));
    };
    let job = Job {
        url: url.clone(),
        account: account.name,
        codex_home: Some(account.codex_home),
        name: args.name,
        sender: args.sender,
        status: Status::Pending,
        poll_at: now(),
        delay: 0,
        message: None,
        delivered: false,
    };
    let raw = serde_json::to_string(&job).expect("serializable job");
    // Retry only the local write. A contended store must never resubmit a task.
    let mut tracked = false;
    for attempt in 0..5 {
        match authority.callback_store(|mut writer| {
            writer.put_setting_once(SCOPE, &id, &raw, &now().to_string())
        }) {
            Ok(Ok(SettingAdmission::Stored | SettingAdmission::Existing)) => {
                tracked = true;
                break;
            }
            Ok(Ok(SettingAdmission::Conflict)) => break,
            _ if attempt < 4 => tokio::time::sleep(Duration::from_millis(100 << attempt)).await,
            _ => break,
        }
    }
    let data = json!({"taskId":id,"taskUrl":url,"status":job.status,"tracked":tracked,"account":job.account,"provisioning":provisioning});
    if tracked {
        CallToolResult::structured(data)
    } else {
        CallToolResult::structured_error(
            json!({"code":"cloud_tracking_unconfirmed","effect":"submitted","task":data}),
        )
    }
}

fn diff_summary(diff: &str) -> Option<String> {
    let mut files = 0;
    let (mut added, mut removed) = (0, 0);
    let mut hunk = false;
    for line in diff.lines() {
        if line.starts_with("diff --git ") {
            files += 1;
            hunk = false;
        } else if line.starts_with("@@ ") {
            hunk = true;
        } else if hunk {
            added += usize::from(line.starts_with('+'));
            removed += usize::from(line.starts_with('-'));
        }
    }
    (files > 0).then(|| format!("{files} file(s), +{added}/-{removed}"))
}

fn callback_message(job: &Job, id: &str, status_text: &str, diff: Option<&str>) -> String {
    let detail = status_text
        .lines()
        .find(|line| line.starts_with('['))
        .and_then(|line| line.split_once("] "))
        .map(|(_, title)| title.trim())
        .filter(|title| !title.is_empty())
        .unwrap_or("See the Cloud task for details");
    let outcome = if job.status == Status::Completed {
        "completed"
    } else {
        "failed"
    };
    let mut message = format!(
        "[herder callback] Codex {} ({id}) outcome={outcome}: finished: {detail}\nTask: {}",
        job.name, job.url,
    );
    message.push_str(&format!("\nAccount: {}", job.account));
    let pr = status_text
        .split_whitespace()
        .find(|item| item.starts_with("https://github.com/") && item.contains("/pull/"));
    if let Some(pr) = pr {
        message.push_str(&format!("\nPR: {pr}"));
    }
    if let Some(summary) = diff.and_then(diff_summary) {
        message.push_str(&format!("\nDiff: {summary}"));
    }
    message
}

fn save(authority: &ScopedAuthority, id: &str, revision: u64, job: &Job) -> bool {
    let raw = serde_json::to_string(job).expect("serializable job");
    matches!(
        authority.callback_store(|mut writer| {
            writer.compare_and_set_setting(SCOPE, id, revision, &raw, &now().to_string())
        }),
        Ok(Ok(true))
    )
}

fn deliver(authority: &ScopedAuthority, id: &str, job: &Job) -> bool {
    let event = ChildCompletion {
        event_id: "terminal".into(),
        child: SessionRef(format!("codex-cloud:{id}")),
        parent: Some(SessionRef(format!(
            "claude-web:{}",
            job.sender.native_session_id
        ))),
        confirmed: true,
        parent_stopped: false,
    };
    let Ok(Some(lease)) = authority.callback_store(|writer| {
        let mut core = CompletionCore::new(writer, now);
        match core.accept_payload(&event, json!({"message":job.message})) {
            Ok(Admission::Accepted | Admission::Duplicate) => {
                if core.is_finished(&event).unwrap_or(false) {
                    return Some(None);
                }
                core.acquire_lease(&event, 600_000).ok().map(Some)
            }
            _ => None,
        }
    }) else {
        return false;
    };
    let Some(lease) = lease else {
        return true;
    };
    let sender = ClaudeCliCloudSessionSender::default();
    let sink = ClaudeWebParent {
        session_id: &job.sender.native_session_id,
        sender: &sender,
    };
    let result = sink.send(&lease.item);
    authority
        .callback_store(|writer| {
            let mut core = CompletionCore::new(writer, now);
            match result {
                Ok(receipt) => core.complete(&event, lease, receipt).unwrap_or(false),
                Err(error) => {
                    let _ = core.release(&event, lease, &error);
                    false
                }
            }
        })
        .unwrap_or(false)
}

pub(super) async fn tick(authority: Arc<ScopedAuthority>) {
    let Ok(Ok(rows)) = authority.callback_store(|writer| writer.list_settings(SCOPE, "")) else {
        return;
    };
    for (id, raw) in rows {
        let Ok(hint) = serde_json::from_str::<Job>(&raw) else {
            continue;
        };
        if hint.delivered || hint.poll_at > now() {
            continue;
        }
        let Ok(Ok(Some((mut revision, raw)))) =
            authority.callback_store(|writer| writer.get_setting_versioned(SCOPE, &id))
        else {
            continue;
        };
        let Ok(mut job) = serde_json::from_str::<Job>(&raw) else {
            continue;
        };
        if job.delivered || job.poll_at > now() {
            continue;
        }
        if !job.status.terminal() {
            // The official CLI exits 1 for pending, error and applied alike.
            let Some(home) = job.codex_home.clone().or_else(profiles::default_home) else {
                continue;
            };
            let output = cli(&home, None, &["status", &id]).await;
            let stdout = output
                .as_ref()
                .and_then(|out| std::str::from_utf8(&out.stdout).ok())
                .unwrap_or("");
            let observed = Status::from_cli(stdout);
            job.status = transition(job.status, observed);
            job.delay = (job.delay * 2).clamp(2_000, 60_000);
            job.poll_at = now() + job.delay;
            if job.status.terminal() {
                let diff = if job.status == Status::Completed {
                    cli(&home, None, &["diff", &id])
                        .await
                        .filter(|out| out.status.success())
                } else {
                    None
                };
                let diff = diff
                    .as_ref()
                    .and_then(|out| std::str::from_utf8(&out.stdout).ok());
                job.message = Some(callback_message(&job, &id, stdout, diff));
                job.poll_at = 0;
            }
            if !save(&authority, &id, revision, &job) {
                continue;
            }
            revision += 1;
        }
        if job.status.terminal() {
            let authority = authority.clone();
            let _ = tokio::task::spawn_blocking(move || {
                if deliver(&authority, &id, &job) {
                    job.delivered = true;
                    save(&authority, &id, revision, &job);
                }
            })
            .await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_callback_uses_terminal_outcome_and_available_urls() {
        let job = Job {
            url: "https://chatgpt.com/codex/tasks/task_fixture".into(),
            account: "fixture-account".into(),
            codex_home: None,
            name: "fixture".into(),
            sender: DeliveryPeer {
                host_id: "claude-web".into(),
                harness: "claude".into(),
                native_session_id: "session_fixture".into(),
            },
            status: Status::Failed,
            poll_at: 0,
            delay: 0,
            message: None,
            delivered: false,
        };
        let reply = callback_message(
            &job,
            "task_fixture",
            "[ERROR] Task failed\nhttps://github.com/owner/repo/pull/42",
            None,
        );
        assert!(
            reply.contains("Codex fixture (task_fixture) outcome=failed: finished: Task failed")
        );
        assert!(reply.contains(&job.url));
        assert!(reply.contains("Account: fixture-account"));
        assert!(reply.contains("PR: https://github.com/owner/repo/pull/42"));
    }
}
