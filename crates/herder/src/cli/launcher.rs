//! One-shot handoff of a drained, isolated launcher profile. No discovery or timers.
use crate::application::launcher_registry::Registry;
use serde_json::{Value, json};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::{Duration, SystemTime};

fn decision(owner: Option<&str>, r: &Value) -> &'static str {
    if r["deliveryPending"] == true {
        "unknown"
    } else if r["nonRetryableAdmission"] == true || r.get("recoveryBlockedReason").is_some() {
        "stop"
    } else if r.get("acceptedAt").is_some() {
        "accepted"
    } else if matches!(owner, None | Some("ts")) {
        "ts"
    } else if owner != Some("rust")
        || r["state"] != "active"
        || r["attempts"] != 0
        || !matches!(
            r["recoveryCause"].as_str(),
            Some("process.disconnected" | "turn.failed")
        )
        || [
            "nextAttemptAt",
            "activeTurnId",
            "activeInputId",
            "quotaRecovery",
            "rebootRecovery",
            "admissionPhase",
        ]
        .iter()
        .any(|k| r.get(k).is_some())
    {
        "hold"
    } else {
        "send"
    }
}

fn accepted(mut row: Value, at: &str) -> Value {
    row.as_object_mut()
        .expect("validated session")
        .remove("deliveryPending");
    row["state"] = json!("active");
    row["attempts"] = json!(0);
    row["acceptedAt"] = json!(at);
    row["updatedAt"] = json!(at);
    row["admissionPhase"] = json!("accepted_pending");
    row
}

fn save(dir: &Path, file: &Value) -> std::io::Result<()> {
    let tmp = dir.join(".launcher-new");
    let mut out = File::options()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)?;
    serde_json::to_writer(&mut out, file)?;
    out.sync_all()?;
    fs::rename(tmp, dir.join("unfinished.json"))?;
    File::open(dir)?.sync_all()
}

fn now() -> String {
    chrono::DateTime::<chrono::Utc>::from(SystemTime::now())
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn run(
    dir: &Path,
    action: &str,
    port: Option<u16>,
    owner: Option<&str>,
) -> Result<Value, Box<dyn std::error::Error>> {
    let mut file: Value = serde_json::from_slice(&fs::read(dir.join("unfinished.json"))?)?;
    let imported = Registry::import(file.clone())?.into_file();
    if imported["sessions"] != file["sessions"] {
        return Err("normalize registry with TS before cutover".into());
    }
    let rows = file["sessions"].as_array().ok_or("missing sessions")?;
    let mut log = vec![];
    let mut seen = std::collections::HashSet::new();
    for r in rows {
        if !seen.insert((&r["harness"], &r["sessionId"])) {
            return Err("ambiguous session".into());
        }
        let plan = decision(owner, r);
        log.push(json!({"sessionId":r["sessionId"],"decision":plan}));
    }
    if log.iter().any(|r| r["decision"] == "unknown") && action != "shadow" {
        return Err("UNKNOWN: freeze both owners until reconciled".into());
    }
    if action == "rollback" && owner == Some("rust") {
        return Err("stop Rust and unset owner first".into());
    }
    if action == "run" && owner != Some("rust") {
        return Err("Rust launcher disabled".into());
    }
    if let Some(port) = port {
        for (i, event) in log.iter_mut().enumerate() {
            if event["decision"] != "send" {
                continue;
            }
            let r = &mut file["sessions"][i];
            let request = json!({"harness":r["harness"],"sessionId":r["sessionId"],"cwd":r["cwd"],"model":r["model"],"cause":r["recoveryCause"]});
            let timeout = Duration::from_secs(3);
            let mut socket =
                TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, port).into(), timeout)?;
            socket.set_read_timeout(Some(timeout))?;
            socket.set_write_timeout(Some(timeout))?;
            r["deliveryPending"] = json!(true);
            r["attempts"] = json!(1);
            r["state"] = json!("recovering");
            r["updatedAt"] = json!(now());
            save(dir, &file)?;
            writeln!(socket, "{request}")?;
            let mut reply = [0; 9];
            socket
                .read_exact(&mut reply)
                .map_err(|_| "UNKNOWN: missing receipt")?;
            if &reply != b"accepted\n" {
                return Err("UNKNOWN: invalid receipt".into());
            }
            let r = &mut file["sessions"][i];
            *r = accepted(r.take(), &now());
            save(dir, &file)?;
            event["receipt"] = json!("accepted");
        }
    }
    Ok(json!({"action":action,"sessions":log}))
}

pub fn execute(args: &[String]) -> Result<Value, String> {
    let (action, path, port) = match args {
        [a, path] if matches!(a.as_str(), "shadow" | "rollback") => (a, path, None),
        [a, path, p] if a == "run" => (a, path, Some(p.parse().map_err(|_| "invalid test port")?)),
        _ => return Err("herder launcher shadow|rollback DIR / run DIR TEST_PROVIDER_PORT".into()),
    };
    let owner = std::env::var_os("AGENT_HERDER_LAUNCHER_OWNER");
    let owner = owner
        .as_ref()
        .map(|s| s.to_str().ok_or("invalid owner"))
        .transpose()?;
    if !matches!(owner, None | Some("rust" | "ts")) {
        return Err("invalid owner".into());
    }
    let dir = Path::new(path);
    if !dir.join(".isolated-launcher").is_file() {
        return Err("isolated profile required".into());
    }
    if action == "shadow" {
        return run(dir, action, port, owner).map_err(|e| e.to_string());
    }
    let guard = File::open(dir).map_err(|e| e.to_string())?;
    guard.try_lock().map_err(|e| e.to_string())?;
    let lock = dir.join("unfinished.json.lock.lock");
    fs::create_dir(&lock).map_err(|e| format!("launcher lock: {e}"))?;
    let result = run(dir, action, port, owner).map_err(|e| e.to_string());
    fs::remove_dir(lock).map_err(|e| e.to_string())?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receipt_resets_retry_budget_but_blocks_another_dispatch() {
        let pending = json!({"deliveryPending":true,"attempts":1,"state":"recovering",
            "recoveryCause":"process.disconnected","recoveryTurnId":"turn"});
        let row = accepted(pending, "2026-12-13T10:00:00.000Z");
        assert_eq!(row["attempts"], 0);
        assert_eq!(row["state"], "active");
        assert_eq!(row["recoveryTurnId"], "turn");
        assert_eq!(decision(Some("rust"), &row), "accepted");
    }

    #[test]
    fn cutover_defaults_to_ts_and_never_replays_uncertain_work() {
        let row = json!({"state":"active","attempts":0,"recoveryCause":"process.disconnected"});
        for (owner, field, expected) in [
            (None, "", "ts"),
            (Some("ts"), "", "ts"),
            (Some("rust"), "", "send"),
            (Some("rust"), "nonRetryableAdmission", "stop"),
            (Some("rust"), "acceptedAt", "accepted"),
            (Some("rust"), "deliveryPending", "unknown"),
            (None, "deliveryPending", "unknown"),
        ] {
            let mut r = row.clone();
            if !field.is_empty() {
                r[field] = json!(true);
            }
            assert_eq!(decision(owner, &r), expected);
        }
    }
}
