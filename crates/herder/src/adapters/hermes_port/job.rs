use super::*;
use std::{
    process::Stdio,
    sync::{Arc, Mutex},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader},
    process::{Child, Command},
    sync::oneshot,
    task::JoinHandle,
    time::{Instant, sleep},
};

pub(super) fn preview(line: &str) -> Option<String> {
    let s = line.trim();
    let lower = s.to_ascii_lowercase();
    if s.is_empty()
        || matches!(lower.as_str(), "initializing agent" | "initializing agent...")
        || s.chars().all(|c| "─━-_=".contains(c))
        || lower
            .split_once([':', '='])
            .is_some_and(|(k, _)| matches!(k.trim(), "session" | "session_id" | "session id"))
    {
        return None;
    }
    if [
        "bearer",
        "token",
        "password",
        "secret",
        "api_key",
        "api-key",
        "sk-",
        "authorization",
    ]
    .iter()
    .any(|k| lower.contains(k))
    {
        return Some("[redacted]".into());
    }
    Some(s.chars().take(500).collect())
}

#[derive(Default)]
pub(super) struct Job {
    row: Value,
    messages: Arc<Mutex<Vec<Value>>>,
    running: Option<(oneshot::Sender<()>, JoinHandle<&'static str>)>,
}
enum Action {
    Create,
    Read,
    Messages,
    Launch,
    Cancel,
}
fn plan(m: &str, row: &Value, id: &str, input: Option<&str>) -> Result<Action, Fault> {
    use Action::*;
    let busy = row["status"] == "running";
    match m {
        "createSession" if !busy => Ok(Create),
        _ if row["id"] != id => Err(ERR),
        "getSession" => Ok(Read),
        "getSessionMessages" => Ok(Messages),
        "sendMessage" if row["status"] == "idle" => Ok(Launch),
        "cancelTurn" | "stopSession" if busy && input.is_none_or(|i| row["meta"]["inputId"] == i) => Ok(Cancel),
        _ => Err(ERR),
    }
}
impl Job {
    pub(super) async fn shutdown(&mut self) {
        if let Some((tx, task)) = self.running.take() {
            let _ = tx.send(());
            let reason = task.await.unwrap_or("error");
            self.row["status"] = json!(if matches!(reason, "completed" | "cancelled") {
                "stopped"
            } else {
                "error"
            });
            self.row["meta"]["outcome"] = json!(reason);
            self.row["lastActivity"] = json!(chrono::Utc::now().to_rfc3339());
        }
    }
    pub(super) async fn call(&mut self, m: &str, p: &Params, host: &str, store: &Store) -> Reply {
        if self.running.as_ref().is_some_and(|(_, h)| h.is_finished()) {
            self.shutdown().await
        }
        let id = p.id.as_deref().unwrap_or_default();
        let o = p.options.as_ref().unwrap_or(&Value::Null);
        match plan(m, &self.row, id, p.input_id.as_deref())? {
            Action::Create => {
                let uuid = std::fs::read_to_string("/proc/sys/kernel/random/uuid").map_err(|_| ERR)?;
                let model = o["model"].as_str().unwrap_or("gpt-5.6-luna");
                self.messages = Default::default();
                self.row = json!({"id":format!("hermes-job-{}",uuid.trim()),"harness":"hermes","hostId":host,"title":o["name"],"cwd":o["cwd"],"model":model,"status":"idle","needsPermission":false,"lastActivity":chrono::Utc::now().to_rfc3339(),"meta":{"transport":"cli-job"}});
                Ok(self.row.clone())
            }
            Action::Read => Ok(self.row.clone()),
            Action::Messages => {
                let msgs = self.messages.lock().unwrap();
                Ok(json!(
                    &msgs[msgs.len().saturating_sub(p.limit.unwrap_or(200) as usize)..]
                ))
            }
            Action::Cancel => {
                self.shutdown().await;
                Ok(json!({"ok":self.row["meta"]["outcome"]=="cancelled"}))
            }
            Action::Launch => {
                let (input, msg) = send_options(o, true)?;
                if !store.claim(input)? {
                    return Ok(unknown(input));
                }
                let child = Command::new(env::var_os("HERMES_BIN").unwrap_or("hermes".into()))
                    .args([
                        "chat",
                        "-q",
                        msg,
                        "--model",
                        self.row["model"].as_str().ok_or(ERR)?,
                        "--provider",
                        "openai-codex",
                        "--reasoning",
                        "high",
                        "--toolsets",
                        "terminal",
                        "--source",
                        "agent-herder-health",
                    ])
                    .current_dir(self.row["cwd"].as_str().ok_or(ERR)?)
                    .env_remove("AGENT_RESUME_HERMES_TOKEN")
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .process_group(0)
                    .kill_on_drop(true)
                    .spawn()
                    .map_err(|_| ERR)?;
                let (tx, rx) = oneshot::channel();
                self.row["status"] = json!("running");
                self.row["meta"]["inputId"] = json!(input);
                self.running = Some((tx, tokio::spawn(monitor(child, rx, self.messages.clone()))));
                Ok(json!({"ok":true,"inputId":input}))
            }
        }
    }
}

async fn monitor(mut child: Child, mut stop: oneshot::Receiver<()>, messages: Arc<Mutex<Vec<Value>>>) -> &'static str {
    let mut out = BufReader::new(child.stdout.take().unwrap().take(1048576)).lines();
    let mut err = BufReader::new(child.stderr.take().unwrap().take(1048576)).lines();
    let (mut a, mut b) = (true, true);
    let wall = sleep(Duration::from_secs(1200));
    let silence = sleep(Duration::from_secs(120));
    tokio::pin!(wall, silence);
    let reason = loop {
        let line = tokio::select! {
            biased;
            _=&mut stop=>break "cancelled",
            _=&mut wall=>break "timeout",
            _=&mut silence=>break "stalled",
            r=out.next_line(),if a=>{a=matches!(r,Ok(Some(_)));r},
            r=err.next_line(),if b=>{b=matches!(r,Ok(Some(_)));r},
            r=child.wait(),if !a&&!b=>return if r.is_ok_and(|s|s.success()){"completed"}else{"error"},
        };
        match line {
            Err(_) => break "error",
            Ok(None) => continue,
            Ok(Some(s)) => {
                if let Some(text) = preview(&s) {
                    silence.as_mut().reset(Instant::now() + Duration::from_secs(120));
                    let mut msgs = messages.lock().unwrap();
                    let n = msgs.len();
                    if n < 200 {
                        msgs.push(json!({"id":format!("progress:{n}"),"role":"assistant","text":text,"parts":[{"type":"text","text":text}],"timestamp":chrono::Utc::now().to_rfc3339()}));
                    }
                }
            }
        }
    };
    if let Some(pid) = child.id() {
        // The unreaped leader pins this private process group until wait.
        unsafe {
            libc::kill(-(pid as i32), libc::SIGKILL);
        }
    }
    if child.wait().await.is_err() {
        return "error";
    }
    reason
}

#[test]
fn one_owned_turn_only() {
    let mut row = json!({"id":"a","status":"running","meta":{"inputId":"i"}});
    for (m, id, input, ok) in [
        ("cancelTurn", "a", "i", true),
        ("stopSession", "b", "i", false),
        ("cancelTurn", "a", "old", false),
        ("sendMessage", "a", "i", false),
        ("createSession", "", "", false),
        ("getSession", "a", "", true),
    ] {
        assert_eq!(plan(m, &row, id, Some(input)).is_ok(), ok);
    }
    row["status"] = json!("stopped");
    assert!(plan("sendMessage", &row, "a", None).is_err());
}

#[tokio::test]
async fn cancellation_reaps_the_owned_group() {
    let child = Command::new("sleep")
        .arg("60")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let (tx, rx) = oneshot::channel();
    tx.send(()).unwrap();
    assert_eq!(monitor(child, rx, Default::default()).await, "cancelled");
}

#[tokio::test]
async fn drains_both_pipes_before_completion() {
    let child = Command::new("sh")
        .args(["-c", "echo 'session_id: abc'; echo working >&2; echo done"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .unwrap();
    let (_tx, rx) = oneshot::channel();
    let messages = Arc::default();
    assert_eq!(monitor(child, rx, Arc::clone(&messages)).await, "completed");
    let rows = messages.lock().unwrap();
    assert_eq!(rows.len(), 2);
    for text in ["working", "done"] {
        assert!(rows.iter().any(|r| r["text"] == text));
    }
}
