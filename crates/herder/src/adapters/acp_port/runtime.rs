use super::*;
use crate::{
    adapters::ahap_dispatch::{
        Call, Fault, Profile,
        connection::{Connection, Delivery, Input, Observation, Step},
        stdio,
    },
    application::human_request::{Kind, Question, Scope, Store},
};
use std::{
    env,
    io::{self, BufReader},
    process::{Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

const FAILED: Fault = Fault { code: -32000, message: "ACP operation unavailable", data: None };
struct Job {
    rpc: Value,
    call: Call,
    key: String,
    queued: bool,
    cancelled: bool,
    tried: bool,
    rows: Vec<Value>,
    bytes: usize,
    deadline: Instant,
}
struct Ask {
    frame: Value,
    id: String,
    scope: Scope,
    store: Store,
}
impl Drop for Ask {
    fn drop(&mut self) {
        let _ = self.store.timeout_wait(&self.scope, &self.id, &self.id);
    }
}
impl Ask {
    fn open(frame: Value, key: &str, seq: u64) -> Option<Self> {
        let scopes: std::collections::HashMap<String, Scope> =
            serde_json::from_str(&env::var("ACP_HUMAN_SCOPES").ok()?).ok()?;
        let scope = scopes.get(key)?.clone();
        if scope.native_session_id != key {
            return None;
        }
        let store = Store::open(std::path::Path::new(&env::var_os("ACP_HUMAN_DB")?)).ok()?;
        let title = frame["params"]["toolCall"]["title"].as_str()?;
        let question =
            Question { kind: Kind::User, question: format!("Allow once in {key}: {title}?"), incident_ref: None, choices: Default::default() };
        let token = format!("acp:{}:{seq}:{}", std::process::id(), chrono::Utc::now().timestamp_micros());
        let id = store.create(&scope, &token, &question).ok()?.request_id;
        store.bind_wait(&scope, &id, &id).ok()?;
        Some(Self { frame, id, scope, store })
    }
}

pub fn serve() -> io::Result<()> {
    let mut args = env::args().skip(1);
    let mut arg = || args.next().filter(|s| !s.trim().is_empty()).ok_or(io::ErrorKind::InvalidInput);
    let harness = arg()?;
    let name = arg()?;
    if name.contains(':') {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let prefix = format!("acp:{name}:");
    let cwd = env::current_dir()?.to_string_lossy().into_owned();
    let host = env::var("HOST_ID").unwrap_or_else(|_| "local".into());
    let mut child = Command::new(arg()?)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .env_remove("ACP_HUMAN_SCOPES")
        .env_remove("ACP_HUMAN_DB")
        .spawn()?;
    let mut pipe = child.stdin.take().unwrap();
    let reader = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::sync_channel(8);
    let provider = tx.clone();
    std::thread::spawn(move || {
        for line in stdio::frames(BufReader::new(reader)).map_while(Result::ok) {
            if provider.send((true, Some(line))).is_err() {
                return;
            }
        }
        let _ = provider.send((true, None));
    });
    let result = (|| -> io::Result<()> {
        let invalid = io::ErrorKind::InvalidData;
        stdio::write_frame(
            &mut pipe,
            json!({"jsonrpc":"2.0","id":1,"method":"initialize",
            "params":{"protocolVersion":1,"clientCapabilities":{}}}),
        )?;
        let Ok((true, Some(Input::Request(line)))) = rx.recv_timeout(Duration::from_secs(30)) else {
            return Err(invalid.into());
        };
        let init: Value = serde_json::from_slice(&line)?;
        if init["jsonrpc"] != "2.0" || init["id"] != 1 || init["result"]["protocolVersion"] != 1 {
            return Err(invalid.into());
        }
        let permissions = env::var_os("ACP_HUMAN_DB").is_some() && env::var_os("ACP_HUMAN_SCOPES").is_some();
        let profile =
            Profile::new(&harness, &methods(&init["result"]["agentCapabilities"], permissions)).map_err(|_| invalid)?;
        let profile = if harness == "codex" { profile } else { profile.with_launcher_caps(&["quotaFallback"]) };
        let mut conn = Connection::new(Delivery::from_setting(env::var("AHAP_EVENT_DELIVERY").ok().as_deref()));
        std::thread::spawn(move || {
            for input in stdio::frames(io::stdin().lock()).map_while(Result::ok) {
                if tx.send((false, Some(input))).is_err() {
                    return;
                }
            }
            let _ = tx.send((false, None));
        });
        let mut out = io::stdout().lock();
        let mut seq = 1u64;
        let mut job: Option<Job> = None;
        let mut ask: Option<Ask> = None;
        let mut listed = Value::Null;
        macro_rules! reply {
            ($rpc:expr,$call:expr,$res:expr) => {
                stdio::write_frame(&mut out, conn.complete(&profile, $rpc, $call, Observation::Reply($res)))?
            };
        }
        macro_rules! event {($kind:expr,$id:expr,$permission:expr,$data:expr)=>{{
            let e=serde_json::from_value(json!({"kind":$kind,"sessionId":format!("{prefix}{}",$id),
                "harness":harness,"permissionId":$permission,"data":$data}))?;
            if let Step::Emit(v)=conn.step(&profile,Input::Event(e)){stdio::write_frame(&mut out,v)?;}
        }}}
        while !conn.closed() {
            let next = if let Some(j) = &job {
                j.deadline.checked_duration_since(Instant::now()).and_then(|d| rx.recv_timeout(d).ok())
            } else {
                rx.recv().ok()
            };
            let Some((acp, Some(input))) = next else {
                if let Some(j) = job.take().filter(|j| !j.queued) {
                    stdio::write_frame(&mut out, conn.complete(&profile, j.rpc, j.call, Observation::Disconnected))?;
                }
                break;
            };
            if !acp {
                let (rpc, call) = match conn.step(&profile, input) {
                    Step::Emit(v) => {
                        stdio::write_frame(&mut out, v)?;
                        continue;
                    }
                    Step::Ignore => continue,
                    Step::Invoke(r, c) => (r, c),
                };
                let method = call.method();
                if matches!(method, "init" | "subscribeEvents") {
                    reply!(rpc, call, Ok(Value::Null));
                    continue;
                }
                let p = &call.params;
                let Some(id) = native(&prefix, p.id.as_deref().unwrap_or("-")) else {
                    reply!(rpc, call, Err(FAILED));
                    continue;
                };
                let active = job
                    .as_ref()
                    .filter(|j| j.key == id && j.call.method() == "sendMessage" && !j.cancelled)
                    .and_then(|j| j.call.params.options.as_ref());
                let action = interrupt(method, p, active, ask.as_ref().map(|a| a.id.as_str()));
                if action == Interrupt::Cancel {
                    job.as_mut().unwrap().cancelled = true;
                    stdio::write_frame(
                        &mut pipe,
                        json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":id}}),
                    )?;
                    if let Some(a) = ask.take() {
                        stdio::write_frame(&mut pipe, answer(&a.frame, None))?;
                    }
                    reply!(rpc, call, Ok(json!({"ok":true})));
                    continue;
                }
                if action == Interrupt::Resolve {
                    let a = ask.take().unwrap();
                    let reference = format!("acp:{}:{:?}", a.id, p.response);
                    let record = a.store.admit(&a.scope, &a.id, &reference).map_err(|_| invalid)?;
                    if record.resolution_ref.as_ref() != Some(&reference) {
                        return Err(invalid.into());
                    }
                    stdio::write_frame(&mut pipe, answer(&a.frame, p.response))?;
                    a.store.confirm(&a.scope, &a.id, &json!({"acp":"written"})).map_err(|_| invalid)?;
                    event!("permission.resolved", id, a.id, Value::Null);
                    reply!(rpc, call, Ok(json!({"ok":true})));
                    continue;
                }
                let external = format!("{prefix}{id}");
                let dir = listed
                    .as_array()
                    .and_then(|rows| rows.iter().find(|r| r["id"] == external))
                    .and_then(|r| r["cwd"].as_str())
                    .unwrap_or(&cwd);
                let Some((m, params)) = request(method, id, p, dir, harness == "qoder").filter(|_| job.is_none())
                else {
                    reply!(rpc, call, Err(FAILED));
                    continue;
                };
                seq += 1;
                stdio::write_frame(&mut pipe, json!({"jsonrpc":"2.0","method":m,"params":params,"id":seq}))?;
                let queued = method == "sendMessage" && p.options.as_ref().unwrap()["queue"] == true;
                if method == "sendMessage" {
                    event!("turn.started", id, Value::Null, Value::Null);
                }
                if queued {
                    reply!(rpc.clone(), call.clone(), Ok(json!({"ok":true})));
                }
                job = Some(Job {
                    rpc,
                    key: id.into(),
                    call,
                    queued,
                    cancelled: false,
                    tried: false,
                    rows: vec![],
                    bytes: 0,
                    deadline: Instant::now() + Duration::from_secs(300),
                });
                continue;
            }
            let Input::Request(line) = input else { unreachable!() };
            let f: Value = serde_json::from_slice(&line)?;
            if f["jsonrpc"] != "2.0" {
                return Err(invalid.into());
            }
            let p = &f["params"];
            if f.get("method").is_some() {
                if f.get("id").is_some() {
                    if f["method"] != "session/request_permission" {
                        stdio::write_frame(
                            &mut pipe,
                            json!({"jsonrpc":"2.0","id":f["id"],"error":{"code":-32601,"message":"Unsupported"}}),
                        )?;
                    } else if let Some(j) = job.as_ref().filter(|j| accepts(&f, &j.key, j.call.method(), j.cancelled))
                        && ask.is_none()
                        && let Some(a) = Ask::open(f.clone(), &format!("{prefix}{}", j.key), seq)
                    {
                        event!("permission.requested", j.key, a.id, json!({"description":p["toolCall"]["title"]}));
                        ask = Some(a);
                    } else {
                        stdio::write_frame(&mut pipe, answer(&f, None))?;
                    }
                } else if f["method"] == "session/update"
                    && let Some(j) = job.as_mut()
                    && accepts(&f, &j.key, j.call.method(), j.cancelled)
                {
                    if j.call.method() == "getSessionMessages" {
                        j.bytes += line.len();
                        if j.bytes > stdio::MAX as usize {
                            return Err(invalid.into());
                        }
                        update(&mut j.rows, &j.key, p);
                    } else if j.call.method() == "sendMessage" {
                        event!("message.updated", j.key, Value::Null, p);
                    }
                }
                continue;
            }
            if f["id"] != seq {
                continue;
            }
            let Some(mut j) = job.take() else { continue };
            let method = j.call.method();
            if fallback(method, &f, j.tried) {
                j.tried = true;
                seq += 1;
                let (m, params) = request(method, &j.key, &j.call.params, &cwd, harness != "qoder").unwrap();
                stdio::write_frame(&mut pipe, json!({"jsonrpc":"2.0","method":m,"params":params,"id":seq}))?;
                job = Some(j);
                continue;
            }
            ask = None;
            let r = &f["result"];
            let result = if !r.is_object() || f.get("error").is_some() {
                Err(FAILED)
            } else {
                match method {
                    "getSession" => sessions(r, &prefix, &harness, &host, &Value::Null, &chrono::Utc::now().to_rfc3339())
                        .and_then(|rows| lookup(&rows, &format!("{prefix}{}", j.key), !r["nextCursor"].is_null()))
                        .ok_or(FAILED),
                    "listSessions" => sessions(
                        r,
                        &prefix,
                        &harness,
                        &host,
                        j.call.params.options.as_ref().unwrap_or(&Value::Null),
                        &chrono::Utc::now().to_rfc3339(),
                    )
                    .ok_or(FAILED),
                    "getSessionMessages" => {
                        let start = j.rows.len().saturating_sub(j.call.params.limit.unwrap_or(3) as usize);
                        Ok(json!(&j.rows[start..]))
                    }
                    _ => Ok(control(method, r)),
                }
            };
            if method == "listSessions"
                && let Ok(rows) = &result
            {
                listed = rows.clone();
            }
            if method == "sendMessage" {
                event!(
                    if result.as_ref().is_ok_and(|v| v["ok"] == true) { "turn.completed" } else { "turn.failed" },
                    j.key,
                    Value::Null,
                    Value::Null
                );
            }
            if !j.queued {
                reply!(j.rpc, j.call, result);
            }
        }
        Ok(())
    })();
    let _ = child.kill();
    let _ = child.wait();
    result
}
