//! Pure discovery planning for the daily check. A partial response can still name
//! every peer and account for the partial result with a failed host row.

use serde_json::{json, Value};

pub(super) fn plan(args: &Value) -> Result<Value, String> {
    let fleet = &args["fleet"];
    let rows = fleet["host_status"]
        .as_array()
        .filter(|rows| !rows.is_empty())
        .ok_or("incomplete discovery")?;
    if !fleet["error"].is_null() || fleet["state"] == "running" {
        return Err("incomplete discovery".into());
    }
    let servers = args["servers"].as_array().ok_or("missing Linux hosts")?;
    let expected_offline = &args["expectedOffline"];
    let mut peers = Vec::new();
    let mut failures = Vec::new();
    let mut offline = Vec::new();
    let mut accounted = false;

    for row in rows {
        let host = &row["host_id"];
        let id = host
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or("incomplete discovery")?;
        let partial = row["state"] == "partial";
        let reason = row["error"].as_str().filter(|error| !error.is_empty());
        let failed = partial
            || row["state"] == "failed"
            || row["state"] == "running"
            || row["ok"] != true
            || reason.is_some();
        accounted |= failed;
        // Only a known connection failure is expected. Do not mask an ACL or index
        // problem on this peer, and include it in the search if it comes back.
        if expected_offline == host
            && row["state"] == "failed"
            && row["ok"] == false
            && reason.is_some_and(|error| error.contains("io_kind=ConnectionRefused;"))
        {
            offline.push(json!({"id": id, "reason": reason}));
            continue;
        }
        if !servers.contains(host) && !peers.contains(&id) {
            peers.push(id);
        }
        if failed {
            let why = reason.unwrap_or_else(|| {
                if partial {
                    "partial discovery"
                } else {
                    row["state"].as_str().unwrap_or("unknown discovery status")
                }
            });
            failures.push(json!({"id": id, "reason": why, "partial": partial}));
        }
    }
    for server in servers {
        if !rows.iter().any(|row| row["host_id"] == *server) {
            failures.push(
                json!({"id": server, "reason": "missing discovery status", "partial": false}),
            );
        }
    }
    Ok(json!({
        "peers": peers,
        "offline": offline,
        "failures": failures,
        "unaccounted": fleet["partial"] == true && !accounted,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_offline_host_does_not_abort_or_join_search() {
        let args = json!({"servers":["linux"], "expectedOffline":"mac-intel-node",
        "fleet":{"partial":true,"host_status":[
            {"host_id":"linux","ok":true,"state":"ok"},
            {"host_id":"mac-mini","ok":true,"state":"ok"},
            {"host_id":"mac-mini","ok":true,"state":"ok"},
            {"host_id":"mac-intel-node","ok":false,"state":"failed",
             "error":"send remote request: connect; io_kind=ConnectionRefused; errno=111"},
        ]}});
        let result = plan(&args).unwrap();
        assert_eq!(result["peers"], json!(["mac-mini"]));
        assert_eq!(result["offline"][0]["id"], "mac-intel-node");
        assert_eq!(result["failures"], json!([]));
        assert_eq!(result["unaccounted"], false);
    }

    #[test]
    fn other_failures_are_kept_and_offline_peer_is_searchable_again() {
        for (ok, state, error) in [
            (true, "ok", Value::Null),
            (false, "failed", json!("access denied")),
            (false, "partial", Value::Null),
        ] {
            let result = plan(
                &json!({"servers":["linux"], "expectedOffline":"mac-intel-node",
                "fleet":{"partial":!ok,"host_status":[
                    {"host_id":"mac-intel-node","ok":ok,"state":state,"error":error}
                ]}}),
            )
            .unwrap();
            assert_eq!(result["offline"], json!([]));
            assert_eq!(result["peers"], json!(["mac-intel-node"]));
            assert_eq!(result["unaccounted"], false);
            let mut expected = Vec::new();
            if !ok {
                expected.push(json!({"id":"mac-intel-node","reason":if state=="partial" {"partial discovery"} else {"access denied"},
                    "partial":state=="partial"}));
            }
            expected
                .push(json!({"id":"linux","reason":"missing discovery status","partial":false}));
            assert_eq!(result["failures"], json!(expected));
        }
    }

    #[test]
    fn unexplained_partial_is_a_fault_but_malformed_discovery_cannot_plan() {
        let good = json!({"host_id":"linux","ok":true,"state":"ok"});
        let args = |fleet| json!({"servers":["linux"],"fleet":fleet});
        assert_eq!(
            plan(&args(json!({"partial":true,"host_status":[good]}))).unwrap()["unaccounted"],
            true
        );
        for fleet in [
            json!({"state":"running","host_status":[good]}),
            json!({"error":"bad","host_status":[good]}),
            json!({"host_status":[]}),
            json!({"host_status":[{"ok":true}]}),
        ] {
            assert_eq!(plan(&args(fleet)), Err("incomplete discovery".into()));
        }
    }
}
