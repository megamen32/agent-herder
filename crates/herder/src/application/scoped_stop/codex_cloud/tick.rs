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

fn poll_deadline(job: &Job) -> Option<u64> {
    (!job.delivered).then_some(job.poll_at)
}

pub(in crate::application::scoped_stop) fn next_poll(authority: &ScopedAuthority) -> Result<Option<u64>, &'static str> {
    let reader = authority.read_snapshot().map_err(|_| "cloud_schedule_unavailable")?;
    let mut statement = reader.connection().prepare(
        "SELECT value_json FROM settings WHERE scope=?1 AND
         CASE WHEN json_valid(value_json) THEN json_extract(value_json,'$.delivered') IS NOT 1 ELSE 0 END"
    ).map_err(|_| "cloud_schedule_unavailable")?;
    let rows = statement.query_map([SCOPE], |row| row.get::<_, String>(0))
        .map_err(|_| "cloud_schedule_unavailable")?;
    let mut due = None;
    for row in rows {
        let raw = row.map_err(|_| "cloud_schedule_unavailable")?;
        if let Ok(job) = serde_json::from_str::<Job>(&raw) {
            due = due.into_iter().chain(poll_deadline(&job)).min();
        }
    }
    Ok(due)
}

/// The jobs to look at now, all from one snapshot. It takes no writer slot, so
/// a busy writer does not hide a job, and it is given back before the slow calls.
fn due_jobs(authority: &ScopedAuthority, at: u64) -> Vec<(String, u64, Job)> {
    let Ok(reader) = authority.read_snapshot() else {
        return Vec::new();
    };
    let Ok(rows) = reader.list_settings(SCOPE, "") else {
        return Vec::new();
    };
    rows.into_iter()
        .filter_map(|(id, raw)| {
            let hint = serde_json::from_str::<Job>(&raw).ok()?;
            if poll_deadline(&hint).is_none_or(|due| due > at) {
                return None;
            }
            let (revision, raw) = reader.get_setting_versioned(SCOPE, &id).ok()??;
            let job = serde_json::from_str::<Job>(&raw).ok()?;
            poll_deadline(&job).is_some_and(|due| due <= at).then_some((id, revision, job))
        })
        .collect()
}

pub(in crate::application::scoped_stop) async fn tick(authority: Arc<ScopedAuthority>) {
    for (id, mut revision, mut job) in due_jobs(&authority, now()) {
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
    use crate::store::v4_fixture;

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
    fn only_an_undelivered_job_has_a_poll_deadline() {
        assert_eq!(poll_deadline(&job(Status::Completed, 0, true)), None);
        assert_eq!(poll_deadline(&job(Status::Completed, 0, false)), Some(0));
        assert_eq!(poll_deadline(&job(Status::Completed, 400, false)), Some(400));
    }

    #[test]
    fn a_busy_writer_does_not_hide_a_due_job() {
        let (_root, path, gate) = v4_fixture();
        drop(gate);
        let authority = ScopedAuthority::new(path.clone(), path.with_file_name("gate"), "v5-fixture".into()).unwrap();
        authority.callback_store(|mut writer| {
            for (id, job) in [
                ("due", job(Status::Completed, 0, false)),
                ("future", job(Status::Completed, 200, false)),
                ("delivered", job(Status::Completed, 0, true)),
            ] {
                writer.put_setting_once(SCOPE, id, &serde_json::to_string(&job).unwrap(), "100").unwrap();
            }
        }).unwrap();
        let found = authority.callback_store(|_writer| {
            std::thread::scope(|scope| scope.spawn(|| due_jobs(&authority, 100)).join().unwrap())
        }).unwrap();
        assert_eq!(found.iter().map(|(id, _, _)| id.as_str()).collect::<Vec<_>>(), ["due"]);
    }
}
