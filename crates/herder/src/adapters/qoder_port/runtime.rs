use super::*;
use crate::adapters::ahap_dispatch::{
    Call, Fault, Profile,
    connection::{Connection, Delivery, Observation, Step},
    stdio,
};
use crate::adapters::claude::native::{self, Route};
use futures_util::{StreamExt, stream::FuturesUnordered};
use std::{env, fs, io, path::PathBuf, process::Stdio, time::Duration};
use tokio::{
    io::AsyncReadExt,
    process::{Child, Command},
    sync::{mpsc, oneshot},
    time::timeout,
};

type Pending = (Value, Call);
enum Job {
    Running(oneshot::Sender<()>),
    Stopping(Pending),
}
const FAILURE: Fault = Fault {
    code: -32000,
    message: "CLI failed",
    data: None,
};
/// Requests to claude.ai at one time. More of them wait for their turn.
const WEB_READS: usize = 8;
// An external process table or uncontained native send is not a Windows
// owner/process proof. Preserve the existing Unix CLI, while exposing portable
// read/config calls and refusing unsupported Qoder effects on other platforms.
const QODER_NATIVE_EFFECTS_SUPPORTED: bool = cfg!(unix);
const QODER_EXTERNAL_UNAVAILABLE: &str = "External Qoder process discovery unsupported platform";
const QODER_SEND_UNAVAILABLE: &str = "Qoder send requires verified native process containment";

fn qoder_process_refusal(method: &str, owned: bool, supported: bool) -> Option<&'static str> {
    if supported {
        return None;
    }
    match method {
        "sendMessage" => Some(QODER_SEND_UNAVAILABLE),
        "stopSession" if !owned => Some(QODER_EXTERNAL_UNAVAILABLE),
        _ => None,
    }
}

fn mark_unobserved_qoder_status(row: &mut Value, running: bool, supported: bool) {
    if !running && !supported {
        row["status"] = json!("unknown");
    }
}
struct State {
    claude: bool,
    root: PathBuf,
    cwd: PathBuf,
    host: String,
    models: HashMap<String, String>,
    default_model: Option<String>,
    jobs: HashMap<String, Job>,
}
impl State {
    fn paths(&self, id: &str) -> HashMap<String, Option<PathBuf>> {
        let mut paths = HashMap::new();
        let projects = fs::read_dir(self.root.join("projects"))
            .into_iter()
            .flatten()
            .flatten();
        for dir in projects.filter(|d| d.file_type().is_ok_and(|t| t.is_dir())) {
            for f in fs::read_dir(dir.path()).into_iter().flatten().flatten() {
                let path = f.path();
                let Some(key) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                if (id.is_empty() || key == id)
                    && valid_id(key)
                    && path.extension().is_some_and(|s| s == "jsonl")
                    && f.file_type().is_ok_and(|t| t.is_file())
                {
                    paths
                        .entry(key.to_owned())
                        .and_modify(|p| *p = None)
                        .or_insert(Some(path));
                }
            }
        }
        paths
    }
    fn sessions(&self, id: &str, external: &HashMap<String, u32>) -> Sessions {
        let cwd = self.cwd.to_string_lossy();
        self.paths(id)
            .into_iter()
            .filter_map(|(key, path)| {
                let path = path?;
                if self.claude && native::route("getSession", &key) != Route::Cli {
                    return None;
                }
                let text = fs::read_to_string(&path).ok()?;
                let time =
                    chrono::DateTime::<chrono::Utc>::from(path.metadata().ok()?.modified().ok()?);
                let running = self.jobs.contains_key(&key) || external.contains_key(&key);
                let (mut row, msgs) = if self.claude {
                    native::project(&key, &text, &time.to_rfc3339(), &self.host, running)?
                } else {
                    project_session(&key, &text, &cwd, &time.to_rfc3339(), &self.host, running)
                };
                if !self.claude {
                    mark_unobserved_qoder_status(&mut row, running, QODER_NATIVE_EFFECTS_SUPPORTED);
                }
                if let Some(m) = self.models.get(&key) {
                    row["model"] = json!(m)
                }
                Some((key, (row, msgs)))
            })
            .collect()
    }
}

pub(crate) async fn run(
    child: Child,
    stop: oneshot::Receiver<()>,
    milliseconds: u64,
) -> Result<String, Fault> {
    run_capped(child, stop, milliseconds, process::MAX_QODER_OUTPUT).await
}

/// `qodercli` processes that `pgrep` sees, as session id to pid. A failing or missing `pgrep`
/// yields no external processes (fail open: the owned-job view still applies).
#[cfg(unix)]
async fn external_running() -> HashMap<String, u32> {
    let search = Command::new("pgrep")
        .args(["-af", "qodercli"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();
    match timeout(Duration::from_secs(5), search).await {
        Ok(Ok(out)) => process::running_from_pgrep(&String::from_utf8_lossy(&out.stdout)),
        _ => HashMap::new(),
    }
}

#[cfg(not(unix))]
async fn external_running() -> HashMap<String, u32> {
    // No native external process evidence. Session status is projected as
    // unknown unless a real retained child handle is already owned.
    HashMap::new()
}

/// SIGTERM to a `qodercli` pid that herder did not start, as TS `stopSession` does.
#[cfg(unix)]
fn terminate(pid: u32) -> Value {
    // SAFETY: plain libc kill(2) on a pid read from the process table; no memory is shared.
    let rc = unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
    if rc == 0 {
        return control(None);
    }
    control(Some(io::Error::last_os_error().to_string().as_str()))
}

#[cfg(not(unix))]
fn terminate(_pid: u32) -> Value {
    control(Some(QODER_EXTERNAL_UNAVAILABLE))
}

/// Runs one CLI call with a stdout cap; oversized or failing output is `FAILURE`.
pub(crate) async fn run_capped(
    mut child: Child,
    stop: oneshot::Receiver<()>,
    milliseconds: u64,
    cap: usize,
) -> Result<String, Fault> {
    let mut bytes = vec![];
    let wait = async {
        if let Some(pipe) = child.stdout.take() {
            pipe.take(process::read_limit(cap))
                .read_to_end(&mut bytes)
                .await
                .map_err(|_| FAILURE)?;
        }
        if !process::within_cap(bytes.len(), cap) || !child.wait().await.is_ok_and(|s| s.success())
        {
            return Err(FAILURE);
        }
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    };
    let result = tokio::select! {
        biased;
        _ = stop => Err(FAILURE),
        r = timeout(Duration::from_millis(milliseconds),wait) => r.unwrap_or(Err(FAILURE))
    };
    if result.is_err() {
        let _ = child.kill().await;
    }
    result
}

pub async fn serve() -> io::Result<()> {
    serve_cli(false).await
}
pub async fn serve_claude() -> io::Result<()> {
    serve_cli(true).await
}
async fn serve_cli(claude: bool) -> io::Result<()> {
    let web = crate::adapters::claude::web_dirs(
        env::var("HERDER_CLAUDE_WEB_CONFIG_DIRS").ok().as_deref(),
        env::var("HERDER_CLAUDE_WEB_CONFIG_DIR").ok().as_deref(),
    );
    let routines = claude && crate::adapters::claude::has_routines(&web);
    let mut methods = method_names(claude, !web.is_empty());
    if !routines { methods.retain(|method| *method != "createSession"); }
    let (harness, dir, bin_key, executable) = if claude {
        ("claude", "CLAUDE_CONFIG_DIR", "CLAUDE_BIN", "claude")
    } else {
        ("qoder", "QODER_DIR", "QODER_BIN", "qodercli")
    };
    let profile = Profile::new(harness, &methods)
        .unwrap()
        .with_launcher_caps(if routines {
            &["quotaFallback", "concurrentReads", "statusFromSession", "createFromSession"]
        } else if claude {
            &["quotaFallback", "concurrentReads", "statusFromSession"]
        } else {
            &["noSessionConvert", "quotaFallback"]
        });
    let mut conn = Connection::new(Delivery::Push);
    let home = env::var_os("HOME").map(|h| PathBuf::from(h).join(format!(".{harness}")));
    let mut state = State {
        claude,
        root: env::var_os(dir)
            .map(PathBuf::from)
            .or(home)
            .ok_or(io::ErrorKind::NotFound)?,
        cwd: env::var_os(format!("{}_CWD", harness.to_uppercase()))
            .map(PathBuf::from)
            .unwrap_or(env::current_dir()?),
        host: env::var("HERDER_HOST_ID").unwrap_or("local".into()),
        models: HashMap::new(),
        default_model: if claude {
            None
        } else {
            env::var("QODER_MODEL").ok()
        },
        jobs: HashMap::new(),
    };
    let bin = env::var_os(bin_key).unwrap_or(executable.into());
    let prefix = if claude {
        Vec::new()
    } else {
        let raw = match env::var("QODER_ARGS") {
            Ok(value) => Some(value),
            Err(env::VarError::NotPresent) => None,
            Err(env::VarError::NotUnicode(_)) => return Err(io::ErrorKind::InvalidInput.into()),
        };
        qoder_args(raw.as_deref()).map_err(|msg| io::Error::new(io::ErrorKind::InvalidInput, msg))?
    };
    let cap = if claude {
        process::LEGACY_OUTPUT
    } else {
        process::MAX_QODER_OUTPUT
    };
    let web_slots = tokio::sync::Semaphore::new(WEB_READS);
    let mut requests = FuturesUnordered::new();
    let (tx, mut rx) = mpsc::channel(1);
    std::thread::spawn(move || {
        for frame in stdio::frames(io::stdin().lock()).map_while(Result::ok) {
            if tx.blocking_send(frame).is_err() {
                break;
            }
        }
    });
    let mut tasks = FuturesUnordered::new();
    let mut output = io::stdout().lock();
    macro_rules! respond {
        ($rpc:expr,$call:expr,$result:expr) => {{
            let frame = conn.complete(&profile, $rpc, $call, Observation::Reply($result));
            stdio::write_frame(&mut output, frame)?;
        }};
    }
    let result = async {
        while !conn.closed() {
            let step = tokio::select! {
                biased;
                Some((rpc,call,result)) = requests.next(), if !requests.is_empty() => {
                    respond!(rpc,call,result);
                    continue;
                },
                Some((key,pending,result)) = tasks.next(), if !tasks.is_empty() => {
                    if let Some(Job::Stopping((rpc,call))) = state.jobs.remove(&key) {
                        respond!(rpc,call,Ok(control(None)));
                    }
                    if let Some((rpc,call)) = pending { respond!(rpc,call,result); }
                    continue;
                },
                input = rx.recv() => match input {Some(i)=>conn.step(&profile,i),None=>break}
            };
            let (rpc, call) = match step {
                Step::Emit(v) => {
                    stdio::write_frame(&mut output, v)?;
                    continue;
                }
                Step::Ignore => continue,
                Step::Invoke(r, c) => (r, c),
            };
            let key = call.params.id.clone().unwrap_or_default();
            let method = call.method();
            let route = if claude {
                native::route(method, &key)
            } else {
                Route::Cli
            };
            if route == Route::Reject {
                respond!(rpc, call, Ok(control(Some("Wrong Claude transport"))));
                continue;
            }
            if method == "getRawTranscript" && route == Route::Cli {
                let path = state.paths(&key).remove(&key).flatten();
                let result = path
                    .map(|p| fs::read(&p).map(|b| native::raw(&p, &b)))
                    .transpose();
                respond!(
                    rpc,
                    call,
                    result.map(Option::unwrap_or_default).map_err(|_| FAILURE)
                );
                continue;
            }
            let external = if claude {
                HashMap::new()
            } else {
                external_running().await
            };
            let mut rows = match method {
                _ if route == Route::Web => Sessions::new(),
                "stopSession" | "init" | "listModels" => Sessions::new(),
                _ => state.sessions(&key, &external),
            };
            if route == Route::Web || (route == Route::Both && !web.is_empty()) {
                if !web.is_empty() {
                    let local = rows.into_values().map(|r| r.0).collect();
                    let request = native::request(web.clone(), rpc, call, local);
                    let slots = &web_slots;
                    // Its own deadlines start with its turn; the caller has one for the whole wait.
                    requests.push(async move {
                        let _slot = slots.acquire().await;
                        request.await
                    });
                } else {
                    respond!(rpc, call, Err(FAILURE));
                }
                continue;
            }
            let model = state
                .models
                .get(&key)
                .or(state.default_model.as_ref())
                .cloned();
            let busy = state.jobs.contains_key(&key);
            if !claude && method == "stopSession"
                && let Some(reason) = qoder_process_refusal(method, busy, QODER_NATIVE_EFFECTS_SUPPORTED)
            {
                respond!(rpc, call, Ok(control(Some(reason))));
                continue;
            }
            let action = plan(
                method,
                &call.params,
                &mut rows,
                model.as_deref(),
                busy,
                state.jobs.len(),
                external.contains_key(&key),
            );
            let result = match action {
                Plan::Reply(v) => Ok(v),
                Plan::Set(m) => {
                    state.models.insert(key, m.to_owned());
                    Ok(control(None))
                }
                Plan::SetDefault(m) => {
                    state.default_model = Some(m.to_owned());
                    Ok(control(None))
                }
                Plan::Stop => {
                    if matches!(state.jobs.get(&key), Some(Job::Running(_))) {
                        // Keep the slot reserved until wait completes.
                        if let Some(Job::Running(cancel)) =
                            state.jobs.insert(key, Job::Stopping((rpc, call)))
                        {
                            let _ = cancel.send(());
                        }
                        continue;
                    }
                    match (state.jobs.contains_key(&key), external.get(&key)) {
                        (true, _) => Ok(control(Some("Already stopping"))),
                        (false, Some(pid)) => Ok(terminate(*pid)),
                        (false, None) => {
                            Ok(control(Some("No running Qoder process found for session")))
                        }
                    }
                }
                Plan::Unavailable => Err(FAILURE),
                Plan::Run(args, milliseconds, queued) => {
                    if !claude
                        && let Some(reason) = qoder_process_refusal(method, busy, QODER_NATIVE_EFFECTS_SUPPORTED)
                    {
                        respond!(rpc, call, Ok(control(Some(reason))));
                        continue;
                    }
                    let cwd = rows
                        .get(&key)
                        .and_then(|r| r.0["cwd"].as_str())
                        .map(PathBuf::from)
                        .unwrap_or_else(|| state.cwd.clone());
                    let mut cmd = Command::new(&bin);
                    cmd.args(&prefix)
                        .args(args)
                        .current_dir(cwd)
                        .kill_on_drop(true)
                        .stdin(Stdio::null())
                        .stderr(Stdio::null());
                    cmd.stdout(if queued {
                        Stdio::null()
                    } else {
                        Stdio::piped()
                    });
                    match cmd.spawn() {
                        Err(_) if method == "sendMessage" => Ok(control(Some("CLI spawn failed"))),
                        Err(_) => Err(FAILURE),
                        Ok(child) => {
                            let (cancel, stop) = oneshot::channel();
                            state.jobs.insert(key.clone(), Job::Running(cancel));
                            let (pending, ack) = if queued {
                                let frame = conn.complete(
                                    &profile,
                                    rpc,
                                    call,
                                    Observation::Reply(Ok(control(None))),
                                );
                                (None, Some(frame))
                            } else {
                                (Some((rpc, call)), None)
                            };
                            tasks.push(async move {
                                let r = run_capped(child, stop, milliseconds, cap).await;
                                let frame = match method {
                                    "init" => r.map(|_| Value::Null),
                                    "listModels" => r.map(|s| json!(models(&s))),
                                    _ => Ok(control(r.err().map(|e| e.message))),
                                };
                                (key, pending, frame)
                            });
                            if let Some(frame) = ack {
                                stdio::write_frame(&mut output, frame)?;
                            }
                            continue;
                        }
                    }
                }
            };
            respond!(rpc, call, result);
        }
        Ok(())
    }
    .await;
    state.jobs.clear();
    while tasks.next().await.is_some() {}
    result
}

#[cfg(test)]
mod platform_tests {
    use super::*;

    #[test]
    fn missing_external_proof_preserves_reads_and_refuses_uncontained_send() {
        for method in ["init", "listModels", "listSessions", "getSession",
                       "getSessionMessages", "changeModel", "resumeSession", "getTranscript"] {
            assert_eq!(qoder_process_refusal(method, false, false), None);
        }
        assert_eq!(qoder_process_refusal("sendMessage", false, false), Some(QODER_SEND_UNAVAILABLE));
        assert_eq!(qoder_process_refusal("sendMessage", false, true), None);
        assert_eq!(qoder_process_refusal("stopSession", false, false), Some(QODER_EXTERNAL_UNAVAILABLE));
        assert_eq!(qoder_process_refusal("stopSession", true, false), None);
        assert_eq!(qoder_process_refusal("stopSession", false, true), None);
        let mut archived = json!({"status":"stopped"});
        mark_unobserved_qoder_status(&mut archived,false,false);
        assert_eq!(archived["status"],"unknown");
        let mut owned = json!({"status":"running"});
        mark_unobserved_qoder_status(&mut owned,true,false);
        assert_eq!(owned["status"],"running");
        let mut unix = json!({"status":"stopped"});
        mark_unobserved_qoder_status(&mut unix,false,true);
        assert_eq!(unix["status"],"stopped");
    }
}
