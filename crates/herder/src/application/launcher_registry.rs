//! Pure transitions on the latest locked v1 snapshot. The caller owns locking and replacement.
use super::launcher_identity::{hex, normalize, session_keys};
use chrono::{DateTime, SecondsFormat};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};

type Result<T> = std::result::Result<T, &'static str>;

// Retain opaque turn, quota and reboot receipts, including fields from newer writers.
#[derive(Debug, Clone, PartialEq)]
pub struct Registry(Value);

fn text<'a>(r: &'a Value, k: &str) -> &'a str {
    r[k].as_str().unwrap_or_default()
}

fn bounded(r: &mut Value, k: &'static str) -> Result<()> {
    let s = text(r, k);
    if s.trim().is_empty() || s.encode_utf16().count() > 1024 {
        return Err(k);
    }
    r[k] = json!(s.trim());
    Ok(())
}

fn millis(s: &str) -> Result<i64> {
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.timestamp_millis())
        .map_err(|_| "invalid timestamp")
}

fn date(r: &mut Value, k: &'static str) -> Result<()> {
    let d = DateTime::from_timestamp_millis(millis(text(r, k))?).ok_or(k)?;
    r[k] = json!(d.to_rfc3339_opts(SecondsFormat::Millis, true));
    Ok(())
}

fn native(r: &Value) -> bool {
    matches!(text(r, "harness"), "codex" | "zcode" | "opencode")
}

fn key(r: &Value) -> (&str, &str, &str) {
    (
        text(r, "harness"),
        text(r, "sessionId"),
        r["workspaceIdentity"]
            .as_str()
            .unwrap_or_else(|| text(r, "cwd")),
    )
}

fn identity(r: &mut Value) -> Result<String> {
    bounded(r, "sessionId")?;
    bounded(r, "cwd")?;
    r["cwd"] = json!(normalize(text(r, "cwd")));
    if r.get("workspaceIdentity").is_some() {
        bounded(r, "workspaceIdentity")?;
        r["workspaceIdentity"] = json!(normalize(text(r, "workspaceIdentity")));
    }
    let (h, id, w) = key(r);
    Ok(session_keys(h, id, w, None)
        .ok_or("invalid identity")?
        .cohort)
}

fn session(r: &mut Value) -> Result<()> {
    identity(r)?;
    if !matches!(text(r, "state"), "active" | "recovering" | "exhausted") || !r["attempts"].is_u64()
    {
        return Err("invalid turn");
    }
    if r.get("generationId").is_none() {
        r["generationId"] = json!("legacy");
    }
    for k in [
        "generationId",
        "activeTurnId",
        "activeInputId",
        "recoveryTurnId",
        "recoveryInputId",
        "model",
        "title",
        "threadSource",
    ] {
        if r.get(k).is_some() {
            bounded(r, k)?;
        }
    }
    for k in [
        "startedAt",
        "updatedAt",
        "acceptedAt",
        "progressObservedAt",
        "lastNativeProgressAt",
        "terminalObservedAt",
        "recoveryObservedAt",
        "activeTurnStartedAt",
        "nextAttemptAt",
        "notifiedAt",
    ] {
        if matches!(k, "startedAt" | "updatedAt") || r.get(k).is_some() {
            date(r, k)?;
        }
    }
    Ok(())
}

fn inventory(r: &mut Value) -> Result<()> {
    let cohort = identity(r)?;
    if (!native(r) && r["harness"] != "fast-agent")
        || !matches!(
            text(r, "status"),
            "running" | "idle" | "needs_input" | "stopped" | "error"
        )
    {
        return Err("invalid inventory");
    }
    bounded(r, "title")?;
    date(r, "lastActivity")?;
    date(r, "observedAt")?;
    let tail = r["transcriptTail"].as_str().ok_or("transcriptTail")?;
    if tail.encode_utf16().count() > 2_000_000 {
        return Err("transcriptTail");
    }
    r["transcriptTail"] = json!(tail.trim());
    for k in ["evidenceFingerprint", "progressFingerprint"] {
        if r.get(k).is_some() {
            bounded(r, k)?;
        }
    }
    if let Some(v) = r.get_mut("verdict") {
        if !matches!(
            text(v, "verdict"),
            "completed" | "unfinished" | "needs_human"
        ) || !(0.0..=1.0).contains(&v["confidence"].as_f64().unwrap_or(-1.0))
        {
            return Err("invalid verdict");
        }
        bounded(v, "reason")?;
        date(v, "judgedAt")?;
    }
    if let Some(f) = r.get_mut("assessmentFailure") {
        if !matches!(f["count"].as_u64(), Some(1..=1_000_000)) {
            return Err("invalid failure");
        }
        if !matches!(f["pipelineVersion"].as_u64(), Some(0..=1_000_000)) {
            f["pipelineVersion"] = json!(0);
        }
        if f.get("cohortId").is_none() {
            f["cohortId"] = json!(cohort);
        }
        for k in ["cohortId", "evidenceFingerprint", "lastError"] {
            bounded(f, k)?;
        }
        for k in ["failedAt", "nextAttemptAt", "notifiedAt"] {
            if k == "failedAt" || f.get(k).is_some() {
                date(f, k)?;
            }
        }
    }
    Ok(())
}

impl Registry {
    pub fn import(mut file: Value) -> Result<Self> {
        if file["version"] != 1 || !file["sessions"].is_array() {
            return Err("invalid registry");
        }
        for k in ["sessions", "sourceBindings", "inventory"] {
            if let Some(rows) = file.get_mut(k) {
                let parse = if k == "inventory" { inventory } else { session };
                rows.as_array_mut()
                    .ok_or(k)?
                    .iter_mut()
                    .try_for_each(parse)?;
            }
        }
        Ok(Self(file))
    }

    pub fn into_file(self) -> Value {
        self.0
    }

    pub fn latest(
        &self,
        harness: &str,
        id: &str,
        workspace: Option<&str>,
        recovery: bool,
    ) -> Option<&Value> {
        let workspace = workspace.map(normalize);
        self.0["sessions"]
            .as_array()?
            .iter()
            .rev()
            .filter(|r| {
                let (h, s, w) = key(r);
                h == harness
                    && s == id
                    && workspace.as_deref().is_none_or(|wanted| w == wanted)
                    && (!recovery || r["recoveryCause"].is_string())
            })
            .max_by_key(|r| text(r, "updatedAt"))
    }

    fn retain(&mut self, k: &str, keep: impl Fn(&Value) -> bool) -> usize {
        let Some(rows) = self.0.get_mut(k).and_then(Value::as_array_mut) else {
            return 0;
        };
        let n = rows.len();
        rows.retain(keep);
        n - rows.len()
    }

    pub fn prune(&mut self, cutoff_ms: i64) -> (usize, usize) {
        (
            self.retain("sessions", |r| native(r) || r["quotaRecovery"].is_object()),
            self.retain("inventory", |r| {
                native(r) && millis(text(r, "lastActivity")).is_ok_and(|ms| ms >= cutoff_ms)
            }),
        )
    }

    pub fn reconcile(&mut self, harnesses: &[&str], keys: &[&str]) -> usize {
        let keys: HashSet<_> = keys.iter().copied().collect();
        self.retain("inventory", |r| {
            let (h, id, w) = key(r);
            !matches!(h, "codex" | "zcode")
                || !harnesses.contains(&h)
                || keys.contains(format!("{h}:{id}:{w}").as_str())
        })
    }

    pub fn upsert(&mut self, mut batch: Vec<Value>) -> Result<()> {
        if batch.is_empty() {
            return Ok(());
        }
        batch.iter_mut().try_for_each(inventory)?;
        if self.0.get("inventory").is_none() {
            self.0["inventory"] = json!([]);
        }
        let rows = self.0["inventory"].as_array_mut().unwrap();
        let owned = |r: &Value| {
            let (h, id, w) = key(r);
            (h.to_owned(), id.to_owned(), w.to_owned())
        };
        let mut positions: HashMap<_, _> = rows
            .iter()
            .enumerate()
            .map(|(i, r)| (owned(r), i))
            .collect();
        for r in batch {
            let i = *positions.entry(owned(&r)).or_insert(rows.len());
            if i == rows.len() {
                rows.push(r);
            } else {
                rows[i] = r;
            }
        }
        rows.sort_by(|a, b| text(b, "lastActivity").cmp(text(a, "lastActivity")));
        Ok(())
    }

    pub fn settle(
        &mut self,
        expected: &Value,
        previous: Option<&Value>,
        mut done: Value,
        current: bool,
    ) -> Result<bool> {
        inventory(&mut done)?;
        if !current
            || expected["harness"] != "codex"
            || text(expected, "activeTurnId").is_empty()
            || key(expected) != key(&done)
            || done["verdict"]["verdict"] != "completed"
            || done["verdict"]["confidence"].as_f64() == Some(0.0)
        {
            return Ok(false);
        }
        let find = |r: &&Value| key(r) == key(expected);
        let sessions = self.0["sessions"].as_array().unwrap();
        if sessions.iter().find(find) != Some(expected)
            || self.0["inventory"]
                .as_array()
                .and_then(|rows| rows.iter().find(find))
                != previous
        {
            return Ok(false);
        }
        let i = sessions.iter().position(|r| r == expected).unwrap();
        self.upsert(vec![done])?;
        self.0["sessions"].as_array_mut().unwrap().remove(i);
        Ok(true)
    }
}

fn rank(r: &Value) -> u8 {
    match text(r, "state") {
        _ if r["nonRetryableAdmission"] == true => 5,
        _ if r["deliveryPending"] == true => 4,
        _ if r.get("acceptedAt").is_some() => 3,
        "exhausted" => 2,
        "recovering" => 1,
        _ => 0,
    }
}

fn merge(rows: &[&Value], target: &Value) -> Value {
    // Reverse iteration keeps the first source on ties, like stable JS sort.
    let mut out = rows
        .iter()
        .copied()
        .rev()
        .max_by_key(|r| (rank(r), text(r, "updatedAt")))
        .unwrap()
        .clone();
    let latest = rows
        .iter()
        .rev()
        .max_by_key(|r| text(r, "updatedAt"))
        .unwrap();
    for k in ["updatedAt", "generationId"] {
        out[k] = latest[k].clone();
    }
    for k in ["model", "title"] {
        if !text(target, k).is_empty() {
            out[k] = target[k].clone();
        }
    }
    out["startedAt"] = json!(rows.iter().map(|r| text(r, "startedAt")).min());
    out["attempts"] = json!(rows.iter().filter_map(|r| r["attempts"].as_u64()).max());
    let state = if rank(&out) == 5 {
        "active"
    } else if rows.iter().any(|r| r["state"] == "exhausted") {
        "exhausted"
    } else if rows.iter().any(|r| r["state"] == "recovering") {
        "recovering"
    } else {
        "active"
    };
    out["state"] = json!(state);
    if let Some(a) = rows
        .iter()
        .rev()
        .filter(|r| r.get("acceptedAt").is_some())
        .max_by_key(|r| text(r, "acceptedAt"))
    {
        for k in [
            "acceptedAt",
            "acceptedFingerprint",
            "progressObservedAt",
            "deliveryPending",
            "admissionPhase",
            "lastProgressFingerprint",
            "lastNativeProgressAt",
            "terminalReason",
            "terminalObservedAt",
            "terminalRetryCount",
            "terminalAssistantObserved",
        ] {
            if let Some(v) = a.get(k).filter(|v| !v.is_null() && **v != false) {
                out[k] = v.clone();
            }
        }
    }
    out
}

fn current_evidence(r: &Value) -> bool {
    r["evidenceVersion"] == 3
        && r["evidenceFingerprint"]
            == hex(&Sha256::digest(format!("3\0{}", text(r, "transcriptTail"))))
}

impl Registry {
    /// Only an explicit canonical observation may collapse aliases across workspaces.
    pub fn migrate(&mut self, mut target: Value, now: &str) -> Result<(usize, usize)> {
        identity(&mut target)?;
        for k in ["model", "title"] {
            if target.get(k).is_some() {
                bounded(&mut target, k)?;
            }
        }
        if target.get("workspaceIdentity").is_none() {
            target["workspaceIdentity"] = target["cwd"].clone();
        }
        let matches =
            |r: &Value| r["harness"] == target["harness"] && r["sessionId"] == target["sessionId"];
        let mut counts = [0; 2];
        for (i, k) in ["inventory", "sessions"].into_iter().enumerate() {
            let Some(rows) = self.0.get_mut(k).and_then(Value::as_array_mut) else {
                continue;
            };
            let group: Vec<_> = rows.iter().filter(|r| matches(r)).collect();
            if group.is_empty()
                || (group.len() == 1
                    && group[0]["workspaceIdentity"] == target["workspaceIdentity"]
                    && group[0]["cwd"] == target["cwd"])
            {
                continue;
            }
            counts[i] = group.len();
            let mut out = if k == "inventory" {
                let winner = group
                    .into_iter()
                    .rev()
                    .max_by_key(|r| (current_evidence(r), text(r, "observedAt")))
                    .unwrap();
                let mut row = winner.clone();
                for field in ["title", "status", "lastActivity", "progressFingerprint"] {
                    row[field] = target[field].clone();
                }
                row["transcriptTail"] = json!("");
                row["observedAt"] = json!(now);
                for field in ["evidenceVersion", "evidenceFingerprint", "verdict"] {
                    row.as_object_mut().unwrap().remove(field);
                }
                inventory(&mut row)?;
                row
            } else {
                merge(&group, &target)
            };
            for field in ["cwd", "workspaceIdentity"] {
                out[field] = target[field].clone();
            }
            rows.retain(|r| !matches(r));
            rows.push(out);
            if k == "inventory" {
                rows.sort_by(|a, b| text(b, "lastActivity").cmp(text(a, "lastActivity")));
            }
        }
        Ok((counts[1], counts[0]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const A: &str = "2026-01-01T00:00:00.000Z";
    const B: &str = "2026-01-02T00:00:00.000Z";

    fn turn() -> Value {
        json!({"sessionId":"same","harness":"codex","cwd":"/a","state":"active",
            "startedAt":A,"updatedAt":A,"attempts":0,"activeTurnId":"original","activeInputId":"i1"})
    }

    fn item(harness: &str, cwd: &str) -> Value {
        json!({"sessionId":"same","harness":harness,"cwd":cwd,"title":"Task","status":"idle",
            "lastActivity":B,"observedAt":A,"transcriptTail":"old"})
    }

    fn load(turns: Vec<Value>, items: Vec<Value>) -> Registry {
        Registry::import(json!({"version":1,"sessions":turns,"inventory":items})).unwrap()
    }

    #[test]
    fn restart_keeps_adopted_and_failed_native_identity_and_disconnect_admission() {
        let mut row = turn();
        row["harness"] = json!("zcode");
        let first = load(vec![row], vec![]);
        assert!(first.latest("zcode", "same", Some("/b"), false).is_none());
        let active = first.latest("zcode", "same", Some("/a"), false).unwrap();
        let mut row = active.clone();
        assert_eq!(row["generationId"], "legacy");
        assert_eq!(row["activeTurnId"], "original");
        for cause in ["turn.failed", "process.disconnected"] {
            row["recoveryCause"] = json!(cause);
            row["recoveryTurnId"] = row["activeTurnId"].clone();
            row["recoveryInputId"] = row["activeInputId"].clone();
            row["acceptedAt"] = json!(B);
            let file = json!({"version":1,"sessions":[row],"sourceBindings":[row]});
            let restarted = Registry::import(file.clone()).unwrap();
            let failed = restarted.latest("zcode", "same", None, true).unwrap();
            assert_eq!(failed["recoveryInputId"], "i1");
            assert_eq!(restarted.into_file(), file);
        }
    }

    #[test]
    fn batch_and_snapshot_are_workspace_and_provider_scoped() {
        let a = item("zcode", "/a");
        let mut refreshed = a.clone();
        refreshed["title"] = json!("refreshed");
        let mut r = load(vec![], vec![item("codex", "/b")]);
        r.upsert(vec![a, item("zcode", "/b"), refreshed]).unwrap();
        assert_eq!(r.reconcile(&["zcode"], &["zcode:same:/a"]), 1);
        assert_eq!(r.0["inventory"][1]["title"], "refreshed");
        assert_eq!(r.0["inventory"][0]["harness"], "codex");
    }

    #[test]
    fn prune_includes_cutoff_and_opencode() {
        let mut old = item("codex", "/old");
        old["lastActivity"] = json!(A);
        let mut other = turn();
        other["harness"] = json!("claude");
        let mut r = load(
            vec![turn(), other],
            vec![old, item("fast-agent", "/f"), item("opencode", "/a")],
        );
        assert_eq!(r.prune(millis(B).unwrap()), (1, 2));
        assert_eq!(r.0["inventory"][0]["harness"], "opencode");
    }

    #[test]
    fn explicit_migration_combines_safety_and_recency_but_invalidates_ghost_evidence() {
        let mut blocked = turn();
        blocked["nonRetryableAdmission"] = json!(true);
        let mut latest = turn();
        latest["cwd"] = json!("/b");
        latest["updatedAt"] = json!(B);
        latest["generationId"] = json!("g2");
        latest["attempts"] = json!(3);
        latest["state"] = json!("exhausted");
        latest["acceptedAt"] = json!(B);
        let mut ghost = item("codex", "/a");
        ghost["verdict"] =
            json!({"verdict":"completed","confidence":1,"judgedAt":B,"reason":"old"});
        let mut r = load(vec![blocked, latest], vec![ghost, item("zcode", "/a")]);
        let mut target = item("codex", "/new/../canonical");
        target["workspaceIdentity"] = json!("/w");
        target["progressFingerprint"] = json!("3|hello|tool-idle");
        assert_eq!(r.migrate(target.clone(), B).unwrap(), (2, 1));
        assert_eq!(r.migrate(target, B).unwrap(), (0, 0));
        let row = &r.0["sessions"][0];
        assert_eq!(row["state"], "active");
        assert_eq!(row["generationId"], "g2");
        assert_eq!(row["attempts"], 3);
        assert_eq!(row["acceptedAt"], B);
        assert_eq!(row["cwd"], "/canonical");
        let rewritten = &r.0["inventory"][1];
        assert!(rewritten.get("verdict").is_none());
        assert_eq!(rewritten["transcriptTail"], "");
        assert_eq!(rewritten["observedAt"], B);
    }

    #[test]
    fn invalid_import_or_partial_batch_fails_closed() {
        for file in [
            json!({"version":2,"sessions":[]}),
            json!({"version":1,"sessions":[{}]}),
            json!({"version":1,"sessions":[],"inventory":null}),
        ] {
            assert!(Registry::import(file).is_err());
        }
        let mut r = load(vec![], vec![]);
        assert!(r.upsert(vec![item("codex", "/a"), json!({})]).is_err());
        assert_eq!(r.0["inventory"], json!([]));
    }

    #[test]
    fn stale_completion_cannot_replace_a_new_turn_or_inventory() {
        let start = load(vec![turn()], vec![]);
        let expected = &start.0["sessions"][0];
        let mut done = item("codex", "/a");
        done["verdict"] = json!({"verdict":"completed","confidence":1,"judgedAt":B,"reason":"ok"});
        let mut newer = turn();
        newer["activeTurnId"] = json!("new");
        for mut r in [
            load(vec![newer], vec![]),
            load(vec![turn()], vec![item("codex", "/a")]),
        ] {
            let before = r.clone();
            assert!(!r.settle(expected, None, done.clone(), true).unwrap());
            assert_eq!(r, before);
        }
        let mut r = start.clone();
        assert!(!r.settle(expected, None, done.clone(), false).unwrap());
        assert!(r.settle(expected, None, done, true).unwrap());
        assert_eq!(r.0["sessions"], json!([]));
    }
}
