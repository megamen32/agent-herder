use super::*;
use crate::workflows::{PendingCall, WorkflowApplication};
use futures_util::{future::BoxFuture, stream, StreamExt};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::process::Stdio;
use std::time::Duration;

const KEY: &str = "ci-evidence-v1";
const CONTROLLER: &str = "merge-green";

pub(in crate::workflows) async fn run(
    app: &WorkflowApplication,
    run_id: &str,
    call: &PendingCall,
) -> Result<Value, String> {
    let (workflow, revision) = app.workflow_identity_for_run(run_id)?;
    match (workflow.as_str(), call.args["op"].as_str()) {
        (CONTROLLER, Some("ci-observe")) => {
            let scan: Scan =
                serde_json::from_value(call.args["scan"].clone()).map_err(|e| e.to_string())?;
            let (mut ledger, previous) = load(app)?;
            if scan.at > super::super::util::unix_ms() {
                return Err("CI evidence timestamp is in the future".to_owned());
            }
            if ledger.last_scan.is_some_and(|last| scan.at <= last) {
                return Ok(Value::Null);
            }
            ledger.record(scan);
            save(app, &ledger, previous, run_id, &call.key, Some(revision))?;
            Ok(Value::Null)
        }
        ("daily-check", Some("ci-fade")) => {
            let (ledger, _) = load(app)?;
            let now = call.args["at"].as_u64().ok_or("ci-fade needs at")?;
            let mut work: Vec<_> = ledger
                .stops
                .iter()
                .filter(|(_, s)| s.changed.is_none() && s.last_lookup < now)
                .collect();
            // Always give never-read stops a turn. Retry ambiguous and unavailable reads
            // on a later day, rather than fabricating a negative observation.
            work.sort_by_key(|(_, s)| (s.last_lookup, s.seen));
            // Own each lookup in a Send future so the workflow executor can spawn
            // this operation without a higher-ranked borrow from the ledger.
            let lookups: Vec<BoxFuture<'static, Lookup>> = work
                .into_iter()
                .take(32)
                .map(|(key, stop)| lookup(key.clone(), stop.clone()))
                .collect();
            let facts: Vec<_> = stream::iter(lookups).buffer_unordered(8).collect().await;

            // Do not write a stale copy over a merge-green scan (or an overlapping daily).
            for _ in 0..3 {
                let (mut current, previous) = load(app)?;
                let updated = current.reconcile(&facts, now);
                if !updated {
                    return Ok(json!(current.report(crate::workflows::util::unix_ms())));
                }
                match save(app, &current, previous, run_id, &call.key, None) {
                    Ok(()) => {
                        return Ok(json!(load(app)?
                            .0
                            .report(crate::workflows::util::unix_ms())))
                    }
                    Err(e) if e == "workflow state revision conflict" => continue,
                    Err(e) => return Err(e),
                }
            }
            Err("ci evidence changed during reconciliation".to_owned())
        }
        _ => Err("CI evidence is only available to merge-green and daily-check".to_owned()),
    }
}

fn load(app: &WorkflowApplication) -> Result<(Ledger, u64), String> {
    let state = app
        .workflows
        .read_state_snapshot(CONTROLLER, None)
        .map_err(|e| e.to_string())?;
    match state
        .state
        .iter()
        .find(|row| row.workflow == CONTROLLER && row.key == KEY)
    {
        Some(row) => serde_json::from_value(row.value.clone())
            .map(|value| (value, row.revision))
            .map_err(|e| e.to_string()),
        None => Ok((Ledger::default(), 0)),
    }
}

fn save(
    app: &WorkflowApplication,
    ledger: &Ledger,
    previous: u64,
    run_id: &str,
    call_key: &str,
    revision: Option<u64>,
) -> Result<(), String> {
    let value = serde_json::to_value(ledger).map_err(|e| e.to_string())?;
    app.workflows
        .set_state_for_revision(
            CONTROLLER,
            KEY,
            value,
            false,
            None,
            Some(previous),
            Some(run_id),
            &format!("{run_id}:{call_key}"),
            revision,
            false,
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[derive(Deserialize)]
struct PullHead {
    state: String,
    head: Sha,
}
#[derive(Deserialize)]
struct Sha {
    sha: String,
}
#[derive(Deserialize)]
struct CheckRuns {
    total_count: usize,
    check_runs: Vec<CheckRun>,
}
#[derive(Deserialize)]
struct CheckRun {
    conclusion: Option<String>,
    details_url: Option<String>,
    completed_at: Option<String>,
}
#[derive(Deserialize)]
struct RunHead {
    workflow_id: u64,
    head_sha: String,
}

fn lookup(key: String, stop: Stop) -> BoxFuture<'static, Lookup> {
    Box::pin(async move { (key, follow(&stop).await) })
}

async fn follow(stop: &Stop) -> Option<(Option<Green>, bool)> {
    if !valid_sha(&stop.head) {
        return None;
    }
    let green = match &stop.green {
        Some(green) => green.clone(),
        None => {
            let pr: PullHead = api(&format!("repos/{REPO}/pulls/{}", stop.pr), &[]).await?;
            // Closed/merged on the failed head, without a new PR head: no repair of
            // this head was observed. Do not equate disappearance with closure.
            if pr.state == "closed" && pr.head.sha == stop.head {
                return Some((None, false));
            }
            if !valid_sha(&pr.head.sha) {
                return None;
            }
            let checks: CheckRuns = api(
                &format!("repos/{REPO}/commits/{}/check-runs", pr.head.sha),
                &[
                    &format!("check_name={}", stop.job.name),
                    "per_page=100",
                    "filter=all",
                ],
            )
            .await?;
            let green = verified_green(checks, &pr.head.sha, stop)?;
            let run: RunHead =
                api(&format!("repos/{REPO}/actions/runs/{}", green.run), &[]).await?;
            if run.workflow_id != stop.job.workflow || run.head_sha != green.head {
                return None;
            }
            green
        }
    };
    if !valid_sha(&green.head) {
        return None;
    }
    if green.head == stop.head {
        return Some((Some(green), false));
    }
    let compare: Comparison = api(
        &format!(
            "repos/{REPO}/compare/{}...{}?per_page=100",
            stop.head, green.head
        ),
        &[],
    )
    .await?;
    let changed = product_change(&compare)?;
    Some((Some(green), changed))
}

fn verified_green(checks: CheckRuns, head: &str, stop: &Stop) -> Option<Green> {
    if checks.total_count != checks.check_runs.len() {
        return None;
    }
    let prefix = format!("https://github.com/{REPO}/actions/runs/");
    checks
        .check_runs
        .into_iter()
        .filter_map(|job| {
            if job.conclusion.as_deref() != Some("success") {
                return None;
            }
            let end = u64::try_from(
                chrono::DateTime::parse_from_rfc3339(&job.completed_at?)
                    .ok()?
                    .timestamp_millis(),
            )
            .ok()?;
            if end <= stop.job.end {
                return None;
            }
            let (run, job) = job
                .details_url?
                .strip_prefix(&prefix)?
                .split_once("/job/")
                .and_then(|(r, j)| Some((r.parse().ok()?, j.parse::<u64>().ok()?)))?;
            if job == stop.job.id {
                return None;
            }
            Some(Green {
                head: head.to_owned(),
                run,
                end,
            })
        })
        .min_by_key(|green| green.end)
}

async fn api<T: DeserializeOwned>(path: &str, fields: &[&str]) -> Option<T> {
    let mut command = tokio::process::Command::new("gh");
    command.args(["api", "--method", "GET", path]);
    for field in fields {
        command.args(["-f", field]);
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    tokio::time::timeout(Duration::from_secs(5), async {
        let (bytes, truncated) = crate::workflows::git::read_bounded(stdout, 2 * 1024 * 1024)
            .await
            .ok()?;
        let status = child.wait().await.ok()?;
        if truncated || !status.success() {
            return None;
        }
        serde_json::from_slice(&bytes).ok()
    })
    .await
    .ok()
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readback_requires_a_later_success_with_a_complete_job_id() {
        let stop = Stop {
            pr: 1,
            head: "a".repeat(40),
            job: Job {
                id: 8,
                run: 2,
                workflow: 4,
                name: "check".to_owned(),
                state: "FAILURE".to_owned(),
                start: 100,
                end: 1000,
            },
            seen: 1000,
            green: None,
            changed: None,
            last_lookup: 0,
        };
        for (total, state, date, href, expected) in [
            (1, "success", "1970-01-01T00:00:02Z", "/job/9", Some(3)),
            (2, "success", "1970-01-01T00:00:02Z", "/job/9", None),
            (1, "success", "1970-01-01T00:00:00Z", "/job/9", None),
            (1, "failure", "1970-01-01T00:00:02Z", "/job/9", None),
            (1, "success", "1970-01-01T00:00:02Z", "/job/8", None),
            (1, "success", "1970-01-01T00:00:02Z", "/attempts/2", None),
        ] {
            let jobs = CheckRuns {
                total_count: total,
                check_runs: vec![CheckRun {
                    conclusion: Some(state.to_owned()),
                    completed_at: Some(date.to_owned()),
                    details_url: Some(format!("https://github.com/{REPO}/actions/runs/3{href}")),
                }],
            };
            assert_eq!(
                verified_green(jobs, &stop.head, &stop).map(|g| g.run),
                expected
            );
        }
    }
}
