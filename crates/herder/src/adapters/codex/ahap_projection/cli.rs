use super::*;
use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use std::{env, fs, process::Stdio};
use tokio::{process::Command, sync::oneshot, task::JoinHandle};

const CLI: &[&str] = &[
    "init",
    "getSession",
    "listSessions",
    "getSessionMessages",
    "getCodexHistoryPage",
    "listModels",
    "changeModel",
    "sendMessage",
];

fn quota(raw: &Value, config: &Value, now: i64) -> bool {
    let (min, allow) = if config.is_null() {
        (20., false)
    } else {
        let p = &config["policy"];
        let Some(n) = p["minRemainingPercent"].as_f64() else {
            return false;
        };
        if config["version"] != 1
            || p.as_object().is_none_or(|o| o.len() != 3)
            || !(0. ..=100.).contains(&n)
            || !p["enabled"].is_boolean()
            || !matches!(p["onUnknown"].as_str(), Some("allow" | "block"))
        {
            return false;
        }
        if p["enabled"] == false {
            return true;
        }
        (n, p["onUnknown"] == "allow")
    };
    if raw["ordinaryUsageAllowed"] == false || raw["allowed"] == false || raw["limit_reached"] == true {
        return false;
    }
    let mut invalid = !raw["error"].is_null() || raw.get("ordinaryUsageAllowed").is_some_and(Value::is_null);
    let mut seen = false;
    let buckets: Vec<_> = match raw["rateLimitsByLimitId"].as_object() {
        Some(map) if !map.is_empty() => map.values().collect(),
        _ => vec![raw.get("rateLimits").or(raw.get("rate_limit")).unwrap_or(raw)],
    };
    for b in buckets {
        if b["allowed"] == false
            || b["limit_reached"] == true
            || !b["rateLimitReachedType"].is_null()
            || b["spendControlReached"] == true
        {
            return false;
        }
        invalid |= b.as_object().is_none_or(|o| o.is_empty());
        for key in ["primary", "secondary", "spendControlLimit"] {
            let spend = key == "spendControlLimit";
            let w = b.get(key).filter(|v| !v.is_null()).unwrap_or_else(|| {
                if spend {
                    &b["spendControl"]
                } else {
                    &b[format!("{key}_window")]
                }
            });
            let flat = &b[format!("{key}_used")];
            if w.is_null() && flat.is_null() {
                continue;
            }
            let left = if spend {
                w["remainingPercent"].as_f64()
            } else {
                w["usedPercent"]
                    .as_f64()
                    .or(w["used_percent"].as_f64())
                    .or(flat.as_f64())
                    .map(|n| 100. - n)
            };
            let Some(left) = left.filter(|n| (0. ..=100.).contains(n)) else {
                invalid = true;
                continue;
            };
            if left < min {
                return false;
            }
            seen = true;
            let reset = w["resetsAt"]
                .as_i64()
                .or(w["reset_at"].as_i64())
                .or(b[format!("{key}_reset_at")].as_i64());
            invalid |= reset.is_some_and(|t| t > 0 && t <= now);
        }
    }
    allow || (seen && !invalid)
}

fn fence(mut file: Value, id: &str, o: &Value, now: DateTime<Utc>) -> Reply {
    if file["version"] != 1
        || file["sessions"]
            .as_array()
            .ok_or(BAD)?
            .iter()
            .any(|r| r["harness"] == "codex" && r["id"] == id && r["active"] != false)
    {
        return Err(BAD);
    }
    if o["origin"] == "human" {
        return Ok(file);
    }
    let digest: String = Sha256::digest(o["message"].as_str().ok_or(BAD)?.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let entries = file
        .as_object_mut()
        .ok_or(BAD)?
        .entry("generatedInputs")
        .or_insert(json!([]))
        .as_array_mut()
        .ok_or(BAD)?;
    entries.retain(|e| {
        e["expiresAt"]
            .as_str()
            .and_then(|s| s.parse::<DateTime<Utc>>().ok())
            .is_some_and(|t| t > now)
            && !(e["harness"] == "codex" && e["id"] == id && e["digest"] == digest)
    });
    entries.push(json!({"harness":"codex","id":id,"digest":digest,"expiresAt":now+chrono::Duration::minutes(5)}));
    entries.drain(..entries.len().saturating_sub(128));
    Ok(file)
}

fn args<'a>(id: &'a str, row: &'a Value, o: &'a Value) -> Result<Vec<&'a str>, Fault> {
    let text = o["message"].as_str().ok_or(BAD)?;
    if id.is_empty()
        || id.starts_with('-')
        || !id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        || text.trim().is_empty()
        || text.len() > 100_000
        || text == "-"
        || text.contains('\0')
        || !row["meta"]["automationStop"].is_null()
        || row["status"] == "running"
        || !Path::new(row["cwd"].as_str().ok_or(BAD)?).is_absolute()
        || o.as_object()
            .ok_or(BAD)?
            .keys()
            .any(|k| !matches!(k.as_str(), "message" | "origin" | "queue" | "model" | "inputId"))
        || o.get("origin").is_some_and(|v| v != "human" && v != "automation")
    {
        return Err(BAD);
    }
    let mut a = vec!["exec", "resume"];
    if let Some(m) = o.get("model").or(row.get("model")) {
        a.extend([
            "--model",
            m.as_str()
                .filter(|s| !s.trim().is_empty() && !s.starts_with('-'))
                .ok_or(BAD)?,
        ]);
    }
    a.extend(["--", id, text]);
    Ok(a)
}

fn parse(index: &Value, data: &str, host: &str, running: bool) -> Result<(Value, Log), Fault> {
    let (header, body) = data.split_once('\n').unwrap_or((data, ""));
    let h: Value = serde_json::from_str(header).map_err(|_| BAD)?;
    let p = &h["payload"];
    if h["type"] != "session_meta" || p["id"] != index["id"] || p.get("session_id").is_some_and(|id| id != &p["id"]) {
        return Err(BAD);
    }
    let log = project(body)?;
    let model = body
        .lines()
        .rev()
        .filter_map(|s| serde_json::from_str::<Value>(s).ok())
        .find(|r| r["type"] == "turn_context" && r["payload"]["model"].is_string());
    let meta = json!({"id":p["id"],"cwd":p["cwd"],"name":index["thread_name"],"updatedAt":index["updated_at"],
        "model":model.as_ref().map_or(&p["model"],|r|&r["payload"]["model"]),"status":if running {"active"} else {"idle"}});
    let mut row = session(&meta, host, None)?;
    row["meta"] = json!({"source":"cli","automationStop":log.stop});
    Ok((row, log))
}

fn read(path: &Path, cap: u64) -> Result<String, Fault> {
    if !path.symlink_metadata().map_err(|_| BAD)?.is_file() {
        return Err(BAD);
    }
    let mut s = String::new();
    fs::File::open(path)
        .map_err(|_| BAD)?
        .take(cap + 1)
        .read_to_string(&mut s)
        .map_err(|_| BAD)?;
    (s.len() as u64 <= cap).then_some(s).ok_or(BAD)
}

fn store(path: &Path, data: &Value) -> Result<(), Fault> {
    let mut f = tempfile::NamedTempFile::new_in(path.parent().ok_or(BAD)?).map_err(|_| BAD)?;
    crate::json_file::to_writer(&mut f, data).map_err(|_| BAD)?;
    f.persist(path).map_err(|_| BAD)?;
    Ok(())
}

fn paths(dir: &Path, depth: u8, out: &mut Vec<PathBuf>) -> Result<(), Fault> {
    for entry in fs::read_dir(dir).map_err(|_| BAD)? {
        let e = entry.map_err(|_| BAD)?;
        let t = e.file_type().map_err(|_| BAD)?;
        if t.is_dir() && depth > 0 {
            paths(&e.path(), depth - 1, out)?;
        }
        if t.is_file() && e.path().extension().is_some_and(|s| s == "jsonl") {
            out.push(e.path());
        }
    }
    Ok(())
}

fn select<'a>(files: &'a [PathBuf], id: &str) -> Result<Option<&'a Path>, Fault> {
    let suffix = format!("-{id}.jsonl");
    let mut found = files.iter().filter(|p| {
        p.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("rollout-") && n.ends_with(&suffix))
    });
    let first = found.next();
    if found.next().is_some() {
        return Err(BAD);
    }
    Ok(first.map(PathBuf::as_path))
}

fn reject(reason: &str) -> Value {
    json!({"ok":false,"notSubmitted":true,"admitted":false,"nonRetryable":true,"error":reason})
}

struct Edge {
    instance: CodexInstance,
    host: String,
    stops: PathBuf,
    policy: PathBuf,
    jobs: HashMap<String, JoinHandle<bool>>,
}
impl Edge {
    // Account reads never receive the CLI session or its cursor.
    fn account(&self, models_only: bool) -> Reply {
        let mut r = CodexReader::open(self.instance.clone(), TIMEOUT).map_err(|_| BAD)?;
        if models_only {
            return models(&r.observed_models().map_err(|_| BAD)?, true);
        }
        r.connection
            .request("account/rateLimits/read", json!({}), TIMEOUT)
            .map_err(|_| BAD)
    }

    fn spawn(&self, id: &str, row: &Value, o: &Value) -> Result<tokio::process::Child, Fault> {
        let argv = args(id, row, o)?;
        let mut lock = self.stops.as_os_str().to_owned();
        // proper-lockfile locks the TS store's .lock target with a directory.
        lock.push(".lock.lock");
        fs::create_dir(&lock).map_err(|_| BAD)?;
        let result = (|| {
            let file = match self.stops.try_exists() {
                Ok(false) => json!({"version":1,"sessions":[]}),
                _ => serde_json::from_str(&read(&self.stops, 8 << 20)?).map_err(|_| BAD)?,
            };
            let next = fence(file, id, o, Utc::now())?;
            if o["origin"] != "human" {
                store(&self.stops, &next)?;
            }
            let mut command = Command::new(&self.instance.executable);
            crate::child_env::strip_owner_credentials(command.as_std_mut());
            command.args(argv)
                .current_dir(row["cwd"].as_str().ok_or(BAD)?)
                .env("CODEX_HOME", &self.instance.code_home)
                .kill_on_drop(true)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|_| BAD)
        })();
        let _ = fs::remove_dir(lock);
        result
    }

    fn send(&mut self, id: &str, row: &Value, o: &Value) -> Reply {
        if self.jobs.len() >= 4 || args(id, row, o).is_err() {
            return Ok(reject("Busy, stopped or unsupported CLI input"));
        }
        let policy = if self.policy.try_exists().map_err(|_| BAD)? {
            let v: Value = serde_json::from_str(&read(&self.policy, 16384)?).map_err(|_| BAD)?;
            if v.is_null() {
                return Err(BAD);
            }
            v
        } else {
            Value::Null
        };
        if !quota(
            &self.account(false).unwrap_or_default(),
            &policy,
            Utc::now().timestamp(),
        ) {
            return Ok(reject("Codex quota blocked or unknown"));
        }
        let Ok(child) = self.spawn(id, row, o) else {
            return Ok(reject("Manual stop, preflight or spawn failed"));
        };
        let job = tokio::spawn(async move {
            let (_keep, stop) = oneshot::channel();
            crate::adapters::qoder_port::runtime::run(child, stop, 300_000)
                .await
                .is_ok()
        });
        if o["queue"] == true {
            self.jobs.insert(id.into(), job);
            return Ok(json!({"ok":true,"pending":true}));
        }
        if tokio::runtime::Handle::current().block_on(job).unwrap_or(false) {
            Ok(json!({"ok":true}))
        } else {
            Ok(json!({"ok":false,"admissionUnknown":true,"nonRetryable":true,"error":"CLI outcome unknown"}))
        }
    }

    fn invoke(&mut self, c: &Call) -> Reply {
        self.jobs.retain(|_, j| !j.is_finished());
        let home = &self.instance.code_home;
        let p = &c.params;
        let id = p.id.as_deref().unwrap_or_default();
        let o = p.options.as_ref().unwrap_or(&Value::Null);
        let limit = p.limit.unwrap_or(12) as usize;
        let method = c.method();
        if method == "init" {
            return Ok(Value::Null);
        }
        if method == "listModels" {
            return self.account(true);
        }
        let mut files = vec![];
        paths(&home.join("sessions"), 3, &mut files)?;
        let mut seen = HashSet::new();
        let mut rows = vec![];
        for line in read(&home.join("session_index.jsonl"), 16 << 20)?
            .lines()
            .rev()
            .filter(|s| !s.is_empty())
        {
            let index: Value = serde_json::from_str(line).map_err(|_| BAD)?;
            let key = index["id"].as_str().ok_or(BAD)?;
            if (!id.is_empty() && key != id) || !seen.insert(key.to_owned()) {
                continue;
            }
            let Some(path) = select(&files, key)? else { continue };
            let (row, log) = parse(&index, &read(path, 64 << 20)?, &self.host, self.jobs.contains_key(key))?;
            match method {
                "listSessions" => {
                    if o["cwd"].is_null() || o["cwd"] == row["cwd"] {
                        rows.push(row)
                    }
                }
                "getSession" => return Ok(row),
                "getSessionMessages" => return Ok(tail(&log.messages, limit)),
                "getCodexHistoryPage" => {
                    return events(
                        &log.messages,
                        match source(p.cursor.as_deref())? {
                            Source::Rollout(n) => Some(n),
                            Source::Native(None) => None,
                            _ => return Err(INVALID),
                        },
                        limit,
                    );
                }
                "sendMessage" => return self.send(id, &row, o),
                "changeModel" => {
                    let path = home.join("config.json");
                    let mut cfg: Value = serde_json::from_str(&read(&path, 1 << 20)?).map_err(|_| BAD)?;
                    cfg.as_object_mut().ok_or(BAD)?.insert("model".into(), json!(p.model));
                    store(&path, &cfg)?;
                    return Ok(json!({"ok":true,"error":"Default model updated for new sessions only"}));
                }
                _ => return Err(BAD),
            }
        }
        rows.sort_by(|a, b| b["lastActivity"].as_str().cmp(&a["lastActivity"].as_str()));
        Ok(match method {
            "listSessions" => Value::Array(rows),
            "sendMessage" | "changeModel" => reject("No indexed CLI session"),
            _ => Value::Null,
        })
    }
}

pub fn serve() -> io::Result<()> {
    let path = |key| {
        env::var_os(key)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .ok_or(io::ErrorKind::InvalidInput)
    };
    let mut edge = Edge {
        instance: CodexInstance {
            instance_id: "codex-cli".into(),
            executable: path("CODEX_BIN")?,
            code_home: path("CODEX_HOME")?,
            cwd: env::current_dir()?,
            socket_path: None,
        },
        host: env::var("AHAP_HOST_ID").unwrap_or_else(|_| "local".into()),
        stops: path("AGENT_HERDER_HUMAN_STOP_STORE")?,
        policy: path("CODEX_QUOTA_POLICY")?,
        jobs: HashMap::new(),
    };
    let result = stdio::serve(
        &super::profile(CLI),
        io::stdin().lock(),
        io::stdout().lock(),
        |c| edge.invoke(c),
    );
    for job in edge.jobs.into_values() {
        let _ = tokio::runtime::Handle::current().block_on(job);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn indexed_history_and_resume_stay_local() {
        let files = [PathBuf::from("rollout-2026-abc.jsonl")];
        assert_eq!(select(&files, "abc").unwrap(), Some(files[0].as_path()));
        assert!(select(&files, "bc").unwrap().is_none());
        assert!(select(&[files[0].clone(), files[0].clone()], "abc").is_err());
        let index = json!({"id":"abc","thread_name":"demo","updated_at":"2026-10-01T10:00:00Z"});
        let data = r#"{"type":"session_meta","payload":{"id":"abc","cwd":"/work"}}
{"type":"turn_context","payload":{"model":"m"}}
{"type":"response_item","payload":{"type":"message","role":"user","content":[{"text":"hello"}]}}"#;
        assert!(parse(&json!({"id":"other"}), data, "host", false).is_err());
        let (row, log) = parse(&index, data, "host", false).unwrap();
        assert_eq!(log.messages[0]["text"], "hello");
        let o = json!({"message":"--last","queue":true});
        assert_eq!(
            args("abc", &row, &o).unwrap(),
            ["exec", "resume", "--model", "m", "--", "abc", "--last"]
        );
        for id in ["--last", "../abc", ""] {
            assert!(args(id, &row, &o).is_err());
        }
        assert!(args("abc", &row, &json!({"message":"x","steer":true})).is_err());
        assert!(args("abc", &parse(&index, data, "host", true).unwrap().0, &o).is_err());
        assert_eq!(reject("blocked")["notSubmitted"], true);
    }

    #[test]
    fn held_and_automated_inputs() {
        let now = DateTime::from_timestamp(42, 0).unwrap();
        let held = json!({"version":1,"sessions":[{"harness":"codex","id":"a","active":true}]});
        let mut o = json!({"message":"secret prompt","queue":true});
        assert!(fence(held.clone(), "a", &o, now).is_err());
        let next = fence(held.clone(), "b", &o, now).unwrap();
        assert!(!next.to_string().contains("secret prompt"));
        assert_eq!(next["generatedInputs"][0]["digest"].as_str().unwrap().len(), 64);
        assert_eq!(fence(next.clone(), "b", &o, now).unwrap(), next);
        o["origin"] = json!("human");
        assert_eq!(fence(held.clone(), "b", &o, now).unwrap(), held);
    }

    #[test]
    fn unknown_policy_never_overrides_low_or_denied() {
        let p = json!({"version":1,"policy":{"enabled":true,"minRemainingPercent":20,"onUnknown":"allow"}});
        assert!(quota(&json!({}), &p, 42));
        for raw in [
            json!({"allowed":false}),
            json!({"primary_used":95}),
            json!({"rateLimits":{"spendControlLimit":{"remainingPercent":2}}}),
        ] {
            assert!(!quota(&raw, &p, 42));
        }
        assert!(!quota(&json!({"primary_used":0}), &json!({}), 42));
    }
    #[test]
    fn quota_fences() {
        for (raw, allowed) in [
            (json!({}), false),
            (json!({"rateLimits":{"primary":{"usedPercent":80}}}), true),
            (json!({"rateLimits":{"primary":{"usedPercent":81}}}), false),
            (json!({"rateLimits":{"primary":{"usedPercent":0,"resetsAt":42}}}), false),
            (
                json!({"rateLimitsByLimitId":{"a":{"primary":{"usedPercent":1}},"b":{"secondary":{"usedPercent":90}}}}),
                false,
            ),
        ] {
            assert_eq!(quota(&raw, &Value::Null, 42), allowed);
        }
    }
}
