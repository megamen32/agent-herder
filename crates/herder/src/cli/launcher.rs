//! One-shot handoff of a drained launcher profile. No discovery or timers.
use crate::application::launcher_registry::Registry;
use serde_json::{Value, json};
use std::fs;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::{
    fs::File,
    io::{Read, Write},
    net::{Ipv4Addr, TcpStream},
    os::unix::fs::OpenOptionsExt,
    time::{Duration, SystemTime},
};
use std::path::Path;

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

/// An UNKNOWN delivery must stop anything that could resend it (a send run
/// with a provider, or a rollback to the TS owner). Claiming the panel for
/// Rust without a send is safe: `decision` never sends UNKNOWN rows.
fn freeze_on_unknown(action: &str, port: Option<u16>) -> bool {
    match action {
        "shadow" => false,
        "rollback" => true,
        _ => port.is_some(),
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

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn persist(dir: &Path, name: &str, file: &Value) -> std::io::Result<()> {
    let tmp = dir.join(".launcher-new");
    let mut out = File::options()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)?;
    crate::json_file::to_writer(&mut out, file)?;
    out.sync_all()?;
    fs::rename(tmp, dir.join(name))?;
    File::open(dir)?.sync_all()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn now() -> String {
    chrono::DateTime::<chrono::Utc>::from(SystemTime::now())
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

// Registry::import has already checked the keys and canonical UTC timestamps.
fn normalize_sessions(rows: Vec<Value>) -> Result<Vec<Value>, &'static str> {
    let mut positions = std::collections::HashMap::new();
    let mut groups: Vec<Vec<Value>> = Vec::new();
    for row in rows {
        let key = (row["harness"].clone(), row["sessionId"].clone());
        let index = positions.entry(key).or_insert_with(|| {
            groups.push(Vec::new());
            groups.len() - 1
        });
        groups[*index].push(row);
    }
    groups
        .into_iter()
        .map(|mut group| {
            group.sort_by(|a, b| a["updatedAt"].as_str().cmp(&b["updatedAt"].as_str()));
            let mut latest = group.pop().unwrap();
            for older in group.into_iter().rev() {
                if older == latest {
                    continue;
                }
                // A stale active workspace can only be superseded by a confirmed,
                // non-sending admission, never by another candidate for dispatch.
                let alias = older["cwd"] != latest["cwd"]
                    || older["workspaceIdentity"] != latest["workspaceIdentity"];
                if older["deliveryPending"] == true
                    || latest["deliveryPending"] == true
                    || (alias
                        && !(older["state"] == "active"
                            && older["attempts"] == 0
                            && older["activeInputId"].is_string()
                            && older.get("acceptedAt").is_none()
                            && latest["acceptedAt"].as_str() > older["updatedAt"].as_str()
                            && latest["admissionPhase"] == "accepted_pending"))
                {
                    return Err("ambiguous session");
                }
                let newer = older["updatedAt"] != latest["updatedAt"];
                let fields = latest.as_object_mut().ok_or("ambiguous session")?;
                for (key, value) in older.as_object().ok_or("ambiguous session")? {
                    match fields.get(key) {
                        None => {
                            fields.insert(key.clone(), value.clone());
                        }
                        Some(current) if current == value => (),
                        Some(_)
                            if newer
                                && matches!(
                                    key.as_str(),
                                    "updatedAt"
                                        | "startedAt"
                                        | "generationId"
                                        | "title"
                                        | "model"
                                        | "cwd"
                                        | "workspaceIdentity"
                                ) =>
                        {
                            ()
                        }
                        _ => return Err("ambiguous session"),
                    }
                }
            }
            Ok(latest)
        })
        .collect()
}

fn run(
    dir: &Path,
    action: &str,
    port: Option<u16>,
    owner: Option<&str>,
) -> Result<Value, Box<dyn std::error::Error>> {
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    if action != "shadow" || port.is_some() {
        return Err("launcher ownership and delivery require a verified native owner fence".into());
    }
    let registry = registry_name(dir)?;
    let mut file: Value = serde_json::from_slice(&fs::read(dir.join(registry))?)?;
    let imported = Registry::import(file.clone())?.into_file();
    if action != "shadow" && !crate::adapters::legacy_launcher::accepts_inventory(&file) {
        return Err("TS launcher cannot read this inventory; preserve the current owner and reconcile first".into());
    }
    if imported["sessions"] != file["sessions"] {
        return Err("normalize registry with TS before cutover".into());
    }
    let sessions = file["sessions"].as_array_mut().ok_or("missing sessions")?;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let original_len = sessions.len();
    *sessions = normalize_sessions(std::mem::take(sessions))?;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let changed = sessions.len() != original_len;
    let mut log = vec![];
    for r in sessions.iter() {
        let plan = decision(owner, r);
        log.push(json!({"sessionId":r["sessionId"],"decision":plan}));
    }
    let unknown = log.iter().filter(|r| r["decision"] == "unknown").count();
    if unknown > 0 && freeze_on_unknown(action, port) {
        return Err("UNKNOWN: freeze both owners until reconciled".into());
    }
    if unknown > 0 && action != "shadow" {
        // Fail open: the Rust owner never resends an UNKNOWN delivery, so claiming
        // the panel is safe; those sessions wait for reconciliation instead of
        // blocking the whole owner.
        eprintln!("launcher: {unknown} session(s) with UNKNOWN delivery are held for reconciliation, not resent");
    }
    if action == "rollback" && owner == Some("rust") {
        return Err("stop Rust and unset owner first".into());
    }
    if action == "run" && owner != Some("rust") {
        return Err("Rust launcher disabled".into());
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        // Panel workers reopen the registry by path after the exclusive claim.
        if changed && action == "run" {
            persist(dir, registry, &file)?;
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
    }
    Ok(json!({"action":action,"sessions":log}))
}

fn production_owner(
    flag: Option<&str>,
    owner: Option<&str>,
    action: &str,
) -> Result<&'static str, &'static str> {
    // Rust owns the launcher by default; only an explicit other value refuses.
    if flag.is_some_and(|f| f != "rust") {
        return Err("AGENT_HERDER_PRODUCTION_OWNER must be rust or unset");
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
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub struct PanelLauncher {
    _guard: File,
    acquisition: Option<String>,
    pub generation: u64,
    pub registry: std::path::PathBuf,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl PanelLauncher {
    pub(crate) fn acquisition_for(&self, dir: &Path) -> std::io::Result<&str> {
        use std::os::unix::fs::MetadataExt;
        let held = self._guard.metadata()?;
        let target = dir.metadata()?;
        if (held.dev(), held.ino()) != (target.dev(), target.ino()) {
            return Err(std::io::Error::other("wrong launcher directory"));
        }
        self.acquisition.as_deref().ok_or_else(|| std::io::Error::other("panel launcher required"))
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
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
    let acquisition = crate::process::remote::random_id()?;
    let mut panel = claim(dir, "run", owner)?;
    panel.acquisition = Some(acquisition);
    Ok(panel)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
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
    // An inherited descriptor can briefly retain the lock after its owner drops it.
    // The existing bounded helper still refuses a holder that keeps the lock.
    crate::application::lock_blip::try_lock(&guard)?;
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
        acquisition: None,
        generation,
        registry: dir.join(registry),
    })
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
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

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub enum PanelLauncher {}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn claim_panel(_: &Path, _: Option<&str>) -> Result<PanelLauncher, Box<dyn std::error::Error>> {
    Err("launcher ownership requires a verified native owner fence".into())
}

pub fn execute(args: &[String]) -> Result<Value, String> {
    let (action, path, port) = match args {
        [a, path] if matches!(a.as_str(), "shadow" | "rollback") => (a, path, None),
        [a, path, p] if a == "run" => (a, path, Some(p.parse().map_err(|_| "invalid test port")?)),
        _ => return Err("herder launcher shadow|rollback DIR / run DIR TEST_PROVIDER_PORT".into()),
    };
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    if action != "shadow" {
        return Err("launcher ownership and delivery require a verified native owner fence".into());
    }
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
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if action != "shadow" {
            return production(dir, action, port, selected).map_err(|e| e.to_string());
        }
        return run(dir, action, port, Some(selected)).map_err(|e| e.to_string());
    }
    if action == "shadow" {
        return run(dir, action, port, owner).map_err(|e| e.to_string());
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let guard = File::open(dir).map_err(|e| e.to_string())?;
        guard.try_lock().map_err(|e| e.to_string())?;
        let lock = dir.join("unfinished.json.lock.lock");
        fs::create_dir(&lock).map_err(|e| format!("launcher lock: {e}"))?;
        let result = run(dir, action, port, owner).map_err(|e| e.to_string());
        fs::remove_dir(lock).map_err(|e| e.to_string())?;
        result
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    Err("launcher ownership and delivery require a verified native owner fence".into())
}

#[cfg(test)]
mod dedup_tests {
    use super::*;

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn rollback_preserves_registry_when_ts_cannot_read_inventory() {
        let dir = tempfile::tempdir().unwrap();
        let file = json!({"version":1,"sessions":[],"inventory":[{
            "harness":"claude","sessionId":"s","cwd":"/a","title":"Task","status":"idle",
            "lastActivity":"2026-01-02T00:00:00Z","observedAt":"2026-01-02T00:00:00Z","transcriptTail":""
        }]});
        let path = dir.path().join("unfinished.json");
        fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
        for action in ["run", "rollback"] {
            assert!(run(dir.path(), action, None, Some("ts")).unwrap_err().to_string().contains("TS launcher cannot read this inventory"));
        }
        assert_eq!(serde_json::from_slice::<Value>(&fs::read(path).unwrap()).unwrap(), file);
    }

    #[test]
    fn historical_workspace_aliases_keep_receipts_and_stop() {
        for (h, cwd, workspace, expected) in [
            ("opencode", "/repo/sub", "/repo/sub", "accepted"),
            ("opencode", "/tree", "/tree", "accepted"),
            ("zcode", "/repo", "remote:server:x:/repo", "stop"),
        ] {
            let mut old = json!({"harness":h,"sessionId":"s","cwd":"/repo","workspaceIdentity":"/repo",
                "updatedAt":"2026-11-04T16:50:10.310Z","generationId":"old","state":"active",
                "attempts":0,"activeInputId":"input","title":"old"});
            if h == "zcode" {
                old["activeTurnId"] = json!("turn");
            }
            let mut new = json!({"harness":h,"sessionId":"s","cwd":cwd,"workspaceIdentity":workspace,
                "updatedAt":"2026-11-04T17:10:01.999Z","generationId":"new","state":"active",
                "attempts":0,"acceptedAt":"2026-11-04T17:10:01.999Z","admissionPhase":"accepted_pending","title":"new"});
            if h == "zcode" {
                new["nonRetryableAdmission"] = json!(true);
            }
            for rows in [
                vec![old.clone(), new.clone()],
                vec![new.clone(), old.clone()],
            ] {
                let merged = normalize_sessions(rows).unwrap();
                assert_eq!(merged.len(), 1);
                assert_eq!(merged[0]["title"], "new");
                assert_eq!(merged[0]["workspaceIdentity"], workspace);
                assert_eq!(merged[0]["activeInputId"], "input");
                assert_eq!(decision(Some("rust"), &merged[0]), expected);
            }
        }
    }

    #[test]
    fn duplicates_are_scoped_and_conflicts_fail_closed() {
        let a = json!({"harness":"opencode","sessionId":"s","updatedAt":"a","activeInputId":"one",
            "cwd":"/repo","state":"active","title":"first"});
        let mut b = a.clone();
        b["harness"] = json!("zcode");
        assert_eq!(
            normalize_sessions(vec![a.clone(), b.clone(), a.clone()]).unwrap(),
            vec![a.clone(), b]
        );
        let mut newer = a.clone();
        newer["updatedAt"] = json!("b");
        newer.as_object_mut().unwrap().remove("title");
        assert_eq!(
            normalize_sessions(vec![a.clone(), newer]).unwrap()[0]["title"],
            "first"
        );
        for (key, value) in [
            ("activeInputId", json!("two")),
            ("deliveryPending", json!(true)),
            ("cwd", json!("/other")),
            ("state", json!("exhausted")),
            ("title", json!("tie")),
        ] {
            let mut other = a.clone();
            if key != "title" {
                other["updatedAt"] = json!("b");
            }
            other[key] = value;
            assert_eq!(
                normalize_sessions(vec![a.clone(), other]),
                Err("ambiguous session")
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_deliveries_freeze_only_what_could_resend_them() {
        assert!(!freeze_on_unknown("shadow", None));
        assert!(!freeze_on_unknown("run", None));
        assert!(freeze_on_unknown("run", Some(1)));
        assert!(freeze_on_unknown("rollback", None));
    }

    #[test]
    fn production_defaults_to_rust_and_fences_old_generations() {
        assert_eq!(production_owner(None, None, "run"), Ok("rust"));
        assert!(production_owner(Some("ts"), None, "run").is_err());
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

#[cfg(test)]
mod portable_shadow_tests {
    use super::*;

    #[test]
    fn shadow_reports_real_registry_without_claiming_or_writing() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("unfinished.json");
        let raw = br#"{"version":1,"sessions":[]}"#;
        fs::write(&path, raw).unwrap();
        let result = run(temp.path(), "shadow", None, Some("rust")).unwrap();
        assert_eq!(result, json!({"action":"shadow","sessions":[]}));
        assert_eq!(fs::read(&path).unwrap(), raw);
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    #[test]
    fn unsupported_owner_fence_denies_before_registry_or_provider_io() {
        let temp = tempfile::tempdir().unwrap();
        for action in ["run", "rollback"] {
            assert!(run(temp.path(), action, Some(1), Some("rust")).is_err());
        }
        assert!(claim_panel(temp.path(), None).is_err());
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 0);
    }
}
