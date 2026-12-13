use super::*;
use crate::adapters::ahap_dispatch::{
    Call, Fault, Profile,
    connection::{Connection, Delivery, Observation, Step},
    stdio,
};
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
const FAILURE: Fault = Fault { code: -32000, message: "Qoder CLI failed", data: None };
struct State {
    root: PathBuf,
    cwd: PathBuf,
    host: String,
    models: HashMap<String, String>,
    jobs: HashMap<String, Job>,
}
impl State {
    fn sessions(&self, id: &str) -> Sessions {
        let mut paths = HashMap::new();
        let projects = fs::read_dir(self.root.join("projects")).into_iter().flatten().flatten();
        for dir in projects.filter(|d| d.file_type().is_ok_and(|t| t.is_dir())) {
            for f in fs::read_dir(dir.path()).into_iter().flatten().flatten() {
                let path = f.path();
                let Some(key) = path.file_stem().and_then(|s| s.to_str()) else { continue };
                if (id.is_empty() || key == id)
                    && valid_id(key)
                    && path.extension().is_some_and(|s| s == "jsonl")
                    && f.file_type().is_ok_and(|t| t.is_file())
                {
                    paths.entry(key.to_owned()).and_modify(|p| *p = None).or_insert(Some(path));
                }
            }
        }
        let cwd = self.cwd.to_string_lossy();
        paths
            .into_iter()
            .filter_map(|(key, path)| {
                let path = path?;
                let text = fs::read_to_string(&path).ok()?;
                let time = chrono::DateTime::<chrono::Utc>::from(path.metadata().ok()?.modified().ok()?);
                let running = self.jobs.contains_key(&key);
                let (mut row, msgs) = project_session(&key, &text, &cwd, &time.to_rfc3339(), &self.host, running)?;
                if let Some(m) = self.models.get(&key) {
                    row["model"] = json!(m)
                }
                Some((key, (row, msgs)))
            })
            .collect()
    }
}

pub(crate) async fn run(mut child: Child, stop: oneshot::Receiver<()>, seconds: u64) -> Result<String, Fault> {
    let mut bytes = vec![];
    let wait = async {
        if let Some(pipe) = child.stdout.take() {
            pipe.take(65537).read_to_end(&mut bytes).await.map_err(|_| FAILURE)?;
        }
        if bytes.len() > 65536 || !child.wait().await.is_ok_and(|s| s.success()) {
            return Err(FAILURE);
        }
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    };
    let result = tokio::select! {
        biased;
        _ = stop => Err(FAILURE),
        r = timeout(Duration::from_secs(seconds),wait) => r.unwrap_or(Err(FAILURE))
    };
    if result.is_err() {
        let _ = child.kill().await;
    }
    result
}

pub async fn serve() -> io::Result<()> {
    let methods = [
        "init",
        "listSessions",
        "getSession",
        "getSessionMessages",
        "listModels",
        "changeModel",
        "resumeSession",
        "sendMessage",
        "stopSession",
    ];
    let profile = Profile::new("qoder", &methods).unwrap();
    let mut conn = Connection::new(Delivery::Push);
    let home = env::var_os("HOME").map(|h| PathBuf::from(h).join(".qoder"));
    let mut state = State {
        root: env::var_os("QODER_DIR").map(PathBuf::from).or(home).ok_or(io::ErrorKind::NotFound)?,
        cwd: env::var_os("QODER_CWD").map(PathBuf::from).unwrap_or(env::current_dir()?),
        host: env::var("HERDER_HOST_ID").unwrap_or("local".into()),
        models: HashMap::new(),
        jobs: HashMap::new(),
    };
    let bin = env::var_os("QODER_BIN").unwrap_or("qodercli".into());
    let default = env::var("QODER_MODEL").ok();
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
            let mut rows = match method {
                "stopSession" | "init" | "listModels" => Sessions::new(),
                _ => state.sessions(&key),
            };
            let model = state.models.get(&key).or(default.as_ref()).map(String::as_str);
            let busy = state.jobs.contains_key(&key);
            let action = plan(method, &call.params, &mut rows, model, busy, state.jobs.len());
            let result = match action {
                Plan::Reply(v) => Ok(v),
                Plan::Set(m) => {
                    state.models.insert(key, m.to_owned());
                    Ok(control(None))
                }
                Plan::Stop => {
                    if matches!(state.jobs.get(&key), Some(Job::Running(_))) {
                        // Keep the slot reserved until wait completes.
                        if let Some(Job::Running(cancel)) = state.jobs.insert(key, Job::Stopping((rpc, call))) {
                            let _ = cancel.send(());
                        }
                        continue;
                    }
                    Ok(control(Some("Already stopping")))
                }
                Plan::Unavailable => Err(FAILURE),
                Plan::Run(args, seconds, queued) => {
                    let cwd = rows
                        .get(&key)
                        .and_then(|r| r.0["cwd"].as_str())
                        .map(PathBuf::from)
                        .unwrap_or_else(|| state.cwd.clone());
                    let mut cmd = Command::new(&bin);
                    cmd.args(args).current_dir(cwd).kill_on_drop(true).stdin(Stdio::null()).stderr(Stdio::null());
                    cmd.stdout(if queued { Stdio::null() } else { Stdio::piped() });
                    match cmd.spawn() {
                        Err(_) if method == "sendMessage" => Ok(control(Some("Qoder spawn failed"))),
                        Err(_) => Err(FAILURE),
                        Ok(child) => {
                            let (cancel, stop) = oneshot::channel();
                            state.jobs.insert(key.clone(), Job::Running(cancel));
                            let (pending, ack) = if queued {
                                let frame =
                                    conn.complete(&profile, rpc, call, Observation::Reply(Ok(control(None))));
                                (None, Some(frame))
                            } else {
                                (Some((rpc, call)), None)
                            };
                            tasks.push(async move {
                                let r = run(child, stop, seconds).await;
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
