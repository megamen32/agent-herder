//! Stop and archive share the same exact, native quiet-cancel operation.
use super::{connection::OpenCodeConnection, read::OpenCodeSessionReader};
use crate::{application::scoped_stop::mcp_stop::BackgroundStop, domain::address::SessionAddress};
use reqwest::{Method, StatusCode};
use serde_json::Value;
use std::{collections::BTreeSet, time::Duration};

pub(super) const JOBS_PATH: &str = "/api/experimental/job";
pub(super) const QUIET_CANCEL_ROUTE: &str = "/api/experimental/job/{id}/cancel";
const BUDGET: Duration = Duration::from_secs(5);

#[derive(Default, Debug, PartialEq, Eq)]
struct Shells<'a> {
    cancel: BTreeSet<&'a str>,
    running: usize,
    may_notify: bool,
}

fn shells<'a>(jobs: &'a [Value], session: &str) -> Option<Shells<'a>> {
    let mut observation = Shells::default();
    for job in jobs {
        // The list API is instance-wide; do not rely on its filter to authorize a cancel.
        if job["sessionID"].as_str()? != session || job["kind"].as_str()? != "shell" {
            continue;
        }
        let persistent = match job.get("persistent") {
            None => false,
            Some(value) => value.as_bool()?,
        };
        match job["status"].as_str()? {
            "running" => {
                observation.running += 1;
                // A declared persistent service is not a disposable background command.
                if !persistent {
                    let id = job["id"].as_str()?;
                    if id.is_empty()
                        || !id
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                    {
                        return None;
                    }
                    observation.cancel.insert(id);
                }
            }
            // The native list includes unconsumed results. Quiet cancel cannot retract
            // an already completed job's notification.
            "completed" | "cancelled" | "error" => observation.may_notify |= !persistent,
            _ => return None,
        }
    }
    Some(observation)
}

fn outcome(after: Option<Shells<'_>>, may_notify: bool, all_accepted: bool) -> BackgroundStop {
    match after {
        Some(after) if after.running > 0 => BackgroundStop::StillRunning {
            count: after.running,
        },
        Some(after) if !after.may_notify && !may_notify && all_accepted => BackgroundStop::Stopped,
        _ => BackgroundStop::Unconfirmed,
    }
}

pub(super) async fn quiet_stop(
    connection: &OpenCodeConnection,
    target: &SessionAddress,
) -> BackgroundStop {
    if !connection.api().has_quiet_job_cancel {
        return BackgroundStop::Unsupported;
    }
    if target.instance != *connection.instance() {
        return BackgroundStop::Unconfirmed;
    }
    let id = &target.native_session_id;
    let reader = OpenCodeSessionReader::new(connection.clone());
    let settle = async {
        let before = reader.background_jobs(Some(id)).await?;
        let plan = shells(&before, id)?;
        if plan.cancel.is_empty() {
            return Some(outcome(Some(plan), false, true));
        }
        let mut all_accepted = true;
        for job in plan.cancel {
            // HTTP 204 is also returned when a job is already settling. Do not
            // retry the write or assume that status alone proves the process stopped.
            let request = connection
                .request(
                    "herder-quiet-cancel-job",
                    Method::POST,
                    &format!("{JOBS_PATH}/{job}/cancel?quiet=true"),
                )
                .ok()?;
            all_accepted &= request
                .send()
                .await
                .is_ok_and(|r| r.status() == StatusCode::NO_CONTENT);
        }
        let after = reader.background_jobs(Some(id)).await?;
        Some(outcome(shells(&after, id), plan.may_notify, all_accepted))
    };
    tokio::time::timeout(BUDGET, settle)
        .await
        .ok()
        .flatten()
        .unwrap_or(BackgroundStop::Unconfirmed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_running_transient_shells_of_this_session_can_be_cancelled() {
        let rows = json!([
            {"id":"shell_ok","sessionID":"wanted","kind":"shell","status":"running"},
            {"id":"shell_persistent","sessionID":"wanted","kind":"shell","status":"running","persistent":true},
            {"id":"shell_other","sessionID":"other","kind":"shell","status":"running"},
            {"id":"subagent","sessionID":"wanted","kind":"subagent","status":"running"},
            {"id":"shell_done","sessionID":"wanted","kind":"shell","status":"completed"}
        ]);
        assert_eq!(
            shells(rows.as_array().unwrap(), "wanted"),
            Some(Shells {
                cancel: BTreeSet::from(["shell_ok"]),
                running: 2,
                may_notify: true,
            })
        );
        for id in ["", "a/b", "id?quiet=false", "%20"] {
            let item = json!({"id":id,"sessionID":"wanted","kind":"shell","status":"running"});
            assert_eq!(shells(&[item], "wanted"), None);
        }
    }

    #[test]
    fn an_acknowledgement_without_a_readback_does_not_confirm_cleanup() {
        use BackgroundStop::*;
        for (after, may_notify, accepted, expected) in [
            (Some(Shells::default()), false, true, Stopped),
            (Some(Shells::default()), true, true, Unconfirmed),
            (Some(Shells::default()), false, false, Unconfirmed),
            (None, false, true, Unconfirmed),
            (
                Some(Shells {
                    running: 1,
                    ..Shells::default()
                }),
                false,
                true,
                StillRunning { count: 1 },
            ),
            (
                Some(Shells {
                    may_notify: true,
                    ..Shells::default()
                }),
                false,
                true,
                Unconfirmed,
            ),
        ] {
            assert_eq!(outcome(after, may_notify, accepted), expected);
        }
    }
}
