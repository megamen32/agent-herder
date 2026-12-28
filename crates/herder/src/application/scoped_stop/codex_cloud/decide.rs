//! Pure Codex Cloud decisions: rejections, prompts, task addresses, and summaries (no I/O).

use super::types::*;
use crate::application::codex_cloud::Status;

pub(super) fn quota_rejection(output: &std::process::Output) -> bool {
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

pub(super) fn generic_prompt(args: &Launch) -> String {
    format!(
        "Work on the real host through GPTAdmin. Repository: {}. Checkout: {}. Host: {}.\n\
         Before calling GPTAdmin, install the client in the current sandbox by running this shell block exactly:\n\
         ```sh\numask 077\nmkdir -p /tmp/herder-gptadmin\ncat > /tmp/herder-gptadmin/client.py <<'HERDER_GPTADMIN_CLIENT'\n{}HERDER_GPTADMIN_CLIENT\n```\n\
         Run `python3 /tmp/herder-gptadmin/client.py TOOL JSON_ARGUMENTS` to call GPTAdmin. \
         Use discover/schema as needed; use exec with `mcp.call` for the real host. Keep credentials private. \
         For requested changes, edit on the real host, deploy, live-check the result, then push to main \
         (or open a PR if requested). Apply only the actions requested below; a file-only check does not \
         require a repo edit or deploy. Finish with a short report of what you did and verified.\n\n{}",
        args.repo.as_deref().unwrap_or("(see task)"),
        args.path.as_deref().unwrap_or("(resolve on host)"),
        args.host.as_deref().unwrap_or("(see task)"),
        include_str!("../codex_cloud_gptadmin.py"),
        args.prompt
    )
}

pub(super) fn environment_rejected(output: &std::process::Output) -> bool {
    if output.status.success() || !output.stdout.is_empty() {
        return false;
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    stderr.lines().any(|line| {
        line.contains("no cloud environments are available for this workspace")
            || (line.contains("environment '") && line.contains("' not found; run `codex cloud`"))
    })
}

pub(super) fn task_address(stdout: &[u8]) -> Option<(String, String)> {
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

pub(super) fn diff_summary(diff: &str) -> Option<String> {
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

pub(super) fn callback_message(
    job: &Job,
    id: &str,
    status_text: &str,
    diff: Option<&str>,
) -> String {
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
