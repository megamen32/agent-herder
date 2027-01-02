//! OpenCode's native per-job quiet cancellation (the worker reply-boundary probe documents this API).
use super::{connection::OpenCodeConnection, control::valid_session_id};
use crate::{application::scoped_stop::BackgroundCommands, domain::address::SessionAddress};
use reqwest::Method;
use serde::Deserialize;
use std::time::Duration;

#[derive(Deserialize)]
struct Jobs {
    data: Vec<Job>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Job {
    id: String,
    session_id: String,
    kind: String,
    status: String,
}

fn running_shells(jobs: Jobs, session: &str) -> Option<Vec<String>> {
    jobs.data
        .into_iter()
        .filter(|job| job.status == "running")
        .map(|job| {
            // The cancel route isn't session scoped: validate ownership even when
            // the list request had an exact session filter.
            (job.session_id == session
                && job.kind == "shell"
                && !job.id.is_empty()
                && job
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')))
            .then_some(job.id)
        })
        .collect()
}

async fn running(connection: &OpenCodeConnection, session: &str) -> Option<Vec<String>> {
    let path = format!("/api/experimental/job?sessionID={session}&kind=shell&status=running");
    let reply = connection
        .request("herder-list-background", Method::GET, &path)
        .ok()?
        .send()
        .await
        .ok()?;
    if !reply.status().is_success() {
        return None;
    }
    let bytes = reply.bounded_bytes(2 * 1024 * 1024).await?;
    running_shells(serde_json::from_slice(&bytes).ok()?, session)
}

fn cancel_result(remaining: Option<Vec<String>>, all_acknowledged: bool) -> BackgroundCommands {
    match remaining {
        Some(jobs) if !jobs.is_empty() => BackgroundCommands::StillRunning,
        Some(_) if all_acknowledged => BackgroundCommands::NoneRunning,
        _ => BackgroundCommands::Unconfirmed,
    }
}

pub(super) async fn cancel_quietly(
    connection: &OpenCodeConnection,
    target: &SessionAddress,
) -> BackgroundCommands {
    if !connection.api().has_quiet_jobs {
        return BackgroundCommands::Unsupported;
    }
    let id = &target.native_session_id;
    if target.instance != *connection.instance() || !valid_session_id(id) {
        return BackgroundCommands::Unconfirmed;
    }
    tokio::time::timeout(Duration::from_secs(8), async {
        let Some(mut initial) = running(connection, id).await else {
            return BackgroundCommands::Unconfirmed;
        };
        if initial.is_empty() {
            return BackgroundCommands::NoneRunning;
        }
        initial.sort_unstable();
        initial.dedup();
        let outcomes = futures_util::future::join_all(initial.into_iter().map(|job| async move {
            let path = format!("/api/experimental/job/{job}/cancel?quiet=true");
            match connection.request("herder-cancel-background", Method::POST, &path) {
                Ok(request) => request
                    .send()
                    .await
                    .is_ok_and(|reply| reply.status().as_u16() == 204),
                Err(_) => false,
            }
        }))
        .await;
        // A 204 can also mean the job was already settling or gone. In
        // particular it does not prove a still-listed job stopped.
        cancel_result(
            running(connection, id).await,
            outcomes.into_iter().all(|ok| ok),
        )
    })
    .await
    .unwrap_or(BackgroundCommands::Unconfirmed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_running_owned_shells_are_safe_to_cancel() {
        for (session, kind, status, id, expected) in [
            (
                "ses_1",
                "shell",
                "running",
                "job_1",
                Some(vec!["job_1".into()]),
            ),
            ("ses_2", "shell", "running", "job_1", None),
            ("ses_1", "subagent", "running", "job_1", None),
            ("ses_1", "shell", "running", "../other", None),
            ("ses_1", "shell", "completed", "job_1", Some(vec![])),
        ] {
            let jobs = serde_json::from_value(json!({"data":[
                {"id":id,"sessionID":session,"kind":kind,"status":status}
            ]}))
            .unwrap();
            assert_eq!(running_shells(jobs, "ses_1"), expected);
        }
    }

    #[test]
    fn cancellation_ack_is_not_proof_that_the_job_is_gone() {
        use BackgroundCommands::*;
        assert_eq!(
            cancel_result(Some(vec!["job_1".into()]), true),
            StillRunning
        );
        assert_eq!(cancel_result(Some(vec![]), true), NoneRunning);
        assert_eq!(cancel_result(Some(vec![]), false), Unconfirmed);
        assert_eq!(cancel_result(None, true), Unconfirmed);
    }
}
