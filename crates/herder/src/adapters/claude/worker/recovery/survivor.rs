//! A FastAgent CLI can still own the turn lock after its supervisor dies.
use crate::process::{
    ProcessIdentity, ProcessObservation, observe_process, terminate_recorded_process,
};
use serde_json::Value;
use std::path::Path;

pub(super) fn cancel_if_orphaned(dir: &Path, row: &Value) {
    let Some((turn, supervisor, cli)) = running_processes(row) else {
        return;
    };
    if dir.join(format!("stop-{turn}")).exists()
        && observe_process(&supervisor) == ProcessObservation::Gone
        && let Err(error) = terminate_recorded_process(&cli)
    {
        eprintln!("could not stop orphaned FastAgent CLI: {error}");
    }
    // Leave status and the lock alone. Reconciliation observes the stopped
    // turn only after the actual lock owner releases it.
}

fn running_processes(row: &Value) -> Option<(&str, ProcessIdentity, ProcessIdentity)> {
    let turn = row["turn"].as_str()?;
    let last = &row["info"]["nativeLastTurn"];
    if row["info"]["status"] != "running" || last["status"] != "running" || last["turnId"] != turn {
        return None;
    }
    let supervisor: ProcessIdentity =
        serde_json::from_value(row["fastAgentSupervisor"].clone()).ok()?;
    let cli: ProcessIdentity = serde_json::from_value(row["process"].clone()).ok()?;
    (supervisor.node_ref == "local"
        && cli.node_ref == "local"
        && supervisor.boot_id == cli.boot_id
        && supervisor.pid != cli.pid)
        .then_some((turn, supervisor, cli))
}

#[test]
fn only_a_running_turn_with_both_local_identities_can_be_stopped() {
    use serde_json::json;

    let identity = |pid| json!({"pid":pid,"node_ref":"local","boot_id":"boot","start_ticks":42});
    let row = json!({
        "turn":"turn", "info":{"status":"running","nativeLastTurn":{"status":"running","turnId":"turn"}},
        "fastAgentSupervisor":identity(100), "process":identity(101)
    });
    let (turn, supervisor, cli) = running_processes(&row).unwrap();
    assert_eq!((turn, supervisor.pid, cli.pid), ("turn", 100, 101));
    for (path, value) in [
        ("/info/nativeLastTurn/turnId", json!("old-turn")),
        ("/info/nativeLastTurn/status", json!("completed")),
        ("/info/status", json!("idle")),
        ("/fastAgentSupervisor", Value::Null),
        ("/process", Value::Null),
        ("/process/pid", json!(100)),
        ("/process/node_ref", json!("remote")),
        ("/process/boot_id", json!("another-boot")),
    ] {
        let mut row = row.clone();
        *row.pointer_mut(path).unwrap() = value;
        assert!(running_processes(&row).is_none(), "{path}");
    }
}
