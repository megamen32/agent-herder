use super::*;
use crate::adapters::claude::own_limit;
use std::os::unix::process::ExitStatusExt;
pub(super) mod owned;
use std::{
    io::{BufRead, BufReader},
    time::Duration,
};

fn cache() -> Option<PathBuf> {
    Some(PathBuf::from(env::var_os("HOME")?).join(".cache/agent-herder/claude-limit.json"))
}
pub(in crate::adapters) fn cached_plan(router: Option<Value>) -> Option<Value> {
    let cached = cache().and_then(|path| {
        let file = File::open(path).ok()?;
        let modified = file.metadata().ok()?.modified().ok()?;
        let mut plan: Value = serde_json::from_reader(file).ok()?;
        plan["observed_ms"] =
            json!(chrono::DateTime::<chrono::Utc>::from(modified).timestamp_millis());
        fresh_plan(plan, chrono::Utc::now().timestamp())
    });
    newest([router, cached])
}

fn newest(plans: [Option<Value>; 2]) -> Option<Value> {
    plans
        .into_iter()
        .flatten()
        .filter(|p| p["windows"].as_array().is_some_and(|w| !w.is_empty()))
        .max_by_key(|p| p["observed_ms"].as_i64())
}

#[test]
fn latest_usable_reading_wins() {
    let row = |time| Some(json!({"observed_ms":time,"windows":[{"window":"weekly"}]}));
    for pair in [[row(1), row(2)], [row(2), row(1)], [row(2), None]] {
        assert_eq!(newest(pair), row(2));
    }
}

fn fresh_plan(mut plan: Value, now: i64) -> Option<Value> {
    let windows = plan["windows"].as_array_mut()?;
    windows.retain_mut(|w| {
        let Some(reset) = w["reset_at"].as_i64().filter(|r| *r <= now) else {
            return true;
        };
        if w["window"] != "weekly" {
            return false;
        }
        let week = 604_800;
        w["reset_at"] = json!(now + week - (now - reset) % week);
        w["used_percent"] = json!(0);
        w["estimated"] = json!(true);
        true
    });
    (!windows.is_empty()).then_some(plan)
}

fn plan(line: &str) -> Option<Value> {
    let usage = crate::adapters::limit_resets::usage::claude(line).ok()?;
    let windows: Vec<_> = [("session", usage.session), ("weekly", usage.weekly)]
        .into_iter()
        .filter_map(|(name, meter)| {
            let meter = meter?;
            Some(json!({"window":name,"used_percent":meter.used,"reset_at":meter.resets_at_ms.map(|t|t/1000)}))
        }).collect();
    Some(json!({"provider":"claude","windows":windows}))
}
fn publish(line: &str) -> io::Result<()> {
    if let (Some(path), Some(value)) = (cache(), plan(line)) {
        let mut value = value;
        fs::create_dir_all(path.parent().unwrap())?;
        atomic(&path, &value)?;
    }
    Ok(())
}

#[derive(Default, Debug, PartialEq)]
pub(in crate::adapters) enum Outcome {
    #[default]
    Unknown,
    Answer(String),
    Quota(Option<i64>),
    Failed(String),
    Stopped,
    /// Killed from outside before a result: the runner resumes the turn once.
    Cut,
    /// The API refused the sign-in (401): the words of the CLI.
    Auth(String),
}

pub(in crate::adapters) fn ended(result: Outcome, status: std::process::ExitStatus) -> Outcome {
    outcome(result, status.code(), status.signal())
}

/// Only a kill cuts a turn. A crash stays unknown: resuming could repeat it.
fn outcome(result: Outcome, code: Option<i32>, signal: Option<i32>) -> Outcome {
    let killed = [libc::SIGHUP, libc::SIGINT, libc::SIGKILL, libc::SIGTERM].map(Some);
    let killed = killed.contains(&signal.or(code.map(|code| code - 128)));
    match result {
        Outcome::Unknown if killed => Outcome::Cut,
        Outcome::Answer(_) if code != Some(0) && !killed => Outcome::Unknown,
        result => result,
    }
}

#[test]
fn a_killed_cli_is_cut_and_a_crashed_one_unknown() {
    let answer = || Outcome::Answer("ok".into());
    for (result, code, signal, expected) in [
        (answer(), Some(0), None, answer()),
        (answer(), Some(1), None, Outcome::Unknown),
        (answer(), None, Some(15), answer()),
        (Outcome::Unknown, Some(0), None, Outcome::Unknown),
        (Outcome::Unknown, Some(2), None, Outcome::Unknown),
        (Outcome::Unknown, Some(143), None, Outcome::Cut),
        (Outcome::Unknown, None, Some(9), Outcome::Cut),
        (Outcome::Unknown, None, Some(libc::SIGSEGV), Outcome::Unknown),
        (Outcome::Unknown, Some(139), None, Outcome::Unknown),
        (Outcome::Quota(None), Some(143), None, Outcome::Quota(None)),
    ] {
        assert_eq!(outcome(result, code, signal), expected);
    }
}

/// A CLI that lost background jobs with its former process first reports them,
/// as an empty turn of its own. The answer to our prompt comes after it.
fn only_lost_jobs(outcome: &Outcome, v: &Value) -> bool {
    *outcome == Outcome::Unknown && v["origin"]["kind"] == "task-notification"
}

#[test]
fn a_report_of_lost_jobs_is_not_the_end_of_our_turn() {
    // Frame of Claude Code 2.1.333, resumed after a kill with a background command.
    let lost = json!({"type":"result","subtype":"success","is_error":false,"num_turns":0,"result":"",
        "modelUsage":{},"origin":{"kind":"task-notification"}});
    let ours = json!({"type":"result","subtype":"success","result":"","modelUsage":{"opus":{}}});
    for (outcome, frame, expected) in [
        (Outcome::Unknown, &lost, true),
        (Outcome::Answer("ok".into()), &lost, false),
        (Outcome::Quota(None), &lost, false),
        (Outcome::Unknown, &ours, false),
    ] {
        assert_eq!(only_lost_jobs(&outcome, frame), expected);
    }
}

fn event(previous: Outcome, v: &Value, id: &str) -> Outcome {
    if v["session_id"].as_str().is_some_and(|s| s != id)
        || matches!(previous, Outcome::Quota(_) | Outcome::Auth(_))
    {
        return previous;
    }
    if let Some(words) = refused_sign_in(v) {
        return Outcome::Auth(words);
    }
    match v["type"].as_str() {
        Some("rate_limit_event") if v["rate_limit_info"]["status"] == "rejected" => {
            Outcome::Quota(v["rate_limit_info"]["resetsAt"].as_i64())
        }
        Some("result") if v["subtype"] == "success" && v["is_error"] != true => v["result"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map_or(Outcome::Unknown, |s| Outcome::Answer(s.into())),
        Some("result") => Outcome::Unknown,
        _ => previous,
    }
}

/// The words of the CLI when the API refused its sign-in, from the assistant
/// frame it makes up (`error: authentication_failed`) or the result frame.
fn refused_sign_in(v: &Value) -> Option<String> {
    let refused = v["api_error_status"] == 401 || v["error"] == "authentication_failed";
    let words = match v["type"].as_str() {
        Some("result") => v["result"].as_str().map(str::to_owned),
        Some("assistant") => v["message"]["content"].as_array().map(|parts| {
            parts.iter().filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join(" ")
        }),
        _ => None,
    };
    refused.then(|| words.filter(|w| !w.trim().is_empty()).unwrap_or_else(|| "401".into()))
}

#[test]
fn a_refused_key_is_a_failed_sign_in_with_the_words_of_the_cli() {
    let said = "Invalid API key · Fix external API key";
    let assistant = json!({"type":"assistant","error":"authentication_failed","api_error_status":401,
        "message":{"content":[{"type":"text","text":said}]}});
    let result = json!({"type":"result","subtype":"success","is_error":true,"api_error_status":401,"result":said});
    let bare = json!({"type":"result","subtype":"success","is_error":true,"api_error_status":401});
    let ok = json!({"type":"result","subtype":"success","is_error":false,"result":"ok"});
    for (frame, expected) in [
        (&assistant, Some(said)),
        (&result, Some(said)),
        (&bare, Some("401")),
        (&ok, None),
    ] {
        assert_eq!(refused_sign_in(frame).as_deref(), expected);
    }
    let after = event(Outcome::Unknown, &assistant, "s");
    assert_eq!(event(after, &ok, "s"), Outcome::Auth(said.into()));
    let failure: Value = serde_json::from_str(&sign_in_failure(said)).unwrap();
    assert_eq!(failure["kind"], "auth");
    assert_eq!(failure["message"], format!("auth: Claude Code sign-in refused: {said}"));
}

/// The failure a session keeps for a refused sign-in.
fn sign_in_failure(words: &str) -> String {
    json!({"kind":"auth","message":format!("auth: Claude Code sign-in refused: {words}")}).to_string()
}

/// Started in the home folder, Claude Code reads `<home>/.claude` as project
/// settings. Unless that is the worker's own config, it is the profile of
/// another setup (its env can point at another gateway): leave it out.
fn skip_project_settings(cwd: &Path, home: Option<&Path>, config: Option<&Path>) -> bool {
    home == Some(cwd) && config != Some(cwd.join(".claude").as_path())
}

#[test]
fn only_a_foreign_home_profile_is_left_out() {
    let (home, rc2, own) = (Path::new("/h"), Path::new("/h/.claude-rc2"), Path::new("/h/.claude"));
    for (cwd, config, skip) in [
        ("/h", Some(rc2), true),     // the home profile belongs to another setup
        ("/h", None, true),          // no own config named: still not ours
        ("/h", Some(own), false),    // the worker's own config: read it
        ("/h/repo", Some(rc2), false), // a repository keeps its project settings
    ] {
        assert_eq!(skip_project_settings(Path::new(cwd), Some(home), config), skip, "{cwd}");
    }
    assert!(!skip_project_settings(Path::new("/h"), None, Some(rc2)));
}

/// Claude Code resumes only a conversation it has written down: without a
/// frame of this session or the transcript file there is nothing to continue,
/// and the turn starts the conversation over under the same id.
fn resumable(seen: bool, transcript: bool) -> bool {
    seen && transcript
}

#[test]
fn without_a_written_conversation_a_turn_starts_over() {
    for (seen, transcript, resume) in [
        (false, false, false), // cut before any output: the CLI never began
        (false, true, false),  // transcript the runner never saw a frame of
        (true, false, false),  // frames seen, transcript gone: nothing to read
        (true, true, true),    // a conversation to continue
    ] {
        assert_eq!(resumable(seen, transcript), resume);
    }
}

/// Where Claude Code keeps a conversation: <config>/projects/<cwd, / and . as ->/<id>.jsonl.
fn transcript_path(config: &Path, cwd: &str, id: &str) -> PathBuf {
    config.join("projects").join(cwd.replace(['/', '.'], "-")).join(format!("{id}.jsonl"))
}

#[test]
fn the_transcript_lives_under_the_slashed_cwd() {
    assert_eq!(
        transcript_path(Path::new("/cfg"), "/home/w/.proj", "s1"),
        Path::new("/cfg/projects/-home-w--proj/s1.jsonl")
    );
}

fn observe_frame(line: &str, v: &Value, session: &str, usage: &Path) {
    // A frame naming this session proves the CLI knows the conversation.
    if v["session_id"].as_str() == Some(session)
        && let Some(dir) = usage.parent()
        && let Ok(seen) = dir.join("seen").try_exists()
        && !seen
    {
        let _ = File::create(dir.join("seen"));
    }
    if v["type"] == "rate_limit_event" {
        let _ = publish(line);
    }
    if matches!(v["type"].as_str(), Some("assistant" | "result"))
        && v["session_id"].as_str().is_none_or(|s| s == session)
        && let Ok(mut file) = File::options().append(true).create(true).open(usage)
    {
        let m = &v["message"];
        let mut models = v["modelUsage"].clone();
        for (_, u) in models.as_object_mut().into_iter().flatten() {
            if let Some(fields) = u.as_object_mut() {
                fields.retain(|k,v| v.is_number() && (k.ends_with("Tokens") || k == "costUSD"));
            }
        }
        let record = json!({"timestamp":now(),"type":v["type"],"message":{"model":m["model"],"id":m["id"]},
            "isSidechain":!v["parent_tool_use_id"].is_null(),"modelUsage":models});
        let _ = writeln!(file, "{record}");
    }
}

/// The words the CLI gets: the message, or a nudge when the turn was cut.
pub(in crate::adapters) fn prompt(row: &Value) -> &str {
    if row["resumed"] == true {
        "Your turn was cut off by a Herder restart. Continue where you left off."
    } else {
        row["messages"].as_array().unwrap().last().unwrap()["text"].as_str().unwrap()
    }
}

/// Record the CLI before giving it work: the helper can die first.
pub(in crate::adapters) fn record_process(dir: &Path, row: &Value, child: &mut std::process::Child) -> io::Result<()> {
    let mut running = row.clone();
    let observed=crate::process::capture_process(child.id(),"local").and_then(|identity|{
        running["process"]=json!(identity);
        atomic(&dir.join("session"),&running)
    });
    if observed.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    observed
}

/// Wait for the end or a stop, then take the CLI's whole process group down.
pub(in crate::adapters) fn supervise(child: &mut std::process::Child, stop: &Path) -> io::Result<std::process::ExitStatus> {
    while !stop.exists() && !crate::process::child_exited_without_reap(child.id())? {
        thread::sleep(Duration::from_millis(50));
    }
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
    child.wait()
}

pub(super) fn execute(dir: &Path, row: &mut Value, mode: &str, owner: Option<super::super::owner_ipc::ChildChannel>) -> io::Result<Outcome> {
    let info = &row["info"];
    let id = info["id"].as_str().unwrap();
    let messages = row["messages"].as_array().unwrap();
    // No frame of this session was ever read, or the transcript is gone:
    // Claude Code has no conversation to resume, so the turn starts it over.
    let fresh = !resumable(
        dir.join("seen").exists(),
        env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from).or_else(|| {
            env::var_os("HOME").map(|home| PathBuf::from(home).join(".claude"))
        }).is_some_and(|config| {
            transcript_path(&config, info["cwd"].as_str().unwrap(), id).exists()
        }),
    );
    let stop = dir.join(format!("stop-{}", row["turn"].as_str().unwrap()));
    if stop.exists() {
        return Ok(Outcome::Stopped);
    }
    let now_ms = chrono::Utc::now().timestamp_millis();
    // Work that has begun goes on; a new turn is refused as the provider would do it.
    let held = own_limit::read(now_ms).filter(|_| row["resumed"] != true).and_then(|own| {
        own_limit::reached(own, &own_limit::of_plan(&cached_plan(None)?), now_ms)
    });
    if let Some((_, _, reset)) = held {
        return Ok(Outcome::Quota(Some(reset / 1000)));
    }
    let mut command = Command::new(env::var_os("CLAUDE_BIN").unwrap_or_else(|| "claude".into()));
    crate::child_env::strip_owner_credentials(&mut command);
    for key in [
        TASK,
        super::super::owner_binding::OWNER_BINDING_ENV,
        "HERDER_CLAUDE_QUESTION_IPC_FD",
        super::super::owner_ipc::GENERATION_ENV,
        "ANTHROPIC_BASE_URL",
        "ANTHROPIC_AUTH_TOKEN",
        "ANTHROPIC_API_KEY",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "CLAUDE_CODE_USE_BEDROCK",
        "CLAUDE_CODE_USE_VERTEX",
        "CLAUDE_CODE_USE_FOUNDRY",
    ] {
        command.env_remove(key);
    }
    if owner.is_some() {
        command.args(["--input-format","stream-json","--permission-prompt-tool","stdio"]);
    }
    let real = |path: PathBuf| fs::canonicalize(&path).unwrap_or(path);
    if skip_project_settings(
        &real(PathBuf::from(info["cwd"].as_str().unwrap())),
        env::var_os("HOME").map(|home| real(home.into())).as_deref(),
        env::var_os("CLAUDE_CONFIG_DIR").map(|config| real(config.into())).as_deref(),
    ) {
        command.args(["--setting-sources", "user,local"]);
    }
    let mut child = command
        .current_dir(info["cwd"].as_str().unwrap())
        .args([
            "-p",
            "--verbose",
            "--output-format",
            "stream-json",
            "--model",
            info["model"].as_str().unwrap(),
            "--permission-mode",
            mode,
            if fresh {
                "--session-id"
            } else {
                "--resume"
            },
            id,
            "--strict-mcp-config",
            "--allowedTools",
            "Read",
            "Glob",
            "Grep",
            "Edit",
            "Write",
            "Bash",
        ])
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    record_process(dir, row, &mut child)?;
    let stdout = child.stdout.take().unwrap();
    let session = id.to_owned();
    let usage = dir.join("usage.jsonl");
    let prompt = if row["resumed"] == true && !fresh {
        prompt(row)
    } else {
        messages.last().unwrap()["text"].as_str().unwrap()
    }.to_owned();
    if let Some(owner) = owner {
        return owned::drive(child, stdout, owner, prompt, &session, &usage, &stop);
    }
    let reader = thread::spawn(move || {
        let mut outcome = Outcome::Unknown;
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let Ok(v) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            observe_frame(&line, &v, &session, &usage);
            outcome = event(outcome, &v, &session);
            if v["type"] == "result"
                && v["session_id"].as_str().is_none_or(|s| s == session)
                && !only_lost_jobs(&outcome, &v)
            {
                break;
            }
        }
        outcome
    });
    let mut input = child.stdin.take().unwrap();
    thread::spawn(move || {
        let _ = input.write_all(prompt.as_bytes());
    });
    let status = supervise(&mut child, &stop)?;
    // A detached descendant may still hold the pipe after a crash.
    let deadline = std::time::Instant::now() + Duration::from_secs(1);
    while !reader.is_finished() && !stop.exists() {
        if std::time::Instant::now() >= deadline {
            return Ok(Outcome::Unknown);
        }
        thread::sleep(Duration::from_millis(20));
    }
    if stop.exists() {
        return Ok(Outcome::Stopped);
    }
    let result = reader.join().unwrap_or_default();
    Ok(ended(result, status))
}

type Execute = fn(&Path, &mut Value, &str, Option<super::super::owner_ipc::ChildChannel>) -> io::Result<Outcome>;
pub(super) fn run(execute: Execute, dir: &Path, mode: &str, owner: Option<super::super::owner_ipc::ChildChannel>) -> io::Result<()> {
    let mut row = read(dir)?;
    if row["info"]["status"] != "running" {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let outcome = execute(dir, &mut row, mode, owner).unwrap_or_default();
    if outcome == Outcome::Cut {
        // The session stays running with a dead process: recovery takes it from here.
        return Ok(());
    }
    let at = now();
    let status = match outcome {
        Outcome::Answer(text) => {
            let message = json!({"id":uuid()?,"sessionId":row["info"]["id"],"role":"assistant","text":text,"timestamp":at,"endTurn":true,"completionStatus":"finished_successfully"});
            row["messages"].as_array_mut().unwrap().push(message);
            row["info"]["event"] = json!("completed");
            "idle"
        }
        Outcome::Auth(words) => {
            row["info"]["failure"] = json!(sign_in_failure(&words));
            "failed"
        }
        Outcome::Unknown | Outcome::Quota(_) if row["resumed"] == true => "failed",
        Outcome::Quota(reset) => {
            row["info"]["failure"] =
                json!(json!({"message":"quota exhausted","resetsAt":reset}).to_string());
            "failed"
        }
        Outcome::Failed(text) => {
            row["info"]["failure"] = json!(text);
            "failed"
        }
        Outcome::Unknown => {
            mark_unknown(&mut row);
            "unknown"
        }
        Outcome::Stopped | Outcome::Cut => "stopped",
    };
    row["info"]["lastActivity"] = json!(at);
    row["info"]["nativeLastTurn"]["status"] = json!(match status {
        "idle" => "completed",
        "stopped" => "interrupted",
        other => other,
    });
    row["info"]["status"] = json!(status);
    atomic(&dir.join("session"), &row)
}

#[test]
fn weekly_reset_rolls_forward() {
    for (now, next) in [(10, 604810), (604811, 1209610)] {
        let plan = json!({"windows":[{"window":"weekly","used_percent":100,"reset_at":10}]});
        let current = fresh_plan(plan, now).unwrap();
        let week = &current["windows"][0];
        assert_eq!(week["reset_at"], next);
        assert_eq!(week["used_percent"], 0);
        assert_eq!(week["estimated"], true);
    }
}

#[test]
fn expired_windows_are_unknown() {
    let plan = json!({"windows":[{"reset_at":10},{"reset_at":20}]});
    for (now, count) in [(9, 2), (10, 1), (21, 0)] {
        let current = fresh_plan(plan.clone(), now);
        assert_eq!(
            current.map_or(0, |p| p["windows"].as_array().unwrap().len()),
            count
        );
    }
    assert!(fresh_plan(plan, 20).is_none());
}

#[test]
fn streamed_results() {
    for (line, expected) in [
        (json!({"type":"assistant"}), Outcome::Unknown),
        (
            json!({"type":"result","subtype":"success","result":"ok"}),
            Outcome::Answer("ok".into()),
        ),
        (
            json!({"type":"result","subtype":"success","result":"other","session_id":"x"}),
            Outcome::Unknown,
        ),
        (
            json!({"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":42}}),
            Outcome::Quota(Some(42)),
        ),
    ] {
        assert_eq!(event(Outcome::Unknown, &line, "s"), expected);
    }
    let line = json!({"type":"rate_limit_event","rate_limit_info":{"rateLimitType":"seven_day","utilization":0.25,"resetsAt":42}});
    assert_eq!(
        plan(&line.to_string()).unwrap()["windows"][0],
        json!({"window":"weekly","used_percent":25.0,"reset_at":42})
    );
}


#[cfg(test)]
pub(in crate::adapters::claude) fn verify_native_actor_fixture(channel:super::super::owner_ipc::ChildChannel) {
    let dir=tempfile::tempdir().unwrap();
    let script=super::super::native_stream::tests::SCRIPT.replace("fixture-connection","fixture-generation");
    let mut child=Command::new("python3").args(["-u","-c",&script]).process_group(0)
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn().unwrap();
    let stdout=child.stdout.take().unwrap();
    assert_eq!(owned::drive(child,stdout,channel,"fixture prompt".into(),"fixture-session",
        &dir.path().join("usage"),&dir.path().join("stop")).unwrap(),
        Outcome::Answer("fixture answer".into()));
}
