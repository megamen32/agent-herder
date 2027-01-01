//! The command as a person starts it, on a made-up machine: its own home folder, its own `gh`,
//! `git`, `systemctl` and rollout scripts, which write down how they were called.
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

const OLD: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const NEW: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

/// One program under many names. A `python3 -I` call is real work (unzipping) and goes to the real one.
const TOOL: &str = r##"#!/bin/bash
name=$(basename "$0"); M=@M@
[ "$name" = python3 ] && [ "$1" = -I ] && exec @PYTHON@ "$@"
[ "$name" = nice ] && { shift; exec "$@"; }
echo "$name $*" >> "$M/calls"
case "$name $*" in
  *"runs?"*"&page=2") cat "$M/runs-2.json";;
  *"runs?"*) cat "$M/runs.json";;
  *"/jobs?"*) printf '['; cat "$M/jobs.json"; printf ']';;
  *"/compare/"*) echo '{"status":"ahead"}';;
  *"/artifacts?"*) cat "$M/artifacts.json";;
  *"artifacts/1/zip"*) cat "$M/ui.zip";;
  *"artifacts/2/zip"*)
    if [ -e "$M/torn" ]; then rm "$M/torn"; head -c 20 "$M/bin.zip"; exit 1; fi; cat "$M/bin.zip";;
  "git "*"worktree add"*) mkdir -p "$M/agents-projects/agent-herder/.worktrees/rollout";;
  "sudo "*) exit 1;;
  "systemctl "*MainPID*) echo 100;;
  "systemctl "*InvocationID*) echo run-old;;
  "journalctl "*) cat "$M/journal" 2>/dev/null;;
  "systemd-run "*)
    if [ -e "$M/unit-busy" ]; then
      echo 'Failed to start transient service unit: Unit herder-rollout.service already exists.' >&2; exit 1
    fi
    if [ -e "$M/unit-denied" ]; then
      echo 'Failed to start transient service unit: Access denied' >&2; exit 1
    fi
    while [ $# -gt 0 ] && [ "${1#--}" != "$1" ]; do
      case "$1" in *StandardOutput=append:*) log=${1#*append:};; esac; shift; done
    "$@" >> "$log" 2>&1;;
  "python3 "*dev-release.py*rollback*)
    echo '{"sourceSha":"@OLD@"}' > "$M/agents-projects/.fleet-candidate/node-config.json"; echo '{"state":"green"}';;
  "python3 "*dev-release.py*) echo '{"state":"green"}';;
  "python3 "*adapter_refresh.py*)
    if [ -e "$M/stubborn" ]; then echo '{"state":"restored","reason":"no current status"}'; exit 1; fi
    echo '{"state":"completed"}';;
  "python3 "*rollout-rust-http.py*--apply)
    if [ -e "$M/refuse" ]; then echo '{"state":"failed","error":"post_rollout_check_rolled_back"}'; exit 1; fi
    echo '{"sourceSha":"@NEW@"}' > "$M/agents-projects/.fleet-candidate/node-config.json"
    rm -rf "$M/proc"; mv "$M/proc-new" "$M/proc"
    echo 'noise'; echo '{"state":"completed"}';;
  "python3 "*rollout-rust-http.py*) echo '{"state":"planned"}';;
esac
"##;

struct Machine {
    home: tempfile::TempDir,
}

fn file(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

fn hex(path: &Path) -> String {
    Sha256::digest(fs::read(path).unwrap()).iter().map(|b| format!("{b:02x}")).collect()
}

fn real(program: &str, args: &[&str], folder: &Path) {
    assert!(Command::new(program).args(args).current_dir(folder).status().unwrap().success(), "{program}");
}

fn python() -> String {
    let found = Command::new("sh").args(["-c", "command -v python3"]).output().unwrap();
    String::from_utf8(found.stdout).unwrap().trim().to_owned()
}

impl Machine {
    fn new() -> Self {
        // /tmp itself is writable by everybody, which the command rightly refuses.
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/machines");
        fs::create_dir_all(&base).unwrap();
        let me = Self { home: tempfile::Builder::new().prefix("m-").tempdir_in(base).unwrap() };
        me.build();
        me
    }

    fn at(&self, path: &str) -> PathBuf {
        self.home.path().join(path)
    }

    fn profile(&self, name: &str, program: &Path) -> String {
        let path = self.at(&format!("authority/{name}.json"));
        let owner = json!({"owner": {"instance": name, "executable": program, "cwd": "/w"}});
        file(&path, owner.to_string().as_bytes());
        path.to_string_lossy().into_owned()
    }

    fn build(&self) {
        let runner = self.at(&format!("herder-artifacts/browser-runners/{OLD}/runner"));
        let (copy, own) = (self.at("elsewhere/runner"), self.at("elsewhere/own"));
        file(&runner, b"old runner");
        file(&copy, b"old runner");
        file(&own, b"a program of its own");
        let profiles = [("chat", &runner), ("cloud", &copy), ("own", &own)].map(|(n, p)| self.profile(n, p));
        let config = self.at("release/process-config.json");
        file(&config, b"{\"node_ref\":\"n\",\"worker\":\"/old/worker\"}");
        let named: String = profiles.iter().map(|p| format!("--trusted-owner-profile {p} ")).collect();
        let dropin = format!("[Service]\nExecStartPre=\nExecStart=\nExecStart=/usr/bin/env HERDER_PROCESS_CONFIG={} /r/herder-http --listen 127.0.0.1:18787 {named}--web-root /w --public-origin https://h\n", config.display());
        file(&self.at(".config/systemd/user/agent-herder.service.d/zzzz-rust-runtime.conf"), dropin.as_bytes());
        file(&self.at("agents-projects/.fleet-candidate/node-config.json"), json!({"sourceSha": OLD}).to_string().as_bytes());
        fs::create_dir_all(self.at("agents-projects/agent-herder")).unwrap();
        self.artifacts("new-1.js");
        file(&self.at(&format!("web/{OLD}/index.html")), br#"<script src="/assets/old-1.js">"#);
        symlink(OLD, self.at("web/current")).unwrap();
        self.children("proc", OLD, &["runner", "elsewhere"]);
        self.children("proc-new", NEW, &["runner", "runner"]);
        for name in ["gh", "git", "nice", "python3", "systemctl", "systemd-run", "journalctl", "sudo"] {
            let path = self.at(&format!("tools/{name}"));
            let home = self.home.path().to_string_lossy().into_owned();
            let code = TOOL.replace("@M@", &home).replace("@OLD@", OLD).replace("@NEW@", NEW).replace("@PYTHON@", &python());
            file(&path, code.as_bytes());
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    /// What CI built; the page loads `script`.
    fn artifacts(&self, script: &str) {
        let pack = self.at("pack");
        for (name, bytes) in [("herder-http", "http"), ("herder_process_worker", "worker"), ("runner", "new runner"), ("herder-rollout", "me")] {
            file(&pack.join(name), bytes.as_bytes());
        }
        file(&pack.join("SOURCE_SHA"), format!("{NEW}\n").as_bytes());
        real("sh", &["-c", "sha256sum herder* runner > SHA256SUMS && tar --zstd -cf ../release-binaries.tar.zst *"], &pack);
        file(&self.at("index.html"), format!(r#"<script src="/assets/{script}">"#).as_bytes());
        file(&self.at("assets/new-1.js"), b"new page");
        let zip = |to: &str, from: &str| real(&python(), &["-I", "-m", "zipfile", "-c", to, from], self.home.path());
        zip("bin.zip", "release-binaries.tar.zst");
        real(&python(), &["-I", "-m", "zipfile", "-c", "ui.zip", "index.html", "assets"], self.home.path());
        let digest = |name: &str| format!("sha256:{}", hex(&self.at(name)));
        let list = json!({"artifacts": [
            {"id": 1, "name": "web-static", "digest": digest("ui.zip"), "expired": false},
            {"id": 2, "name": "release-binaries", "digest": digest("bin.zip"), "expired": false}]});
        file(&self.at("artifacts.json"), list.to_string().as_bytes());
        self.ci("success");
    }

    fn ci(&self, conclusion: &str) {
        let run = json!({"workflow_runs": [{"id": 9, "head_sha": NEW, "head_branch": "main", "event": "push", "status": "completed", "conclusion": conclusion}]});
        file(&self.at("runs.json"), run.to_string().as_bytes());
        let jobs = json!({"total_count": 1, "jobs": [
            {"name": "Linux release", "status": "completed", "conclusion": conclusion}
        ]});
        file(&self.at("jobs.json"), jobs.to_string().as_bytes());
    }

    /// An adapter in herder's own list, not in the arguments of the service.
    fn listed(&self, name: &str) {
        let runner = self.at(&format!("herder-artifacts/browser-runners/{OLD}/runner"));
        let list = self.at("authority/owners.json");
        file(&list, json!({"version": 1, "profiles": [self.profile(name, &runner)]}).to_string().as_bytes());
        let dropin = self.at(".config/systemd/user/agent-herder.service.d/zzzz-rust-runtime.conf");
        let text = fs::read_to_string(&dropin).unwrap();
        file(&dropin, text.replace("--web-root", &format!("--owner-profile-list {} --web-root", list.display())).as_bytes());
    }

    /// What the service's child processes run, before (`proc`) and after (`proc-new`) the restart.
    fn children(&self, proc: &str, sha: &str, programs: &[&str]) {
        let _ = fs::remove_dir_all(self.at(proc));
        let pids: Vec<String> = (200..).take(programs.len()).map(|p: u32| p.to_string()).collect();
        file(&self.at(&format!("{proc}/100/task/100/children")), pids.join(" ").as_bytes());
        for (pid, name) in pids.iter().zip(programs) {
            fs::create_dir_all(self.at(&format!("{proc}/{pid}"))).unwrap();
            let program = match *name {
                "elsewhere" => self.at("elsewhere/runner"),
                "old" => self.at(&format!("herder-artifacts/browser-runners/{OLD}/runner")),
                name => self.at(&format!("herder-artifacts/browser-runners/{sha}/{name}")),
            };
            symlink(program, self.at(&format!("{proc}/{pid}/exe"))).unwrap();
        }
    }

    fn run(&self, args: &[&str]) -> (i32, String) {
        let path = format!("{}:{}", self.at("tools").display(), std::env::var("PATH").unwrap());
        let done = Command::new(env!("CARGO_BIN_EXE_herder-rollout"))
            .args(args).env("HOME", self.home.path()).env("PATH", path)
            .env("HERDER_ROLLOUT_PROC", self.at("proc")).env("HERDER_ROLLOUT_UI", self.at("web")).env("HERDER_ROLLOUT_PAUSE_MS", "1").output().unwrap();
        (done.status.code().unwrap(), String::from_utf8(done.stdout).unwrap())
    }

    fn calls(&self) -> String {
        fs::read_to_string(self.at("calls")).unwrap_or_default()
    }

    fn json(&self, path: &str) -> Value {
        serde_json::from_slice(&fs::read(self.at(path)).unwrap()).unwrap()
    }
}

#[test]
fn status_and_auto_accept_linux_ready_while_macos_is_queued() {
    let m = Machine::new();
    let runs = json!({"workflow_runs": [{
        "id": 9, "head_sha": NEW, "head_branch": "main",
        "event": "push", "status": "in_progress", "conclusion": null
    }]});
    let skipped: Vec<_> = (10..40).rev().map(|id| json!({
        "id": id, "head_sha": NEW, "head_branch": "main",
        "event": "push", "status": "completed", "conclusion": "skipped"
    })).collect();
    file(&m.at("runs.json"), json!({"workflow_runs": skipped}).to_string().as_bytes());
    file(&m.at("runs-2.json"), runs.to_string().as_bytes());
    let jobs = json!({"total_count": 2, "jobs": [
        {"name": "Linux release", "labels": ["ubuntu-22.04"], "status": "completed", "conclusion": "success"},
        {"name": "macOS checks", "labels": ["macos-15"], "status": "queued", "conclusion": null}
    ]});
    file(&m.at("jobs.json"), jobs.to_string().as_bytes());
    let (code, said) = m.run(&["status"]);
    assert_eq!(code, 0, "{said}");
    assert!(said.contains(&format!("newest green main: {NEW}")), "{said}");

    file(&m.at("unit-busy"), b"");
    let (code, said) = m.run(&["auto"]);
    assert_eq!(code, 0, "{said}");
    assert!(said.contains("unit already exists; skipping this tick"), "{said}");
    fs::remove_file(m.at("unit-busy")).unwrap();
    file(&m.at("unit-denied"), b"");
    let (code, said) = m.run(&["auto"]);
    assert_eq!(code, 1, "{said}");
    assert!(said.contains("Access denied"), "{said}");
    fs::remove_file(m.at("unit-denied")).unwrap();

    let (code, said) = m.run(&["auto"]);
    assert_eq!(code, 0, "{said}\n{}", m.calls());
    let log = fs::read_to_string(m.at(&format!("herder-artifacts/rollouts/{NEW}/auto-here.log"))).unwrap();
    assert!(log.contains(&format!("now running: {NEW}")), "{log}");

    let (code, said) = m.run(&["back"]);
    assert_eq!(code, 0, "{said}");
    assert!(said.contains(&format!("now running: {OLD}")), "{said}");
    let (code, said) = m.run(&["auto"]);
    assert_eq!(code, 0, "{said}");
    assert!(said.contains("automatic rollout already attempted"), "{said}");
}

#[test]
fn one_command_installs_the_newest_green_main_and_moves_the_adapters_that_run_its_programs() {
    let m = Machine::new();
    file(&m.at("torn"), b""); // the first download breaks off
    let (code, said) = m.run(&["apply"]);
    assert_eq!(code, 0, "{said}\n{}", m.calls());
    assert!(said.contains("2 of 3 adapters move"), "{said}");
    assert!(said.contains(&format!("now running: {NEW}")), "{said}");

    let calls = m.calls();
    let applied: Vec<&str> = calls.lines().filter(|l| l.ends_with("--apply") && l.contains("rollout-rust-http")).collect();
    assert_eq!(applied.len(), 1, "one restart: {calls}");
    let words: Vec<&str> = applied[0].split(' ').collect();
    let profiles: Vec<&str> = words.windows(2).filter(|w| w[0] == "--trusted-owner-profile").map(|w| w[1]).collect();
    let program = |path: &str| serde_json::from_slice::<Value>(&fs::read(path).unwrap()).unwrap()["owner"]["executable"].clone();
    let new = m.at(&format!("herder-artifacts/browser-runners/{NEW}/runner"));
    assert_eq!(program(profiles[0]), json!(new));
    assert_eq!(program(profiles[1]), json!(new), "a copy of the old program moves too");
    assert_eq!(profiles[2], m.at("authority/own.json").to_str().unwrap(), "an adapter with its own program stays");
    assert_eq!(fs::read(&new).unwrap(), b"new runner");
    let input = m.json(&format!("herder-artifacts/rollouts/{NEW}/process-input.json"));
    assert_eq!(input["node_ref"], "n");
    assert!(input["worker"].as_str().unwrap().ends_with("/bin/herder_process_worker"));
    assert_eq!(fs::read(m.at(".local/bin/herder-rollout")).unwrap(), b"me", "the next rollout uses the new command");

    assert_eq!(fs::read(m.at("web/current/assets/new-1.js")).unwrap(), b"new page");
    assert_eq!(fs::read(m.at("web/retained/assets/new-1.js")).unwrap(), b"new page", "an open page finds its files after the next rollout");
    let mode = |path: &str| fs::metadata(m.at(path)).unwrap().permissions().mode() & 0o777;
    let modes = ["web/current/", "web/current/assets", "web/current/index.html", "web/current/assets/new-1.js"].map(mode);
    assert_eq!(modes, [0o755, 0o755, 0o644, 0o644], "nginx runs as another user");
    assert!(!m.calls().contains("sudo"), "{}", m.calls());

    let (code, said) = m.run(&["apply"]);
    assert_eq!((code, said.trim()), (0, format!("already running: {NEW}").as_str()));
}

#[test]
fn a_plan_warns_about_owner_homes_in_ci_even_through_a_symlink() {
    let m = Machine::new();
    m.listed("listed");
    let physical = m.at("builds/ci-runs/old/owner-home/authority");
    let alias = m.at("alias");
    file(&physical.join("state.db"), b"");
    symlink(&physical, &alias).unwrap();

    // A trusted owner names the CI database through an alias; an owner in the
    // mutable list names it directly. The profile files themselves are stable.
    for (name, db) in [
        ("own", alias.join("state.db")),
        ("listed", physical.join("state.db")),
        ("cloud", m.at("builds-backup/installed/authority/state.db")),
    ] {
        let path = format!("authority/{name}.json");
        let mut profile = m.json(&path);
        profile["database"] = json!(db);
        if name == "cloud" {
            file(&db, b"");
        }
        file(&m.at(&path), profile.to_string().as_bytes());
    }

    for args in [vec!["plan"], vec!["plan", "--drop-owner", "own"]] {
        let (code, said) = m.run(&args);
        assert_eq!(code, 0, "{args:?}: {said}");
        // Leaving an owner out does not remove its home; rollback still uses it.
        for owner in ["own", "listed"] {
            assert!(said.contains(&format!("warning: owner {owner} uses build/CI storage:")), "{args:?}: {said}");
        }
        assert!(said.contains(physical.to_str().unwrap()), "{args:?}: {said}");
        assert!(!said.contains("warning: owner cloud"), "{args:?}: {said}");
    }
    assert!(!m.calls().lines().any(|l| l.contains("rollout-rust-http") && l.ends_with("--apply")));
}

/// 28.12: `claude-code-local` was added through the list and every rollout left it on the runner of its first day.
#[test]
fn an_adapter_of_the_list_moves_after_the_restart_without_another_one() {
    let m = Machine::new();
    m.listed("chat");
    m.children("proc-new", NEW, &["old", "runner"]);
    let (code, said) = m.run(&["apply"]);
    assert_eq!(code, 0, "{said}\n{}", m.calls());
    let new = m.at(&format!("herder-artifacts/browser-runners/{NEW}/runner"));
    let calls = m.calls();
    let at = |what: &str| calls.lines().position(|l| l.contains(what) && l.contains("--apply")).unwrap_or_else(|| panic!("{what}: {calls}"));
    assert!(at("rollout-rust-http.py") < at("adapter_refresh.py"), "{calls}");
    let call = calls.lines().nth(at("adapter_refresh.py")).unwrap();
    assert!(call.contains(&format!("--runner {} {} --instance chat", new.display(), hex(&new))), "{call}");
    assert!(said.contains(&format!("now running: {NEW}")), "{said}");

    let m = Machine::new();
    m.listed("later");
    file(&m.at("stubborn"), b"");
    let (code, said) = m.run(&["apply"]);
    assert!(code == 1 && said.contains("attention: adapters of the list keep their old program (later)"), "{said}");
    assert!(said.contains(&format!("now running: {NEW}")), "the new version stays: {said}");
}

/// 28.12: an owner of a November trial could only leave the start by editing the drop-in, and the next rollout
/// then refuses the edited file.
#[test]
fn a_named_owner_leaves_the_start_and_nobody_else() {
    let m = Machine::new();
    let (code, said) = m.run(&["apply", NEW, "--drop-owner", "own"]);
    assert_eq!(code, 0, "{said}\n{}", m.calls());
    let (calls, own) = (m.calls(), m.at("authority/own.json"));
    let applied = calls.lines().find(|l| l.contains("rollout-rust-http") && l.ends_with("--apply")).unwrap();
    assert!(applied.contains(&format!("--drop-owner-profile {} ", own.display())), "{applied}");
    assert_eq!(applied.matches("--trusted-owner-profile").count(), 2, "{applied}");
    assert!(own.exists(), "the profile stays for the way back");

    let m = Machine::new();
    let (code, said) = m.run(&["apply", "--drop-owner", "nobody"]);
    assert!(code != 0 && said.contains("no owner of the start line is named nobody"), "{said}");
    assert!(!m.calls().lines().any(|l| l.ends_with("--apply")), "nothing was restarted");
}

#[test]
fn a_plan_or_a_red_build_never_restarts_and_a_failed_restart_is_reported() {
    let m = Machine::new();
    let (code, said) = m.run(&["plan"]);
    assert_eq!(code, 0, "{said}");
    assert!(said.contains(&format!("ready: {OLD} -> {NEW}")));
    assert!(!m.calls().lines().any(|l| l.ends_with("--apply")));

    m.ci("failure");
    let (code, said) = m.run(&["apply", NEW]);
    assert_eq!(code, 2);
    assert!(said.contains("is failure, not green"), "{said}");
    assert!(!m.calls().contains("systemd-run"));

    m.ci("success");
    file(&m.at("refuse"), b"");
    let (code, said) = m.run(&["apply"]);
    assert_ne!(code, 0);
    assert!(said.contains("post_rollout_check_rolled_back") && said.contains(&format!("now running: {OLD}")), "{said}");
    assert!(!m.at(".local/bin/herder-rollout").exists());
}

#[test]
fn a_page_built_without_one_of_its_files_is_never_served() {
    let m = Machine::new();
    m.artifacts("lost-1.js");
    let (code, said) = m.run(&["apply"]);
    assert!(code == 1 && said.contains("attention: the web UI: the page needs lost-1.js"), "{said}");
    assert!(said.contains(&format!("now running: {NEW}")), "{said}");
    assert_eq!(fs::read_link(m.at("web/current")).unwrap(), Path::new(OLD));
}

#[test]
fn a_release_that_was_installed_by_half_is_never_served() {
    let m = Machine::new();
    file(&m.at(&format!("web/{NEW}/assets/new-1.js")), b"new page");
    let (code, said) = m.run(&["apply"]);
    assert!(code == 1 && said.contains("attention: the web UI:"), "{said}");
    assert_eq!(fs::read_link(m.at("web/current")).unwrap(), Path::new(OLD));
}

/// The release is bound to the very files it was built with, down to their inode.
#[test]
fn a_rollout_after_its_plan_leaves_the_files_of_the_plan_untouched() {
    let m = Machine::new();
    assert_eq!(m.run(&["plan"]).0, 0);
    let runners = format!("herder-artifacts/browser-runners/{NEW}");
    let mut files = vec![m.at(&runners), m.at(&format!("{runners}/runner")), m.at(&format!("herder-artifacts/rollouts/{NEW}/process-input.json"))];
    files.extend(fs::read_dir(m.at("authority")).unwrap().map(|f| f.unwrap().path()));
    assert_eq!(files.len(), 3 + 3 + 2, "two profiles moved: {files:?}");
    let identity = || -> Vec<_> { files.iter().map(|f| fs::metadata(f).unwrap()).map(|m| (m.ino(), m.ctime(), m.ctime_nsec())).collect() };
    let planned = identity();
    let (code, said) = m.run(&["apply"]);
    assert_eq!(code, 0, "{said}");
    assert_eq!(identity(), planned);
}

#[test]
fn back_returns_to_the_version_before() {
    let m = Machine::new();
    assert_eq!(m.run(&["apply"]).0, 0);
    assert_eq!(fs::read_link(m.at("web/current")).unwrap(), Path::new(NEW));
    let (code, said) = m.run(&["back"]);
    assert_eq!(code, 0, "{said}");
    assert!(said.contains(&format!("now running: {OLD}")), "{said}");
    assert_eq!(fs::read_link(m.at("web/current")).unwrap(), Path::new(OLD), "the page too");
}

#[test]
fn a_command_that_changes_something_does_not_start_beside_another() {
    let m = Machine::new();
    let folder = m.at("herder-artifacts/rollouts");
    fs::create_dir_all(&folder).unwrap();
    let lock = fs::File::create(folder.join("lock")).unwrap();
    lock.lock().unwrap();
    let (code, said) = m.run(&["plan"]);
    assert!(code == 2 && said.contains("another rollout command"), "{said}");
    drop(lock);
    assert_eq!(m.run(&["plan"]).0, 0);
}

#[test]
fn an_adapter_that_ran_before_and_does_not_come_up_brings_the_old_version_back() {
    let m = Machine::new();
    m.children("proc-new", NEW, &["runner"]);
    let (code, said) = m.run(&["apply"]);
    assert_eq!(code, 1, "{said}");
    assert!(said.contains("attention: not running:") && said.contains(&format!("now running: {OLD}")), "{said}");
    assert!(!m.at(".local/bin/herder-rollout").exists());
}

/// The old version may still panic while it stops: that says nothing about the new one.
#[test]
fn only_a_panic_of_the_new_version_makes_a_rollout_bad() {
    let m = Machine::new();
    let line = |run: &str| json!({"_SYSTEMD_INVOCATION_ID": run, "MESSAGE": "thread 'x' (7) panicked at a.rs:1:2:\nbeing shutdown"}).to_string() + "\n";
    file(&m.at("journal"), line("run-old").as_bytes());
    let (code, said) = m.run(&["apply"]);
    assert_eq!(code, 0, "{said}");
    assert!(said.contains("the old version: thread 'x' (7) panicked at a.rs:1:2:") && !said.contains("attention"), "{said}");

    let m = Machine::new();
    file(&m.at("journal"), (line("run-old") + &line("run-new")).as_bytes());
    let (code, said) = m.run(&["apply"]);
    assert!(code == 1 && said.contains("attention: 1 panics in the log since the restart"), "{said}");
}
