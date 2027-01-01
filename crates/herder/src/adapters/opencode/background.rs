//! Cancel only the named OpenCode session's running shell jobs.
use super::{connection::OpenCodeConnection, create::valid_native_session_id};
use crate::{
    application::scoped_stop::mcp_stop::BackgroundCommands, domain::address::SessionAddress,
};
use futures_util::{stream, StreamExt};
use reqwest::{Method, StatusCode};
use serde::Deserialize;
use std::time::Duration;

#[derive(Deserialize)]
struct JobList {
    data: Vec<Job>,
}

#[derive(Deserialize)]
struct Job {
    id: String,
    #[serde(rename = "sessionID")]
    session: String,
    kind: String,
    status: String,
}

// Treat an inconsistent listing as unknown, never as authority to cancel.
fn exact_running_ids(list: JobList, session: &str) -> Option<Vec<String>> {
    let mut ids = Vec::new();
    for job in list.data {
        if job.session != session
            || job.kind != "shell"
            || job.status != "running"
            || job.id.is_empty()
            || job.id.len() > 256
            || !job
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            return None;
        }
        ids.push(job.id);
    }
    ids.sort_unstable();
    ids.dedup();
    Some(ids)
}

async fn running(connection: &OpenCodeConnection, session: &str) -> Option<Vec<String>> {
    let response = connection
        .request(
            "herder-list-running-shells",
            Method::GET,
            &format!("/api/experimental/job?sessionID={session}&kind=shell&status=running"),
        )
        .ok()?
        .send()
        .await
        .ok()?;
    if response.status() != StatusCode::OK {
        return None;
    }
    let bytes = response.bounded_bytes(1024 * 1024).await?;
    exact_running_ids(serde_json::from_slice(&bytes).ok()?, session)
}

pub async fn stop_background_commands(
    connection: &OpenCodeConnection,
    target: &SessionAddress,
) -> BackgroundCommands {
    let session = &target.native_session_id;
    if target.instance != *connection.instance() || !valid_native_session_id(session) {
        return BackgroundCommands::Unverified;
    }
    if !connection.api().has_quiet_job_cancel {
        return BackgroundCommands::Unsupported;
    }
    let list_budget = Duration::from_secs(2);
    let Ok(Some(ids)) = tokio::time::timeout(list_budget, running(connection, session)).await
    else {
        return BackgroundCommands::Unverified;
    };
    if ids.is_empty() {
        return BackgroundCommands::NoneObserved;
    }
    let cancels = stream::iter(ids).for_each_concurrent(8, |id| async move {
        let Ok(request) = connection.request(
            "herder-quiet-cancel-shell",
            Method::POST,
            &format!("/api/experimental/job/{id}/cancel?quiet=true"),
        ) else {
            return;
        };
        // 204 also means the job already finished. A missed reply is not
        // a signal to resend. Read back the job list instead.
        let _ = request.send().await;
    });
    let _ = tokio::time::timeout(Duration::from_secs(4), cancels).await;
    // Keep an independent read budget even if a cancellation timed out.
    let remaining = tokio::time::timeout(list_budget, running(connection, session))
        .await
        .ok()
        .flatten()
        .map(|ids| ids.len());
    remaining_status(remaining)
}

fn remaining_status(remaining: Option<usize>) -> BackgroundCommands {
    match remaining {
        Some(0) => BackgroundCommands::NoneObserved,
        Some(count) => BackgroundCommands::StillRunning(count),
        None => BackgroundCommands::Unverified,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_missing_readback_does_not_confirm_cleanup() {
        assert_eq!(remaining_status(None), BackgroundCommands::Unverified);
        assert_eq!(remaining_status(Some(0)), BackgroundCommands::NoneObserved);
        assert_eq!(
            remaining_status(Some(3)),
            BackgroundCommands::StillRunning(3)
        );
    }

    #[test]
    fn selects_only_exact_safe_running_shell_ids() {
        let list = |id: &str, session: &str, kind: &str, status: &str| {
            serde_json::from_value(json!({"data":[
                {"id":id,"sessionID":session,"kind":kind,"status":status},
                {"id":id,"sessionID":session,"kind":kind,"status":status}
            ]}))
            .unwrap()
        };
        assert_eq!(
            exact_running_ids(list("job_1", "ses_1", "shell", "running"), "ses_1"),
            Some(vec!["job_1".into()])
        );
        for (id, session, kind, status) in [
            ("../other", "ses_1", "shell", "running"),
            ("job_1", "ses_2", "shell", "running"),
            ("job_1", "ses_1", "image", "running"),
            ("job_1", "ses_1", "shell", "completed"),
        ] {
            assert_eq!(
                exact_running_ids(list(id, session, kind, status), "ses_1"),
                None
            );
        }
    }
}
