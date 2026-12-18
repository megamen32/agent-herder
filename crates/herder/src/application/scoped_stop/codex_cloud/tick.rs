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

pub(in crate::application::scoped_stop) async fn tick(authority: Arc<ScopedAuthority>) {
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
