use super::*;
use crate::workflows::{PendingCall, WorkflowApplication};
use futures_util::{StreamExt, future::BoxFuture, stream};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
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
                        return Ok(json!(
                            load(app)?.0.report(crate::workflows::util::unix_ms())
                        ));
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

fn lookup(key: String, stop: Stop) -> BoxFuture<'static, Lookup> {
    Box::pin(async move { (key, follow(&stop).await) })
}

async fn follow(stop: &Stop) -> Option<(Option<Green>, bool)> {
    let mut request = advance(stop, FollowObservation::Start);
    loop {
        request = match request {
            FollowRequest::Done(result) => return result,
            FollowRequest::Pull { pr } => {
                let observation = api(&format!("repos/{REPO}/pulls/{pr}"), &[]).await;
                advance(stop, FollowObservation::Pull(observation))
            }
            FollowRequest::Checks { head, name } => {
                let result = api::<CheckRuns>(
                    &format!("repos/{REPO}/commits/{head}/check-runs"),
                    &[&format!("check_name={name}"), "per_page=100", "filter=all"],
                )
                .await;
                advance(stop, FollowObservation::Checks { head, result })
            }
            FollowRequest::Run { green } => {
                let result = api(&format!("repos/{REPO}/actions/runs/{}", green.run), &[]).await;
                advance(stop, FollowObservation::Run { green, result })
            }
            FollowRequest::Compare { green, base, head } => {
                let result = api::<Comparison>(
                    &format!("repos/{REPO}/compare/{base}...{head}?per_page=100"),
                    &[],
                )
                .await;
                advance(stop, FollowObservation::Comparison { green, result })
            }
        };
    }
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
