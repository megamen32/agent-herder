//! One-shot handoff of a drained launcher profile. No discovery or timers.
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

fn registry_name(dir: &Path) -> Result<&'static str, std::io::Error> {
    if dir.join(".isolated-launcher").is_file() {
        return Ok("unfinished.json");
    }
    match (
        dir.join("unfinished.json").try_exists()?,
        dir.join("unfinished-sessions.json").try_exists()?,
    ) {
        (true, true) => Err(std::io::Error::other("ambiguous launcher registries")),
        (false, true) => Ok("unfinished-sessions.json"),
        _ => Ok("unfinished.json"),
    }
}

fn persist(dir: &Path, name: &str, file: &Value) -> std::io::Result<()> {
    let tmp = dir.join(".launcher-new");
    let mut out = File::options()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)?;
    serde_json::to_writer(&mut out, file)?;
    out.sync_all()?;
    fs::rename(tmp, dir.join(name))?;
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
    let registry = registry_name(dir)?;
    let mut file: Value = serde_json::from_slice(&fs::read(dir.join(registry))?)?;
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
            persist(dir, registry, &file)?;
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
            persist(dir, registry, &file)?;
            event["receipt"] = json!("accepted");
        }
    }
    Ok(json!({"action":action,"sessions":log}))
}

fn production_owner(
    flag: Option<&str>,
    owner: Option<&str>,
    action: &str,
) -> Result<&'static str, &'static str> {
    if flag != Some("rust") {
        return Err("isolated profile required or set AGENT_HERDER_PRODUCTION_OWNER=rust");
    }
    let desired = if action == "rollback" { "ts" } else { "rust" };
    if owner.is_some_and(|o| o != desired) {
        return Err("conflicting launcher owner");
    }
    Ok(desired)
}

fn next_generation(previous: Option<&Value>, owner: &str) -> Result<u64, &'static str> {
    let Some(j) = previous else { return Ok(1) };
    let generation = j["generation"]
        .as_u64()
        .filter(|n| *n > 0)
        .ok_or("invalid owner generation")?;
    match j["owner"].as_str() {
        Some(o @ ("rust" | "ts")) if o == owner => Ok(generation),
        Some("rust" | "ts") => generation
            .checked_add(1)
            .ok_or("owner generation exhausted"),
        _ => Err("invalid owner journal"),
    }
}

/// Held across the whole HTTP runtime. The CLI and the panel share the
/// generation, the cross-process lock and the persistent TS exclusion fence.
pub struct PanelLauncher {
    _guard: File,
    pub generation: u64,
    pub registry: std::path::PathBuf,
}

pub fn claim_panel(
    dir: &Path,
    configured: Option<&str>,
) -> Result<PanelLauncher, Box<dyn std::error::Error>> {
    let owner = production_owner(Some("rust"), configured, "run")?;
    if dir.join(".isolated-launcher").try_exists()? {
        return Err("cannot claim isolated launcher in panel".into());
    }
    let path = dir.join(registry_name(dir)?);
    let expected = std::env::var_os("AGENT_HERDER_UNFINISHED_SESSION_STORE")
        .filter(|p| !p.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| dir.join("unfinished-sessions.json"));
    if expected != path || !path.symlink_metadata()?.is_file() {
        return Err("launcher registry does not match configured TS store".into());
    }
    claim(dir, "run", owner)
}

fn claim(
    dir: &Path,
    action: &str,
    owner: &str,
) -> Result<PanelLauncher, Box<dyn std::error::Error>> {
    use std::os::unix::fs::MetadataExt;
    let guard = File::open(dir)?;
    if !dir.is_absolute() || guard.metadata()?.mode() & 0o077 != 0 {
        return Err("private absolute launcher directory required".into());
    }
    guard.try_lock()?;
    let name = ".launcher-owner.json";
    let previous = match fs::read(dir.join(name)) {
        Ok(bytes) => Some(serde_json::from_slice::<Value>(&bytes)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    let generation = next_generation(previous.as_ref(), owner)?;
    let registry = registry_name(dir)?;
    let lock = dir.join(format!("{registry}.lock.lock"));
    let fence = lock.join("rust-owner");
    // proper-lockfile can reclaim an empty lock after 30s. Keep it nonempty
    // between invocations, including after UNKNOWN, until explicit rollback.
    if let Some(prior) = previous.as_ref().filter(|p| p["owner"] == "rust") {
        if !lock.symlink_metadata()?.is_dir()
            || fs::read_to_string(&fence)? != prior["generation"].to_string()
        {
            return Err("launcher fence mismatch".into());
        }
        run(dir, action, None, Some(owner))?;
    } else {
        if action == "rollback" {
            return Err("no Rust owner to roll back".into());
        }
        fs::create_dir(&lock)?;
        // Validate while excluding TS, before committing to a durable handoff.
        if let Err(e) = run(dir, action, None, Some(owner)) {
            fs::remove_dir(&lock)?;
            return Err(e);
        }
        let mut f = File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&fence)?;
        write!(f, "{generation}")?;
        f.sync_all()?;
        File::open(&lock)?.sync_all()?;
        persist(dir, name, &json!({"owner":owner,"generation":generation}))?;
    }
    Ok(PanelLauncher {
        _guard: guard,
        generation,
        registry: dir.join(registry),
    })
}

fn production(
    dir: &Path,
    action: &str,
    port: Option<u16>,
    owner: &str,
) -> Result<Value, Box<dyn std::error::Error>> {
    let lease = claim(dir, action, owner)?;
    let generation = lease.generation;
    let mut result = run(dir, action, port, Some(owner))?;
    if action == "rollback" {
        let lock = lease.registry.with_extension("json.lock.lock");
        persist(
            dir,
            ".launcher-owner.json",
            &json!({"owner":owner,"generation":generation}),
        )?;
        fs::remove_file(lock.join("rust-owner"))?;
        fs::remove_dir(lock)?;
        lease._guard.sync_all()?;
    }
    result["generation"] = json!(generation);
    result["owner"] = json!(owner);
    Ok(result)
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
        let flag = std::env::var("AGENT_HERDER_PRODUCTION_OWNER").ok();
        let selected = production_owner(flag.as_deref(), owner, action)?;
        if action != "shadow" {
            return production(dir, action, port, selected).map_err(|e| e.to_string());
        }
        return run(dir, action, port, Some(selected)).map_err(|e| e.to_string());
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
    fn production_requires_explicit_owner_and_fences_old_generations() {
        assert!(production_owner(None, Some("rust"), "run").is_err());
        assert!(production_owner(Some("rust"), Some("ts"), "run").is_err());
        assert_eq!(production_owner(Some("rust"), None, "run"), Ok("rust"));
        assert_eq!(production_owner(Some("rust"), None, "rollback"), Ok("ts"));
        assert_eq!(
            next_generation(Some(&json!({"generation":4,"owner":"rust"})), "ts"),
            Ok(5)
        );
        assert!(next_generation(Some(&json!({})), "rust").is_err());
    }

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
