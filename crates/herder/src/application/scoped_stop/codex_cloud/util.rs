//! Codex Cloud helpers: account defaults, clock, repository parsing, and error results.

use super::super::codex_cloud_accounts::{self as profiles};
use rmcp::model::CallToolResult;
use serde_json::json;

pub(super) fn default_account() -> String {
    profiles::DEFAULT.into()
}

pub(super) fn now() -> u64 {
    chrono::Utc::now().timestamp_millis().max(0) as u64
}

pub(super) fn github_repo(input: &str) -> Option<(&str, &str)> {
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

pub(super) fn error(code: &str, effect: &str) -> CallToolResult {
    CallToolResult::structured_error(json!({"code":code,"effect":effect}))
}
