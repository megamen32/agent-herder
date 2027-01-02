//! What a rollout decides, without touching anything: which build to take, what the running
//! service was started with, which owner profiles move to the new programs, what the checks mean.
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub const BINARIES: &str = "release-binaries";
pub const UI: &str = "web-static";

pub fn hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

pub fn is_sha(value: &str) -> bool {
    value.len() == 40 && value.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[derive(Debug, PartialEq)]
pub struct Build {
    pub run: u64,
    pub sha: String,
}

#[derive(Debug, PartialEq)]
pub struct Candidate<'a> {
    pub build: Build,
    pub main_push: bool,
    pub state: &'a str,
}

/// GitHub sends runs newest first. Only an explicit SHA may use a manual or branch build.
pub fn candidates<'a>(runs: &'a Value, sha: Option<&str>) -> Vec<Candidate<'a>> {
    runs["workflow_runs"].as_array().into_iter().flatten().filter_map(|run| {
        let head = run["head_sha"].as_str().filter(|s| is_sha(s))?;
        let main_push = run["event"] == "push" && run["head_branch"] == "main";
        if run["event"] == "pull_request" || run["conclusion"] == "skipped"
            || !sha.map_or(main_push, |s| s == head)
        {
            return None;
        }
        let state = run["conclusion"].as_str().or(run["status"].as_str()).unwrap_or("unknown");
        Some(Candidate {
            build: Build { run: run["id"].as_u64()?, sha: head.to_owned() },
            main_push,
            state,
        })
    }).collect()
}

/// Only explicitly macOS-labelled jobs are exempt. A job without runner labels
/// can still be identified by the macOS caller's name in a reusable workflow.
pub fn green_build(pages: &Value) -> bool {
    let Some(pages) = pages.as_array() else { return false };
    let Some(total) = pages.first().and_then(|p| p["total_count"].as_u64()) else { return false };
    let mut count = 0;
    let mut succeeded = false;
    for page in pages {
        let Some(jobs) = page["jobs"].as_array() else { return false };
        if page["total_count"].as_u64() != Some(total) {
            return false;
        }
        for job in jobs {
            count += 1;
            let labels = job["labels"].as_array();
            let macos = labels.into_iter().flatten().filter_map(Value::as_str)
                .any(|label| {
                    let label = label.to_ascii_lowercase();
                    label == "macos" || label.starts_with("macos-")
                });
            let macos_caller = labels.is_none_or(Vec::is_empty)
                && job["name"].as_str().is_some_and(|name| {
                    let name = name.to_ascii_lowercase();
                    name.starts_with("macos (") || name.starts_with("macos /")
                });
            if macos || macos_caller {
                continue;
            }
            if job["status"] != "completed" {
                return false;
            }
            match job["conclusion"].as_str() {
                Some("success") => succeeded = true,
                Some("skipped") => (),
                _ => return false,
            }
        }
    }
    count == total && succeeded
}

/// Only a name collision on our fixed systemd unit is an automatic no-op.
pub fn rollout_unit_conflict(stderr: &str) -> bool {
    stderr.lines().map(str::trim).any(|line| matches!(line,
        "Failed to start transient service unit: Unit herder-rollout.service already exists."
        | "Failed to start transient service unit: Unit herder-rollout.service was already loaded or has a fragment file."
    ))
}

#[derive(Debug, PartialEq)]
pub struct Artifact {
    pub id: u64,
    pub sha256: String,
}

pub fn artifact(list: &Value, name: &str) -> Result<Artifact, String> {
    let found = list["artifacts"].as_array().into_iter().flatten().find(|a| a["name"] == name);
    let found = found.ok_or(format!("the CI run has no {name}"))?;
    if found["expired"] == true {
        return Err(format!("{name} of this CI run has expired: run CI for the commit again"));
    }
    let digest = found["digest"].as_str().and_then(|d| d.strip_prefix("sha256:"));
    match (found["id"].as_u64(), digest) {
        (Some(id), Some(sha256)) => Ok(Artifact { id, sha256: sha256.to_owned() }),
        _ => Err(format!("{name}: GitHub gave no id or sha256")),
    }
}

/// What the running service was started with, read from its systemd drop-in.
#[derive(Debug, Default, PartialEq)]
pub struct Launch {
    pub process_config: String,
    pub port: String,
    pub profiles: Vec<String>,
    pub owner_list: Option<String>,
    pub auth_config: Option<String>,
    pub web_root: String,
    pub public_origin: String,
}

pub fn launch(dropin: &str) -> Result<Launch, String> {
    let line = dropin.lines().filter_map(|l| l.strip_prefix("ExecStart=")).find(|l| !l.is_empty());
    let line = line.ok_or("the drop-in has no ExecStart")?;
    let mut out = Launch::default();
    let mut words = line.split_whitespace();
    while let Some(word) = words.next() {
        if let Some(path) = word.strip_prefix("HERDER_PROCESS_CONFIG=") {
            out.process_config = path.to_owned();
        }
        if !word.starts_with("--") {
            continue;
        }
        let value = words.next().ok_or(format!("{word} has no value in the drop-in"))?.to_owned();
        match word {
            "--listen" => out.port = value.rsplit(':').next().unwrap_or_default().to_owned(),
            "--trusted-owner-profile" => out.profiles.push(value),
            "--owner-profile-list" => out.owner_list = Some(value),
            "--auth-config" => out.auth_config = Some(value),
            "--web-root" => out.web_root = value,
            "--public-origin" => out.public_origin = value,
            other => return Err(format!("the drop-in has {other}, which a rollout would drop")),
        }
    }
    let missing = [("process config", &out.process_config), ("port", &out.port),
                   ("web root", &out.web_root), ("public origin", &out.public_origin)];
    match missing.iter().find(|(_, v)| v.is_empty()) {
        Some((name, _)) => Err(format!("the drop-in names no {name}")),
        None if out.profiles.is_empty() => Err("the drop-in names no owner profiles".to_owned()),
        None => Ok(out),
    }
}

/// What was asked on the command line.
#[derive(Debug, PartialEq)]
pub struct Asked<'a> {
    pub action: &'a str,
    pub sha: Option<&'a str>,
    /// Instances to leave out of the new start.
    pub drop: Vec<String>,
}

pub fn asked<'a>(words: &[&'a str]) -> Option<Asked<'a>> {
    let (action, rest) = words.split_first()?;
    let (sha, rest) = match rest.split_first() {
        Some((sha, rest)) if is_sha(sha) => (Some(*sha), rest),
        _ => (None, rest),
    };
    let named = rest.chunks(2).all(|pair| pair.len() == 2 && pair[0] == "--drop-owner");
    let may_drop = ["plan", "apply", "apply-here"].contains(action);
    let drop = rest.iter().skip(1).step_by(2).map(|w| w.to_string()).collect();
    (named && (rest.is_empty() || may_drop)).then_some(Asked { action, sha, drop })
}

/// The profiles that stay in the start and those that leave it, by the names of their owners.
pub fn drop_owners(profiles: &[String], instances: &[Option<String>], drop: &[String]) -> Result<(Vec<String>, Vec<String>), String> {
    if let Some(name) = drop.iter().find(|name| !instances.iter().flatten().any(|i| i == *name)) {
        return Err(format!("no owner of the start line is named {name}"));
    }
    let leaves = |instance: &Option<String>| instance.as_ref().is_some_and(|i| drop.contains(i));
    let (gone, stay): (Vec<_>, Vec<_>) = profiles.iter().cloned().zip(instances).partition(|(_, i)| leaves(i));
    if stay.is_empty() {
        return Err("the start would have no owner left".to_owned());
    }
    let paths = |list: Vec<(String, _)>| list.into_iter().map(|(path, _)| path).collect();
    Ok((paths(stay), paths(gone)))
}

/// Programs by file name and their sha256, as `sha256sum` writes them.
pub fn sums(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|l| l.split_once(char::is_whitespace))
        .map(|(sum, name)| (name.trim().trim_start_matches('*').to_owned(), sum.to_owned()))
        .collect()
}

/// The program of an owner profile, when it runs one directly.
pub fn program(profile: &Value) -> Option<&str> {
    profile["owner"]["executable"].as_str()
}

/// Does this owner run a program of the previous release? Its bytes decide, not the owner's name,
/// so a copy that lies elsewhere, under any name, moves too and an owner with a program of its own stays.
pub fn from_release(path: &str, sha256: &str, previous: &BTreeMap<String, String>) -> Option<String> {
    let own = path.rsplit('/').next()?;
    let same: Vec<&String> = previous.iter().filter(|(_, sum)| *sum == sha256).map(|(name, _)| name).collect();
    same.iter().find(|name| **name == own).or(same.first()).map(|name| (*name).clone())
}

/// The same owner with another program: file name (it carries the sha256 of the bytes) and content.
pub fn moved_profile(profile: &Value, program: &str) -> Result<(String, Vec<u8>), String> {
    let mut next = profile.clone();
    let instance = profile["owner"]["instance"].as_str().ok_or("an owner profile has no instance")?;
    next["owner"]["executable"] = Value::from(program);
    let bytes = next.to_string().into_bytes();
    Ok((format!("profile-{instance}-{}.json", hex(&bytes)), bytes))
}

/// Instance names in herder's own owner list.
pub fn profile_instances(profiles: &[Value]) -> Vec<String> {
    profiles.iter().filter_map(|p| p["owner"]["instance"].as_str())
        .map(str::to_owned).collect()
}

/// Adapters that herder reads from its list, by the program to give them: those that run a release program,
/// of whichever release (`runners` holds one folder a release), other than the new one.
pub fn listed_moves(profiles: &[Value], runners: &str, sha: &str) -> BTreeMap<String, Vec<String>> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for profile in profiles {
        let release = program(profile).and_then(|p| p.strip_prefix(runners)?.strip_prefix('/')?.split_once('/'));
        let release = release.filter(|(of, name)| *of != sha && !name.contains('/'));
        if let (Some((_, name)), Some(instance)) = (release, profile["owner"]["instance"].as_str()) {
            out.entry(name.to_owned()).or_default().push(instance.to_owned());
        }
    }
    out
}

/// Owner and permission bits of a path or of a folder above it.
#[derive(Debug, Clone)]
pub struct Access {
    pub path: String,
    pub uid: u32,
    pub mode: u32,
}

/// herder refuses to start a program that somebody else could replace; better to know before the restart.
pub fn untrusted(chain: &[Access], me: u32) -> Vec<String> {
    chain
        .iter()
        .filter(|a| (a.uid != me && a.uid != 0) || a.mode & 0o022 != 0)
        .map(|a| format!("{} (uid {}, mode {:o})", a.path, a.uid, a.mode & 0o7777))
        .collect()
}

pub struct Release<'a> {
    pub sha: &'a str,
    pub previous: &'a str,
    pub unit: &'a str,
    pub catalog: &'a str,
    pub launch: &'a Launch,
    /// The profiles of the new start, in the order of the old ones.
    pub selected: &'a [String],
    /// Profiles of the old start that the new one leaves out.
    pub dropped: &'a [String],
}

fn args<const N: usize>(words: [&str; N]) -> Vec<String> {
    words.iter().map(|w| w.to_string()).collect()
}

fn profile_args(selected: &[String]) -> impl Iterator<Item = String> + '_ {
    selected.iter().flat_map(|p| ["--trusted-owner-profile".to_owned(), p.clone()])
}

pub fn rollout_args(r: &Release) -> Vec<String> {
    let mut out = args([
        "--resource", r.unit, "--unit", r.unit, "--fleet-dir", r.catalog, "--sha", r.sha,
        "--previous-sha", r.previous, "--port", &r.launch.port, "--public-origin",
        &r.launch.public_origin, "--web-root", &r.launch.web_root,
    ]);
    if let Some(path) = &r.launch.auth_config {
        out.extend(args(["--auth-config", path]));
    }
    for (old, new) in r.launch.profiles.iter().zip(r.selected).filter(|(old, new)| old != new) {
        out.extend(args(["--swap-owner-profile", &format!("{old}={new}")]));
    }
    out.extend(r.dropped.iter().flat_map(|p| ["--drop-owner-profile".to_owned(), p.clone()]));
    out.extend(profile_args(r.selected));
    out
}

pub fn build_args(r: &Release, binaries: &str, config: &str) -> Vec<String> {
    let mut out = args([
        "--catalog", r.catalog, "--port", &r.launch.port, "--rust-binary",
        &format!("{binaries}/herder-http"), "--process-worker",
        &format!("{binaries}/herder_process_worker"), "--process-config", config,
        "--process-source-sha", r.sha,
    ]);
    out.extend(profile_args(r.selected));
    out
}

/// The last JSON line a rollout script printed.
pub fn answer(stdout: &str) -> Value {
    stdout.lines().rev().find_map(|l| serde_json::from_str(l.trim()).ok()).unwrap_or(Value::Null)
}

/// Programs that should run as children of the service and do not.
pub fn not_running(expected: &[String], running: &[String]) -> Vec<String> {
    let mut left = running.to_vec();
    let mut missing = Vec::new();
    for program in expected {
        match left.iter().position(|r| r == program) {
            Some(at) => drop(left.swap_remove(at)),
            None => missing.push(program.clone()),
        }
    }
    missing
}

/// Is an adapter writing into a chat? Its log marks both ends of a write, each line starting with its time.
/// A cut write ends as "unknown", and nobody can say whether the other side got it. An old mark without an end
/// is left by an adapter that was stopped.
pub fn sending(log: &str, now: u64) -> bool {
    let last = log.lines().rev().find(|l| l.contains(" write begins ") || l.contains(" write ends "));
    let begun = last.filter(|l| l.contains(" write begins ")).and_then(|l| l.split_whitespace().next()?.parse::<u64>().ok());
    begun.is_some_and(|at| now.saturating_sub(at) < 300)
}

/// Workflow runs by id, with a name a person knows and their state.
pub type Jobs = BTreeMap<String, (String, String)>;

pub fn jobs(file: &Value) -> Jobs {
    let list = file["jobs"].as_array().into_iter().flatten();
    list.filter_map(|j| {
        let name = j["request_key"].as_str().unwrap_or("run").split(':').next()?;
        Some((j["id"].as_str()?.to_owned(), (name.to_owned(), j["state"].as_str()?.to_owned())))
    })
    .collect()
}

fn ended(state: &str) -> bool {
    matches!(state, "completed" | "succeeded" | "failed" | "cancelled")
}

/// Why the restart should wait a little longer. Waiting is bounded: a busy moment never blocks a rollout.
pub fn not_yet(sending: bool, jobs: &Jobs, waited: u64) -> Option<String> {
    if sending && waited < 300 {
        return Some("an adapter is sending a message".to_owned());
    }
    let running: Vec<&str> = jobs.values().filter(|(_, s)| s == "running").map(|(n, _)| n.as_str()).collect();
    (!running.is_empty() && waited < 60).then(|| format!("still running: {}", running.join(", ")))
}

/// Runs the restart has harmed: they went on before it and are failed or gone after it.
pub fn harmed(before: &Jobs, after: &Jobs) -> Vec<String> {
    let open = before.iter().filter(|(_, (_, state))| !ended(state));
    open.filter_map(|(id, (name, _))| match after.get(id) {
        None => Some(format!("run {name} ({id}) is gone since the restart")),
        // An interrupted run goes on by itself.
        Some((_, state)) if state == "failed" => Some(format!("run {name} ({id}) failed since the restart")),
        _ => None,
    })
    .collect()
}

#[derive(Debug, Default, PartialEq)]
pub struct Log {
    /// What the old version said about its own end, its panics on the way out included.
    pub last_words: Vec<String>,
    /// Panics of anything that was started since.
    pub panics: usize,
}

/// Reads journal lines written as JSON. `old`: the start of the service that ended with this restart;
/// a panic that nobody can place counts as one of the new version.
pub fn log(journal: &str, old: &str) -> Log {
    let told = ["runners dismissed", "status=124", "stop-sigterm"];
    let entries = journal.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok());
    entries.fold(Log::default(), |mut log, entry| {
        let panic = |l: &&str| l.contains("panicked at");
        let by_old = !old.is_empty() && entry["_SYSTEMD_INVOCATION_ID"] == old;
        let message = message(&entry["MESSAGE"]);
        let lines: Vec<&str> = message.lines().map(str::trim).collect();
        let last = lines.iter().filter(|l| told.iter().any(|t| l.contains(t)) || (by_old && panic(l)));
        log.last_words.extend(last.map(|l| l.to_string()));
        log.panics += if by_old { 0 } else { lines.iter().filter(|l| panic(l)).count() };
        log
    })
}

/// journalctl writes a message with unprintable bytes, such as colours, as a list of numbers.
fn message(value: &Value) -> String {
    let byte = |b: &Value| b.as_u64().and_then(|b| u8::try_from(b).ok());
    let bytes = || value.as_array().into_iter().flatten().filter_map(byte).collect::<Vec<u8>>();
    value.as_str().map_or_else(|| String::from_utf8_lossy(&bytes()).into_owned(), str::to_owned)
}

#[derive(Debug, PartialEq)]
pub enum Next {
    /// The new version runs with all its adapters.
    Finish,
    /// It runs, but an adapter that ran before does not.
    Return,
    /// The rollout script ended without the new version, or nobody knows how.
    Report,
}

/// What to do after the restart. `ours`: the version of this rollout still runs; one that somebody installed
/// by hand meanwhile is never taken back.
pub fn next(result: &Value, missing: &[String], ours: bool) -> Next {
    match (result["state"] == "completed" && ours, missing.is_empty()) {
        (true, true) => Next::Finish,
        (true, false) => Next::Return,
        (false, _) => Next::Report,
    }
}

/// The adapters that ran before the restart, by the program each must run after it. Two owners of one
/// program of which one ran are one adapter to wait for.
pub fn expected<'a>(
    moves: impl Iterator<Item = (&'a str, &'a str, &'a str)>,
    ran: &[String],
    listed: &[String],
) -> Vec<String> {
    let mut left = ran.to_vec();
    let mut runs = |from: &str| left.iter().position(|r| r == from).map(|at| left.swap_remove(at)).is_some();
    moves.filter(|(from, _, instance)| !listed.iter().any(|name| name.as_str() == *instance) && runs(from))
        .map(|(_, to, _)| to.to_owned()).collect()
}

/// What a person should look at after the restart; nothing when all is well.
pub fn attention(result: &Value, missing: &[String], panics: usize) -> Vec<String> {
    let state = result["state"].as_str().unwrap_or("unknown");
    let mut notes = Vec::new();
    if state != "completed" {
        let why = ["error", "reason"].iter().find_map(|k| result[k].as_str()).unwrap_or("no reason given");
        notes.push(format!("the rollout ended as {state}: {why}"));
    }
    notes.extend(missing.iter().map(|p| format!("not running: {p}")));
    if panics > 0 {
        notes.push(format!("{panics} panics in the log since the restart"));
    }
    notes
}

#[cfg(test)]
#[path = "plan_tests.rs"]
mod tests;
