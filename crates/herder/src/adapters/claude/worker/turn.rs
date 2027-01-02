use super::*;
use crate::adapters::claude::own_limit;
use crate::application::account_names;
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
        let settings = signed_in().and_then(|file| fs::read(file).ok()).unwrap_or_default();
        if let Some(mail) = owner(&serde_json::from_slice(&settings).unwrap_or_default()) {
            account_names::remember("claude", [("claude:claude".to_owned(), mail)].into());
        }
    }
    Ok(())
}
/// Where Claude Code of this turn keeps whose login it uses.
fn signed_in() -> Option<PathBuf> {
    let home = env::var_os("CLAUDE_CONFIG_DIR").filter(|dir| !dir.is_empty()).or_else(|| env::var_os("HOME"))?;
    Some(PathBuf::from(home).join(".claude.json"))
}
fn owner(settings: &Value) -> Option<String> {
    account_names::email(settings["oauthAccount"]["emailAddress"].as_str()?)
}
#[test]
fn the_login_of_a_turn_names_its_owner() {
    assert_eq!(owner(&json!({"oauthAccount":{"emailAddress":"me@mail.example"}})).as_deref(), Some("me@mail.example"));
    assert_eq!(owner(&json!({"oauthAccount":{}})), None);
}

#[derive(Default, Debug, PartialEq)]
pub(in crate::adapters) enum Outcome {
    #[default]
    Unknown,
    Answer(String),
    AnswerWithModel { text: String, model: String },
    Quota(Option<i64>),
    Failed(String),
    /// The provider refused the account (401/403): retrying the same key repeats it.
    Auth(String),
    Stopped,
    /// Killed from outside before a result: the runner resumes the turn once.
    Cut,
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
        Outcome::Answer(_) | Outcome::AnswerWithModel { .. } if code != Some(0) && !killed => Outcome::Unknown,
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
    *outcome == Outcome::Unknown && crate::adapters::claude::native_questions::lost_jobs_report(v)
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

/// Pure: the CLI's words when the provider refused its sign-in, from the
/// assistant frame it makes up (`error: authentication_failed`) or the result
/// frame, which carries the HTTP status or only the words of the refusal.
fn refused_sign_in(v: &Value) -> Option<String> {
    let status = v["api_error_status"].as_i64().or(v["apiErrorStatus"].as_i64());
    let result = v["result"].as_str().unwrap_or_default();
    let refused = v["error"] == "authentication_failed"
        || (v["is_error"] == true
            && (matches!(status, Some(401 | 403))
                || result.starts_with("Failed to authenticate")
                || result.contains("API Error: 401")));
    let words = match v["type"].as_str()? {
        "result" => result.to_owned(),
        "assistant" => v["message"]["content"].as_array().map_or(String::new(), |parts| {
            parts.iter().filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join(" ")
        }),
        _ => return None,
    };
    let words = if words.trim().is_empty() { "401".into() } else { words };
    refused.then(|| words.chars().take(300).collect())
}

/// The failure a session keeps for a refused sign-in; `cause` is what readers go by.
fn sign_in_failure(words: &str) -> String {
    json!({"cause":"auth","message":format!("Claude Code sign-in refused: {words}")}).to_string()
}

/// Started in the home folder, leave out a foreign home profile as project settings.
fn skip_project_settings(cwd: &Path, home: Option<&Path>, config: Option<&Path>) -> bool {
    home == Some(cwd) && config != Some(cwd.join(".claude").as_path())
}

/// Claude Code resumes only a conversation it has written down. Existing
/// transcripts also cover sessions created before the marker was introduced.
fn resumable(seen: bool, transcript: bool) -> bool {
    // Existing transcripts predate the marker; they are still valid conversations.
    seen || transcript
}

#[test]
fn without_a_written_conversation_a_turn_starts_over() {
    for (seen, transcript, resume) in [
        (false, false, false), // cut before any output: the CLI never began
        (false, true, true),   // existing transcript is enough after an upgrade
        (true, false, true),   // the marker proves the CLI knows the conversation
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

/// The words the CLI gets: the message, or a nudge when a real conversation continues.
pub(in crate::adapters) fn prompt(row: &Value, fresh: bool) -> &str {
    if row["resumed"] == true && !fresh {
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
        crate::process::durable_turn::finish(child)?;
    }
    observed
}

/// Wait for the end or a stop, then clean up before publishing the turn result.
pub(in crate::adapters) fn supervise(child: &mut std::process::Child, stop: &Path) -> io::Result<std::process::ExitStatus> {
    let observed = loop {
        if stop.exists() {
            break Ok(());
        }
        match crate::process::child_exited_without_reap(child.id()) {
            Ok(false) => thread::sleep(Duration::from_millis(50)),
            Ok(true) => break Ok(()),
            Err(error) => break Err(error),
        }
    };
    let status = crate::process::durable_turn::finish(child)?;
    observed?;
    Ok(status)
}

pub(super) fn execute(dir: &Path, row: &mut Value, mode: &str, owner: Option<super::super::owner_ipc::ChildChannel>) -> io::Result<Outcome> {
    let info = &row["info"];
    let id = info["id"].as_str().unwrap();
    let cwd = PathBuf::from(info["cwd"].as_str().unwrap());
    let cwd = fs::canonicalize(&cwd).unwrap_or(cwd);
    // No frame of this session was ever read, or the transcript is gone:
    // Claude Code has no conversation to resume, so the turn starts it over.
    let fresh = !resumable(
        dir.join("seen").exists(),
        env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from).or_else(|| {
            env::var_os("HOME").map(|home| PathBuf::from(home).join(".claude"))
        }).is_some_and(|config| transcript_path(&config, &cwd.to_string_lossy(), id).exists()),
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
    let prompt = prompt(row, fresh).to_owned();
    if let Some(owner) = owner {
        let outcome = owned::drive(&mut child, stdout, owner, prompt, &session, &usage, &stop);
        // Only a CLI that exited on its own can supply a successful result.
        let by_itself = crate::process::child_exited_without_reap(child.id()).unwrap_or(false);
        let status = crate::process::durable_turn::finish(&mut child)?;
        return outcome.map(|result| match result {
            Outcome::Unknown | Outcome::Answer(_) if by_itself => ended(result, status),
            Outcome::Answer(_) => Outcome::Unknown,
            result => result,
        });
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

/// Pure: the status of a turn that ended without an answer, with its failure
/// written into the row.
fn settle(row: &mut Value, outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Auth(words) => {
            row["info"]["failure"] = json!(sign_in_failure(&words));
            "failed"
        }
        Outcome::Unknown if row["resumed"] == true => "failed",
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
            mark_unknown(row);
            "unknown"
        }
        Outcome::Answer(_) | Outcome::AnswerWithModel { .. } => "idle",
        Outcome::Stopped | Outcome::Cut => "stopped",
    }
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
    let model = match &outcome {
        Outcome::AnswerWithModel { model, .. } => Some(model.clone()),
        _ => None,
    };
    let status = match outcome {
        Outcome::Answer(text) | Outcome::AnswerWithModel { text, .. } => {
            let mut message = json!({"id":uuid()?,"sessionId":row["info"]["id"],"role":"assistant","text":text,"timestamp":at,"endTurn":true,"completionStatus":"finished_successfully"});
            if let Some(model) = model {
                message["observedModel"] = json!({
                    "harness": row["info"]["harness"], "model": model
                });
            }
            row["messages"].as_array_mut().unwrap().push(message);
            row["info"]["event"] = json!("completed");
            "idle"
        }
        other => settle(&mut row, other),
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
fn a_refused_account_is_an_auth_failure() {
    let words = "Failed to authenticate. API Error: 401 Invalid API key";
    for (line, expected) in [
        (json!({"type":"result","subtype":"success","is_error":true,"result":words}), Outcome::Auth(words.into())),
        (json!({"type":"result","subtype":"success","is_error":true,"api_error_status":401,"result":"x"}), Outcome::Auth("x".into())),
        (json!({"type":"result","subtype":"success","is_error":true,"api_error_status":403,"result":"y"}), Outcome::Auth("y".into())),
        (json!({"type":"assistant","error":"authentication_failed","message":{"content":[{"type":"text","text":words}]}}), Outcome::Auth(words.into())),
        (json!({"type":"result","subtype":"success","is_error":true,"api_error_status":500,"result":"z"}), Outcome::Unknown),
        (json!({"type":"result","subtype":"success","result":"API Error: 401 is a fine topic"}), Outcome::Answer("API Error: 401 is a fine topic".into())),
    ] {
        assert_eq!(event(Outcome::Unknown, &line, "s"), expected, "{line}");
    }
    // A failed exit keeps the refusal; it is not resumed as a cut turn.
    assert_eq!(outcome(Outcome::Auth("a".into()), Some(1), None), Outcome::Auth("a".into()));
    let mut row = json!({"info":{"status":"running"},"messages":[]});
    assert_eq!(settle(&mut row, Outcome::Auth(words.into())), "failed");
    let failure: Value = serde_json::from_str(row["info"]["failure"].as_str().unwrap()).unwrap();
    assert_eq!(failure["cause"], "auth");
    assert_eq!(failure["message"], format!("Claude Code sign-in refused: {words}"));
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
    let result = owned::drive(&mut child,stdout,channel,"fixture prompt".into(),"fixture-session",
        &dir.path().join("usage"),&dir.path().join("stop"));
    // The test process is shared; do not make it the subreaper for this fixture.
    let by_itself = crate::process::child_exited_without_reap(child.id()).unwrap();
    let _ = child.kill();
    let status = child.wait().unwrap();
    assert!(by_itself);
    assert_eq!(ended(result.unwrap(), status), Outcome::Answer("fixture answer".into()));
}
