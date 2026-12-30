use super::events;
use super::profile;
use super::sink::{self, Tx};
use super::watchdog::{Event, Next, POLICY, after_reap, process_group, ready_to_wait, transition};
use super::*;
use std::{
    os::unix::process::ExitStatusExt,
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

#[cfg(test)]
pub(super) fn preview(line: &str) -> Option<String> {
    preview_step(false, line).1
}

fn preview_step(pending: bool, line: &str) -> (bool, Option<String>) {
    static EMPTY: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"(?:\b(?:credential|apikey|api_key|api-key|password|secret|token|authorization)\s*[:=]|[?&](?:key|signature)=|\bbearer)$",
        )
        .expect("valid Hermes continuation pattern")
    });
    static SENSITIVE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"\b(?:credential|apikey)\s*[:=]\s*[^\s,;]|[?&](?:key|signature)=[^&\s]")
            .expect("valid Hermes preview pattern")
    });
    // Only complete SGR sequences are safe to remove without interpreting a terminal.
    static SGR: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"\x1b\[[0-9;:]*m").expect("valid Hermes color pattern")
    });
    let plain = SGR.replace_all(line, "");
    if plain.chars().any(|c| c.is_control() && c != '\t') {
        return (false, Some("[redacted]".into()));
    }
    let s = plain.trim();
    let lower = s.to_ascii_lowercase();
    if s.is_empty()
        || matches!(
            lower.as_str(),
            "initializing agent" | "initializing agent..."
        )
        || s.chars().all(|c| "─━-_=".contains(c))
        || lower
            .split_once([':', '='])
            .is_some_and(|(k, _)| matches!(k.trim(), "session" | "session_id" | "session id"))
    {
        return (pending, None);
    }
    let opens = EMPTY.is_match(&lower);
    if pending || opens {
        return (opens, Some("[redacted]".into()));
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
        || SENSITIVE.is_match(&lower)
    {
        return (false, Some("[redacted]".into()));
    }
    (false, Some(s.chars().take(500).collect()))
}

fn stream_preview(
    mut pending: [bool; 2],
    stream: &str,
    line: Option<&str>,
) -> ([bool; 2], Option<String>) {
    let index = usize::from(stream == "stderr");
    let (next, text) = line.map_or((false, None), |s| preview_step(pending[index], s));
    pending[index] = next;
    (pending, text)
}

#[derive(Default)]
pub(super) struct Job {
    row: Value,
    messages: Arc<Mutex<Vec<Value>>>,
    running: Option<(oneshot::Sender<()>, JoinHandle<&'static str>)>,
    sink: Option<Tx>,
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
        "cancelTurn" | "stopSession" | "terminate"
            if busy && input.is_none_or(|i| row["meta"]["inputId"] == i) =>
        {
            Ok(Cancel)
        }
        _ => Err(ERR),
    }
}
fn runs_input(row: &Value, input: &str) -> bool {
    row["status"] == "running" && row["meta"]["inputId"] == input
}

impl Job {
    pub(super) fn new(sink: Tx) -> Self {
        Self {
            sink: Some(sink),
            ..Self::default()
        }
    }
    fn owns(&self, id: &str) -> bool {
        self.row.is_object() && self.row["id"] == id
    }
    fn change_model(&mut self, id: &str, requested: Option<&str>) -> Value {
        let running = self.row["status"] == "running";
        match methods::job_model(self.owns(id), running, requested) {
            Ok(model) => {
                self.row["model"] = json!(model);
                self.row["lastActivity"] = json!(chrono::Utc::now().to_rfc3339());
                sink::emit(
                    self.sink.as_ref(),
                    events::model_changed(id, &model, &now()),
                );
                methods::control(None)
            }
            Err(error) => methods::control(Some(error)),
        }
    }
    fn transcript(&self, id: &str) -> Value {
        if !self.owns(id) {
            return Value::Null;
        }
        let msgs = self.messages.lock().unwrap();
        json!(rows::transcript(&msgs[msgs.len().saturating_sub(200)..]))
    }
    fn raw_transcript(&self, id: &str) -> Value {
        if !self.owns(id) {
            return Value::Null;
        }
        let messages = self.messages.lock().unwrap();
        raw_transcript::export_job(id, &messages).unwrap_or_default()
    }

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
        match m {
            "listSessions" => return Ok(methods::local_sessions(&self.row, o["cwd"].as_str())),
            "findNamedSessions" => {
                let name = p.name.as_deref().unwrap_or_default();
                let cwd = p.cwd.as_deref().unwrap_or_default();
                return Ok(methods::named_local(&self.row, name, cwd));
            }
            "getTranscript" => return Ok(self.transcript(id)),
            "getRawTranscript" => return Ok(self.raw_transcript(id)),
            "cancelTurn" if p.input_message_id.is_some() => {
                let input = p.input_message_id.as_deref().unwrap_or_default();
                let mut cancelled = false;
                if self.owns(id) && p.input_id.as_deref().is_none_or(|i| i == input) && runs_input(&self.row, input) {
                    self.shutdown().await;
                    cancelled = self.row["meta"]["outcome"] == "cancelled";
                    if self.row["meta"]["outcome"] == "error" {
                        return Err(ERR);
                    }
                }
                return Ok(json!({"sessionId":id,"inputMessageId":input,"cancelled":cancelled}));
            }
            "isReady" => return Ok(json!(readiness::ready(false, self.row.is_object()))),
            "changeModel" => return Ok(self.change_model(id, p.model.as_deref())),
            "detach" => {
                let owned = self.owns(id);
                return Ok(methods::detach(owned));
            }
            _ => {}
        }
        match plan(m, &self.row, id, p.input_id.as_deref())? {
            Action::Create => {
                let uuid =
                    std::fs::read_to_string("/proc/sys/kernel/random/uuid").map_err(|_| ERR)?;
                let env_model = env::var("HERMES_HEALTH_MODEL").ok();
                let model = profile::create_model(env_model.as_deref());
                self.messages = Default::default();
                self.row = json!({"id":format!("hermes-job-{}",uuid.trim()),"harness":"hermes","hostId":host,"title":o["name"],"cwd":o["cwd"],"model":model,"status":"idle","needsPermission":false,"lastActivity":chrono::Utc::now().to_rfc3339(),"meta":{"transport":"cli-job"}});
                let created = self.row["id"].as_str().unwrap_or_default().to_string();
                sink::emit(self.sink.as_ref(), events::created(&created, &now()));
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
                let profile = methods::execution_profile(&|key: &str| env::var(key).ok());
                let child = Command::new(env::var_os("HERMES_BIN").unwrap_or("hermes".into()))
                    .args([
                        "chat",
                        "-q",
                        msg,
                        "--model",
                        self.row["model"].as_str().ok_or(ERR)?,
                        "--provider",
                        profile["provider"].as_str().unwrap_or_default(),
                        "--reasoning",
                        profile["reasoning"].as_str().unwrap_or_default(),
                        "--toolsets",
                        profile["toolsets"].as_str().unwrap_or_default(),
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
                self.messages.lock().unwrap().push(json!({"id":format!("{input}:user"),"role":"user","text":msg,"parts":[{"type":"text","text":msg}],"timestamp":chrono::Utc::now().to_rfc3339()}));
                let session = self.row["id"].as_str().unwrap_or_default().to_string();
                sink::emit(self.sink.as_ref(), events::started(&session, &now()));
                let (tx, rx) = oneshot::channel();
                self.row["status"] = json!("running");
                self.row["meta"]["inputId"] = json!(input);
                self.running = Some((
                    tx,
                    tokio::spawn(monitor(
                        child,
                        rx,
                        self.messages.clone(),
                        self.sink.clone(),
                        session,
                        input.to_owned(),
                    )),
                ));
                Ok(json!({"ok":true,"inputId":input}))
            }
        }
    }
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}

/// Watches one CLI job and emits its single terminal event, whatever ended it.
async fn monitor(
    child: Child,
    stop: oneshot::Receiver<()>,
    messages: Arc<Mutex<Vec<Value>>>,
    tx: Option<Tx>,
    session: String,
    input: String,
) -> &'static str {
    let reason = watch(child, stop, messages, tx.as_ref(), &session).await;
    sink::emit(tx.as_ref(), events::finished(&session, &input, reason, &now()));
    reason
}

async fn watch(
    mut child: Child,
    mut stop: oneshot::Receiver<()>,
    messages: Arc<Mutex<Vec<Value>>>,
    tx: Option<&Tx>,
    session: &str,
) -> &'static str {
    let mut out = BufReader::new(child.stdout.take().unwrap().take(1048576)).lines();
    let mut err = BufReader::new(child.stderr.take().unwrap().take(1048576)).lines();
    let (mut a, mut b) = (true, true);
    let mut pending = [false; 2];
    let wall = sleep(POLICY.wall);
    let silence = sleep(POLICY.silence);
    tokio::pin!(wall, silence);
    let reason = loop {
        let (event, line, stream) = tokio::select! {
            biased;
            _=&mut stop=>(Event::Cancel, None, "stdout"),
            _=&mut wall=>(Event::Wall, None, "stdout"),
            _=&mut silence=>(Event::Silence, None, "stdout"),
            r=out.next_line(),if a=>{a=matches!(r,Ok(Some(_))); let (e,l)=line_event(r); (e,l,"stdout")},
            r=err.next_line(),if b=>{b=matches!(r,Ok(Some(_))); let (e,l)=line_event(r); (e,l,"stderr")},
            r=child.wait(),if ready_to_wait(a,b)=>(Event::Exited(r.is_ok_and(|s|s.success())), None, "stdout"),
        };
        match transition(event) {
            Next::Kill(reason) => break reason,
            Next::Finish(reason) => return reason,
            Next::Continue => {
                let (next, text) = stream_preview(pending, stream, line.as_deref());
                pending = next;
                if let Some(text) = text {
                    silence.as_mut().reset(Instant::now() + POLICY.silence);
                    let mut msgs = messages.lock().unwrap();
                    let n = msgs.len();
                    if n < 200 {
                        msgs.push(json!({"id":format!("progress:{n}"),"role":"assistant","text":text,"parts":[{"type":"text","text":text}],"timestamp":chrono::Utc::now().to_rfc3339()}));
                        drop(msgs);
                        sink::emit(tx, events::output(session, stream, &now()));
                    }
                }
            }
        }
    };
    let signalled = if let Some(group) = process_group(child.id()) {
        // The unreaped leader pins this private process group until wait.
        unsafe { libc::kill(group, libc::SIGKILL) == 0 }
    } else {
        false
    };
    let status = child.wait().await.ok();
    after_reap(status.map(|s| (s.success(), s.signal())), signalled, reason)
}
fn line_event(line: std::io::Result<Option<String>>) -> (Event, Option<String>) {
    match line {
        Ok(Some(line)) => (Event::Line, Some(line)),
        Ok(None) => (Event::Closed, None),
        Err(_) => (Event::ReadError, None),
    }
}
#[test]
fn preview_masks_one_continuation() {
    let lines = ["credential=", "sample-one", "working"];
    let mut pending = false;
    let previews = lines.map(|line| {
        let (next, text) = preview_step(pending, line);
        pending = next;
        text
    });
    assert_eq!(
        previews.each_ref().map(|p| p.as_deref()),
        [Some("[redacted]"), Some("[redacted]"), Some("working")]
    );
}

#[test]
fn continuation_is_per_stream_and_ends_at_eof() {
    let masked = Some("[redacted]");
    let mut pending = [false; 2];
    for (stream, line, expected) in [
        ("stdout", Some("password:"), masked),
        ("stderr", Some("building"), Some("building")),
        ("stdout", Some(" \t"), None),
        ("stdout", Some("Initializing agent..."), None),
        ("stderr", Some("?key="), masked),
        ("stdout", Some("API\x1b[31mKey= "), masked),
        ("stderr", Some("sample-two"), masked),
        ("stderr", Some("done"), Some("done")),
        ("stdout", Some("sample-one"), masked),
        ("stderr", Some("&Signature="), masked),
        ("stdout", Some("working"), Some("working")),
        ("stderr", None, None),
    ] {
        let (next, text) = stream_preview(pending, stream, line);
        assert_eq!(text.as_deref(), expected, "{line:?}");
        pending = next;
    }
    assert_eq!(pending, [false; 2]);
    let (_, text) = stream_preview([false; 2], "stderr", Some("new job"));
    assert_eq!(text.as_deref(), Some("new job"));
}

#[test]
fn only_empty_introducers_arm_continuation() {
    let long = format!("{} Authorization: Be\x1b[0marer", "x".repeat(501));
    for line in [long.as_str(), "?signature=", "&key=", "token :", "secret="] {
        assert_eq!(preview_step(false, line), (true, Some("[redacted]".into())));
    }
    for line in [
        "credential=sample-one",
        "Bearer sample",
        "password: sample",
        "?key=value",
    ] {
        assert_eq!(
            preview_step(false, line),
            (false, Some("[redacted]".into()))
        );
    }
}

#[test]
fn preview_filters_ansi_before_matching_and_truncation() {
    for line in [
        "creden\x1b[31mtial=sentinel",
        "Be\x1b[0marer sentinel",
        "https://example.invalid/?k\x1b[1;32mey=sentinel",
        "https://example.invalid/?page=1&sig\x1b[mnature=sentinel",
        "cred\x1b[31ential=sentinel",
        "progress\x1b]sentinel",
        "Be\u{009b}31marer sentinel",
    ] {
        assert_eq!(preview(line).as_deref(), Some("[redacted]"));
    }
    let long = format!("{} cre\x1b[31mdential=sentinel", "é".repeat(501));
    assert_eq!(preview(&long).as_deref(), Some("[redacted]"));
    assert_eq!(
        preview("\x1b[32mworking\x1b[0m").as_deref(),
        Some("working")
    );
    assert_eq!(preview("ses\x1b[0msion_id=sentinel"), None);
}

#[test]
fn preview_filters_assignments_and_query_values() {
    for line in [
        "credential=sample-one",
        "CrEdEnTiAl : sample-two",
        "apikey=sample-three",
        "APIKey : sample-four",
        "https://example.invalid/?key=sample-five",
        "https://example.invalid/?page=1&KeY=sample-six",
        "https://example.invalid/?signature=sample-seven",
        "https://example.invalid/?page=1&SiGnAtUrE=sample-eight",
        "Bearer sample-nine",
    ] {
        assert_eq!(preview(line).as_deref(), Some("[redacted]"), "{line}");
    }
    let text = "credential and apikey help; key=value; signature verified";
    assert_eq!(preview(text).as_deref(), Some(text));
    assert_eq!(preview("Initializing agent..."), None);
    assert_eq!(preview("session_id=sample"), None);
    assert_eq!(preview(&"é".repeat(501)), Some("é".repeat(500)));
}

#[test]
fn line_events_preserve_data_and_errors() {
    for (input, expected, text) in [
        (Ok(Some("working".into())), "line", Some("working")),
        (Ok(None), "closed", None),
        (Err(std::io::Error::other("bad")), "error", None),
    ] {
        let (event, line) = line_event(input);
        assert_eq!(
            match event {
                Event::Line => "line",
                Event::Closed => "closed",
                Event::ReadError => "error",
                _ => unreachable!(),
            },
            expected
        );
        assert_eq!(line.as_deref(), text);
    }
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

#[test]
fn guarded_cancel_does_not_target_another_input() {
    let mut row = json!({"status":"running","meta":{"inputId":"current"}});
    assert!(runs_input(&row, "current"));
    assert!(!runs_input(&row, "old"));
    row["status"] = json!("stopped");
    assert!(!runs_input(&row, "current"));
}
