//! The effects of a chat that works through commands it writes (`application::text_commands`): the runtime settings,
//! the run of a block through herder's GPT Admin connection, and the ledger of blocks on disk. The decisions are pure and
//! live in the shared module; here are only the edges.

use crate::application::text_commands::{ask::Target, checks, ledger::Record, pace::Pace, sent::Awaited, turn::RememberedAsk, wrap};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// How long one wait for a durable task lasts, in milliseconds: a run over it is waited for again, never started again.
const WAIT_MS: u64 = 20_000;
/// How long the host lets one block run, in seconds.
const RUN_LIMIT_S: u64 = 3_600;
/// The host stops a read of the checks when the runner stops waiting for it: no task outlives its read.
const READ_LIMIT_S: u64 = WAIT_MS / 1000;

/// The runtime settings, from the environment of the runner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Settings {
    /// The user the host runs a block as; the user of GPT Admin's own choice when unset.
    pub run_as_user: Option<String>,
    pub pace: Pace,
    /// A local command that stands for the host (`<command> <host> <script>`): only for the stand of herder.
    pub local_shell: Option<PathBuf>,
    /// How long a chat waits on the same last message before its tab is loaded again, in seconds (`stall`).
    pub stall_s: u64,
    /// How long a block may run, in seconds, when not `wrap::LIMIT_S`: only the stand makes it short.
    pub block_limit_s: Option<u64>,
}

/// Pure: the settings from the values of `AGENT_HERDER_TEXT_RUN_*`.
pub(crate) fn settings_from(lookup: impl Fn(&str) -> Option<String>) -> Settings {
    let number = |name: &str| lookup(name).and_then(|value| value.trim().parse().ok());
    let default = Pace::default();
    Settings {
        run_as_user: lookup("AGENT_HERDER_TEXT_RUN_USER").filter(|user| !user.trim().is_empty()),
        pace: Pace {
            gap_s: number("AGENT_HERDER_TEXT_RUN_GAP_S").unwrap_or(default.gap_s),
            per_hour: number("AGENT_HERDER_TEXT_RUN_PER_HOUR").map_or(default.per_hour, |n: u64| n as usize),
        },
        local_shell: lookup("AGENT_HERDER_TEXT_RUN_LOCAL_SHELL").map(PathBuf::from).filter(|path| path.is_absolute()),
        stall_s: number("AGENT_HERDER_TEXT_RUN_STALL_S").filter(|s: &u64| *s > 0).unwrap_or(crate::application::text_commands::stall::FIRST_S),
        block_limit_s: number("AGENT_HERDER_TEXT_RUN_BLOCK_LIMIT_S").filter(|&s: &u64| s > 0),
    }
}

pub(crate) fn settings() -> Settings {
    settings_from(|name| std::env::var(name).ok())
}

/// What one run of the script told: the durable task, when the host named one, and the reply of `shell_exec`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Reply {
    pub task: Option<String>,
    pub exit: Option<i64>,
    pub stdout: String,
    pub stderr: String,
    /// The task still runs.
    pub running: bool,
}

/// Pure: the reply out of what the hub returned for the code of `start_code`/`read_code`.
pub(crate) fn reply_of(value: &Value) -> Option<Reply> {
    let row = [value, &value["result"], &value["value"]].into_iter().find(|row| row.get("task_id").is_some())?;
    let task = row["task_id"].as_str().map(str::to_owned);
    let out = &row["out"];
    if out.is_null() {
        return Some(Reply { task, running: true, ..Reply::default() });
    }
    let text = |key: &str| out[key].as_str().unwrap_or_default().to_owned();
    Some(Reply { task, exit: out["exit_code"].as_i64(), stdout: text("stdout"), stderr: text("stderr"), running: false })
}

fn shell_args(settings: &Settings, script: &str, limit_s: u64) -> Value {
    let mut args = json!({"cmd": script, "timeout": limit_s});
    if let Some(user) = &settings.run_as_user {
        args["run_as_user"] = json!(user);
    }
    args
}

/// Pure: the hub code that starts `shell_exec` as a durable task, or reads the task `task`, and waits for it a while.
pub(crate) fn hub_code(settings: &Settings, target: &Target, script: &str, task: Option<&str>, limit_s: u64) -> String {
    let start = format!(
        "const t=await mcp.tasks.start({},'shell_exec',{});id=t.taskId||t.id||(t.task&&t.task.taskId);",
        json!(format!("shell:{}", target.host)),
        shell_args(settings, script, limit_s)
    );
    let begin = match task {
        Some(task) => format!("let id={};", json!(task)),
        None => format!("let id=null;{start}"),
    };
    format!(
        "{begin}const w=await mcp.tasks.wait(id,{{timeout_ms:{WAIT_MS}}});\
return {{task_id:id,out:(w&&w.result)||null}};"
    )
}

/// Runs the script of a block on its host, or reads the task that runs it. A block the host already ran is only read: the
/// script itself keeps it to one run (`wrap::script`).
pub(crate) async fn run(settings: &Settings, target: &Target, script: &str, task: Option<&str>) -> Result<Reply, String> {
    run_within(settings, target, script, task, RUN_LIMIT_S).await
}

async fn run_within(settings: &Settings, target: &Target, script: &str, task: Option<&str>, limit_s: u64) -> Result<Reply, String> {
    let limited = settings.block_limit_s.map(|limit_s| wrap::limited(script, limit_s));
    let script = limited.as_deref().unwrap_or(script);
    if let Some(local) = &settings.local_shell {
        return run_locally(local, target, script).await;
    }
    let link = crate::application::fleet::relay::Relay::link();
    let relay = link.relay()?;
    let read = relay.exec_code(hub_code(settings, target, script, task, limit_s)).await;
    match read {
        Ok(value) => reply_of(&value).ok_or_else(|| "the hub's answer has no task".to_owned()),
        // A task the hub no longer knows: the same script reads the outcome on the host by the block's key.
        Err(_) if task.is_some() => {
            let value = relay
                .call(&format!("shell:{}", target.host), "shell_exec", shell_args(settings, script, limit_s))
                .await
                .map_err(str::to_owned)?;
            reply_of(&json!({"task_id": task, "out": value})).ok_or_else(|| "no reply".to_owned())
        }
        Err(failure) => Err(failure.code().to_owned()),
    }
}

/// Reads the head of a pull request on the host of the chat, the way its blocks run: with the `gh` of the user there, for
/// the runner itself has no GitHub login.
pub(crate) async fn read_checks(settings: &Settings, target: &Target, url: &str) -> Result<Value, String> {
    // shortcut: the answer of gh travels through the relay's 64 KB like the output of a block; a PR with some 200 checks
    // is told as unreadable after five reads, never shown green — project the rollup on the host when such a PR is waited for.
    reading_of(&run_within(settings, target, &checks::read_command(url), None, READ_LIMIT_S).await?)
}

/// Pure: the rollup out of what the host answered to `checks::read_command`.
pub(crate) fn reading_of(reply: &Reply) -> Result<Value, String> {
    if reply.running {
        return Err(format!("the host did not answer within {} s", WAIT_MS / 1000));
    }
    checks::read_of(reply.exit, &reply.stdout, &reply.stderr)
}

async fn run_locally(command: &Path, target: &Target, script: &str) -> Result<Reply, String> {
    let output = tokio::process::Command::new(command)
        .arg(&target.host)
        .arg(script)
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|error| error.to_string())?;
    Ok(Reply {
        task: None,
        exit: output.status.code().map(i64::from),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        running: false,
    })
}

/// What the runner keeps for its chats over a restart: each block by the id of its answer, and when messages went.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Ledger {
    /// Remote chat -> (session id, last useful read or initial send in Unix seconds).
    #[serde(default)]
    pub working: BTreeMap<String, (String, u64)>,
    #[serde(default)]
    pub asks: BTreeMap<String, RememberedAsk>,
    /// Remote chat -> the message herder sent into it that no page of it has shown yet (`sent`).
    #[serde(default)]
    pub sent: BTreeMap<String, Awaited>,
    pub blocks: BTreeMap<String, Record>,
    /// Pending PR checks, by remote chat. A finished wait uses the normal result records in `blocks`.
    #[serde(default)]
    pub checks: BTreeMap<String, crate::application::text_commands::checks::Wait>,
    /// The ids of answers that were reminded.
    #[serde(default)]
    pub reminded: Vec<String>,
    /// When herder's own messages went, in seconds.
    #[serde(default)]
    pub sent_s: Vec<u64>,
    /// Why sending stopped, when the site stopped it (`captcha`, `site_limit`), and when, in seconds.
    #[serde(default)]
    pub stopped: Option<(String, u64)>,
}

impl Ledger {
    pub(crate) fn expired(read_s: u64, now: u64) -> bool {
        now.saturating_sub(read_s) >= 86_400
    }

    pub(crate) fn expire(&mut self, now: u64) {
        self.working.retain(|chat, (_, at)| self.checks.contains_key(chat) || !Self::expired(*at, now));
        // A chat that is no longer worked on waits for no message either.
        let working = &self.working;
        self.sent.retain(|chat, _| working.contains_key(chat));
    }

    /// Pure: forgets what no longer matters: sends older than an hour.
    pub(crate) fn trimmed(mut self, now_s: u64) -> Self {
        self.sent_s.retain(|at| now_s < at + 3600);
        self
    }
}

pub(crate) fn ledger_path(home: &Path, provider: &str, scope: &str) -> PathBuf {
    home.join(".local/state/agent-herder/text-runs").join(format!("{provider}-{}.json", wrap::key(scope)))
}

pub(crate) fn load(path: &Path) -> Ledger {
    std::fs::read(path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

/// Written whole and renamed into place, so a crash leaves the old ledger or the new one.
pub(crate) fn save(path: &Path, ledger: &Ledger) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let dir = path.parent().ok_or_else(|| std::io::Error::other("no folder"))?;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let temporary = path.with_extension(format!("tmp-{}", std::process::id()));
    let mut file = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&temporary)?;
    std::io::Write::write_all(&mut file, &serde_json::to_vec(ledger).map_err(std::io::Error::other)?)?;
    file.sync_all()?;
    std::fs::rename(temporary, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_the_settings_come_from_the_environment() {
        let values = |pairs: &'static [(&'static str, &'static str)]| move |name: &str| pairs.iter().find(|(k, _)| *k == name).map(|(_, v)| (*v).to_owned());
        assert_eq!(settings_from(values(&[])), Settings { run_as_user: None, pace: Pace::default(), local_shell: None, stall_s: 60, block_limit_s: None });
        let set = settings_from(values(&[
            ("AGENT_HERDER_TEXT_RUN_USER", "roomhacker"),
            ("AGENT_HERDER_TEXT_RUN_GAP_S", "7"),
            ("AGENT_HERDER_TEXT_RUN_PER_HOUR", "30"),
            ("AGENT_HERDER_TEXT_RUN_LOCAL_SHELL", "relative/shell"),
            ("AGENT_HERDER_TEXT_RUN_STALL_S", "5"),
            ("AGENT_HERDER_TEXT_RUN_BLOCK_LIMIT_S", "3"),
        ]));
        let expected = Settings { run_as_user: Some("roomhacker".into()), pace: Pace { gap_s: 7, per_hour: 30 }, local_shell: None, stall_s: 5, block_limit_s: Some(3) };
        assert_eq!(set, expected);
        assert_eq!(settings_from(values(&[("AGENT_HERDER_TEXT_RUN_STALL_S", "0")])).stall_s, 60, "no zero pause");
        for zero in ["0", "x", ""] {
            assert_eq!(settings_from(|name: &str| (name == "AGENT_HERDER_TEXT_RUN_BLOCK_LIMIT_S").then(|| zero.to_owned())).block_limit_s, None, "{zero:?}");
        }
    }

    #[test]
    fn table_the_reply_of_the_hub() {
        for (value, expected) in [
            (json!({"task_id":"t1","out":{"exit_code":0,"stdout":"ok","stderr":""}}), Some((Some("t1"), Some(0), "ok", false))),
            (json!({"result":{"task_id":"t1","out":null}}), Some((Some("t1"), None, "", true))),
            (json!({"value":{"task_id":"t2","out":{"exit_code":3,"stdout":"","stderr":"x"}}}), Some((Some("t2"), Some(3), "", false))),
            (json!({"other":1}), None),
        ] {
            let got = reply_of(&value);
            let got = got.as_ref().map(|r| (r.task.as_deref(), r.exit, r.stdout.as_str(), r.running));
            assert_eq!(got, expected, "{value}");
        }
    }

    #[test]
    fn the_hub_code_starts_a_task_once_and_then_reads_it() {
        let settings = Settings { run_as_user: Some("u".into()), pace: Pace::default(), local_shell: None, stall_s: 60, block_limit_s: None };
        let target = Target { host: "server-100".into(), folder: "/w".into() };
        let start = hub_code(&settings, &target, "echo 'x'", None, RUN_LIMIT_S);
        assert!(start.contains(r#"mcp.tasks.start("shell:server-100",'shell_exec',{"cmd":"echo 'x'","run_as_user":"u","timeout":3600})"#), "{start}");
        let read = hub_code(&settings, &target, "echo 'x'", Some("t1"), RUN_LIMIT_S);
        assert!(read.starts_with(r#"let id="t1";const w=await mcp.tasks.wait(id"#) && !read.contains("tasks.start"), "{read}");
    }

    #[test]
    fn a_read_of_the_checks_stops_on_the_host_when_the_runner_stops_waiting() {
        let settings = Settings { run_as_user: None, pace: Pace::default(), local_shell: None, stall_s: 60, block_limit_s: None };
        let target = Target::default();
        let read = hub_code(&settings, &target, "gh pr view", None, READ_LIMIT_S);
        assert!(read.contains(r#"{"cmd":"gh pr view","timeout":20})"#) && read.contains(&format!("timeout_ms:{WAIT_MS}")), "{read}");
    }

    #[test]
    fn a_ledger_before_uncertain_sends_still_loads() {
        let old = r#"{"blocks":{"a":{"state":"sent"}},"reminded":["b"]}"#;
        let ledger: Ledger = serde_json::from_str(old).unwrap();
        assert_eq!(ledger.blocks["a"], Record::Sent);
        assert_eq!(ledger.reminded, ["b"]);
        assert!(ledger.working.is_empty());
    }

    #[test]
    fn table_unread_chats_expire_after_a_day() {
        for (now, kept) in [(9, true), (86_409, true), (86_410, false), (100_000, false)] {
            let mut ledger = Ledger::default();
            ledger.working.insert("chat".into(), ("session".into(), 10));
            ledger.sent.insert("chat".into(), serde_json::from_str(r#"{"at_s":10}"#).unwrap());
            ledger.expire(now);
            assert_eq!(ledger.working.contains_key("chat"), kept, "{now}");
            assert_eq!(ledger.sent.contains_key("chat"), kept, "{now}: nothing is awaited in a chat nobody works on");
        }
    }

    #[test]
    fn a_check_wait_keeps_its_chat_even_after_a_day_offline() {
        let mut ledger = Ledger::default();
        ledger.working.insert("chat".into(), ("session".into(), 5));
        let wait = crate::application::text_commands::checks::Wait::new("checks:a".into(), "url".into(), Target::default(), 5);
        ledger.checks.insert("chat".into(), wait.clone());
        let mut restored: Ledger = serde_json::from_slice(&serde_json::to_vec(&ledger).unwrap()).unwrap();
        restored.expire(100_000);
        assert!(restored.working.contains_key("chat"));
        assert_eq!(restored.checks["chat"], wait);
    }

    #[test]
    fn a_check_read_the_host_has_not_answered_is_a_failed_read() {
        let rollup = json!({"state":"OPEN","statusCheckRollup":[]});
        let said = Reply { exit: Some(0), stdout: rollup.to_string(), ..Reply::default() };
        assert_eq!(reading_of(&said), Ok(rollup));
        assert_eq!(reading_of(&Reply { running: true, ..Reply::default() }), Err("the host did not answer within 20 s".into()));
        assert_eq!(reading_of(&Reply { exit: Some(4), stderr: "refused".into(), ..Reply::default() }), Err("gh pr view failed (exit 4): refused".into()));
    }

    #[test]
    fn the_ledger_survives_a_restart() {
        let dir = std::env::temp_dir().join(format!("text-run-{}", std::process::id()));
        let path = ledger_path(&dir, "chatgpt", "ab/../cd");
        assert!(path.ends_with(".local/state/agent-herder/text-runs/chatgpt-abcd.json"), "{path:?}");
        let mut ledger = load(&path);
        assert_eq!(ledger, Ledger::default());
        ledger.blocks.insert("a1".into(), Record::Started { task: Some("t1".into()) });
        ledger.sent_s = vec![10, 5000];
        ledger.working.insert("chat".into(), ("session".into(), 5000));
        save(&path, &ledger).unwrap();
        assert_eq!(load(&path), ledger);
        assert_eq!(load(&path).trimmed(5000).sent_s, vec![5000]);
        let _ = std::fs::remove_dir_all(dir);
    }
}
