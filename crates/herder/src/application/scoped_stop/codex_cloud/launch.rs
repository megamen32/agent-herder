//! Codex Cloud task launch: provisioning and the first admitted turn.

use super::super::{
    ScopedAuthority,
    codex_cloud_accounts::{self as profiles, Match, cli},
    codex_cloud_provision,
};
use super::decide::*;
use super::types::*;
use super::util::*;
use crate::{
    application::{claude_web_parent::is_claude_web, codex_cloud::Status},
    store::intents::SettingAdmission,
};
use rmcp::model::CallToolResult;
use serde_json::{Value, json};
use std::time::Duration;

pub(in crate::application::scoped_stop) async fn launch(
    authority: &ScopedAuthority,
    args: Value,
) -> CallToolResult {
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
    let target = explicit_env.or(repo_key.as_deref()).or(repo);
    if args.mode == Mode::Repo && target.is_none() {
        return error("cloud_repo_or_env_id_required", "none");
    }
    let target = target.unwrap_or("");
    let repo_lookup = if explicit_env.is_none() {
        repo_key.as_deref()
    } else {
        None
    };
    let candidates = if args.mode == Mode::Generic {
        accounts
            .into_iter()
            .map(|account| (account, Match::Missing))
            .collect()
    } else if explicit_env.is_some() && args.account.is_some() {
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
    let branch = args
        .branch
        .as_ref()
        .map(|branch| format!("--branch={branch}"));
    let attempts = args
        .attempts
        .map(|attempts| format!("--attempts={attempts}"));
    let mut submitted = None;
    let mut quota = false;
    'accounts: for (account, matched) in matched.into_iter().chain(remaining) {
        let mut mode = args.mode;
        let mut repo_environment = match matched {
            Match::Found(env) => Some(env),
            lookup if mode == Mode::Repo && repo_lookup.is_some() => {
                match codex_cloud_provision::ensure(
                    &account,
                    repo_lookup.expect("canonical GitHub repo"),
                )
                .await
                {
                    Ok(env) => Some(env),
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
                            Some(target.to_owned())
                        } else {
                            mode = Mode::Generic;
                            None
                        }
                    }
                }
            }
            Match::Unknown if mode == Mode::Repo && !quota => Some(target.to_owned()),
            _ => None,
        };
        loop {
            let environment = if mode == Mode::Generic {
                match codex_cloud_provision::ensure_generic(&account).await {
                    Ok(env) => env,
                    Err(failure) => {
                        provisioning.push(failure.diagnostic(&account.name));
                        if failure.unknown {
                            return CallToolResult::structured_error(json!({
                                "code":failure.code, "effect":"unknown", "provisioning":provisioning
                            }));
                        }
                        continue 'accounts;
                    }
                }
            } else if let Some(env) = repo_environment.take() {
                env
            } else {
                continue 'accounts;
            };
            let env = format!("--env={environment}");
            let mut command = vec!["exec", &env];
            let wrapped;
            let (origin, prompt) = if mode == Mode::Generic {
                wrapped = generic_prompt(&args);
                (None, wrapped.as_str())
            } else {
                command.extend(branch.as_deref());
                (repo_key.as_deref(), args.prompt.as_str())
            };
            command.extend(attempts.as_deref());
            command.extend(["--", prompt]);
            let Some(output) = cli(&account.codex_home, origin, &command).await else {
                return error("cloud_submission_unconfirmed", "unknown");
            };
            if quota_rejection(&output) {
                quota = true;
                continue 'accounts;
            }
            if mode == Mode::Repo && repo_key.is_some() && environment_rejected(&output) {
                mode = Mode::Generic;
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
            submitted = Some((id, url, account, mode));
            break 'accounts;
        }
    }
    let Some((id, url, account, mode)) = submitted else {
        return CallToolResult::structured_error(json!({
            "code": if quota { "cloud_account_quota_exhausted" } else { "cloud_environment_not_found" },
            "effect":"none",
            "provisioning":provisioning
        }));
    };
    let job = Job {
        url: url.clone(),
        mode,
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
    let data = json!({"taskId":id,"taskUrl":url,"status":job.status,"tracked":tracked,"account":job.account,"mode":job.mode,"provisioning":provisioning});
    if tracked {
        CallToolResult::structured(data)
    } else {
        CallToolResult::structured_error(
            json!({"code":"cloud_tracking_unconfirmed","effect":"submitted","task":data}),
        )
    }
}
