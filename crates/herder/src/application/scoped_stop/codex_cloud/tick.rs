//! Codex Cloud reconciliation tick (effects).

use super::super::{
    ScopedAuthority,
    codex_cloud_accounts::{self as profiles, cli},
    codex_cloud_provision,
};
use super::decide::*;
use super::store::*;
use super::types::*;
use super::util::*;
use crate::application::codex_cloud::{Status, transition};
use std::sync::Arc;

fn due_jobs(reader: &crate::store::Writer, at: u64) -> Vec<(String, u64, Job)> {
    let Ok(rows) = reader.list_settings(SCOPE, "") else {
        return Vec::new();
    };
    rows.into_iter()
        .filter_map(|(id, raw)| {
            let hint = serde_json::from_str::<Job>(&raw).ok()?;
            if hint.delivered || hint.poll_at > at {
                return None;
            }
            let (revision, raw) = reader.get_setting_versioned(SCOPE, &id).ok()??;
            let job = serde_json::from_str::<Job>(&raw).ok()?;
            (!job.delivered && job.poll_at <= at).then_some((id, revision, job))
        })
        .collect()
}

pub(in crate::application::scoped_stop) async fn tick(authority: Arc<ScopedAuthority>) {
    // Keep discovery and per-job reads on one immutable snapshot. A writer
    // held by another task must not make a read-only reconciliation tick give
    // up on all jobs.
    let Ok(reader) = authority.read_snapshot() else {
        return;
    };
    for (id, mut revision, mut job) in due_jobs(&reader, now()) {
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
            let previous_status = job.status;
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
                let mut message = callback_message(&job, &id, stdout, diff);
                if job.mode == Mode::Generic {
                    if let Some(report) = codex_cloud_provision::final_report(&home, &id).await {
                        message.push_str(&format!("\nReport: {report}"));
                    } else if job.status == Status::Completed && job.delay < 60_000 {
                        // Terminal status can arrive before the assistant's final message.
                        job.status = previous_status;
                        let _ = save(&authority, &id, revision, &job);
                        continue;
                    }
                }
                job.message = Some(message);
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

    fn job(status: Status, poll_at: u64, delivered: bool) -> Job {
        Job {
            url: "https://codex.test/task".into(),
            mode: Mode::Repo,
            account: "fixture".into(),
            codex_home: None,
            name: "fixture".into(),
            sender: crate::mcp::catalog::DeliveryPeer {
                host_id: "host".into(),
                harness: "claude".into(),
                native_session_id: "parent".into(),
            },
            status,
            poll_at,
            delay: 2_000,
            message: None,
            delivered,
        }
    }

    #[test]
    fn one_read_snapshot_keeps_due_terminal_jobs_visible() {
        let mut writer = crate::store::Writer::temporary().unwrap();
        let due = serde_json::to_string(&job(Status::Completed, 0, false)).unwrap();
        let future = serde_json::to_string(&job(Status::Completed, 200, false)).unwrap();
        let delivered = serde_json::to_string(&job(Status::Completed, 0, true)).unwrap();
        for (id, raw) in [("due", due), ("future", future), ("delivered", delivered)] {
            writer
                .put_setting_once(SCOPE, id, &raw, "100")
                .unwrap();
        }
        let rows = due_jobs(&writer, 100);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, "due");
        assert!(rows[0].2.status.terminal());
    }
}
