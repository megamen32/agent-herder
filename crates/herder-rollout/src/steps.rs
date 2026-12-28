//! The order of a rollout. Everything up to `apply` leaves the running service alone.
use crate::edge::{self, Place, Res};
use crate::ui;
use crate::plan::{self, Launch, Release};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// A release that is ready to start: checked, built into the catalog, not running yet.
pub struct Ready {
    pub sha: String,
    pub previous: String,
    pub args: Vec<String>,
    pub moves: Vec<Move>,
    /// The runs of workflows, as herder keeps them.
    pub jobs: PathBuf,
}

/// An adapter that gets the new version of its program.
pub struct Move {
    pub from: String,
    pub to: String,
    pub log: PathBuf,
}

pub fn say(line: &str) {
    use std::io::Write;
    // Whoever started us may be gone by now; that must not stop the rollout.
    let _ = writeln!(std::io::stdout(), "{line}");
}

pub fn running(place: &Place) -> Res<String> {
    let config = edge::json(&place.catalog().join("node-config.json"))?;
    let sha = config["sourceSha"].as_str().unwrap_or_default();
    plan::is_sha(sha).then(|| sha.to_owned()).ok_or("the running version is unknown".to_owned())
}

pub fn target(sha: Option<&str>) -> Res<plan::Build> {
    let filter = sha.map_or("branch=main&status=success".to_owned(), |s| format!("head_sha={s}"));
    let path = format!("actions/workflows/fleet-session.yml/runs?per_page=30&{filter}");
    plan::green_build(&edge::github(&path)?, sha)
}

pub fn prepare(place: &Place, build: &plan::Build, previous: &str, drop: &[String]) -> Res<Ready> {
    let work = place.work(&build.sha);
    edge::private_dir(&work)?;
    download(&work, build)?;
    let bin = work.join("bin");
    let mut launch = plan::launch(&edge::read(&place.dropin())?)?;
    let dropped = leave_out(&mut launch, drop)?;
    sources(place, &build.sha)?;
    let (selected, moves) = move_owners(place, &launch, &build.sha, previous, &bin)?;
    let config = work.join("process-input.json");
    let mut input = edge::json(Path::new(&launch.process_config))?;
    input["worker"] = Value::from(edge::text(&bin.join("herder_process_worker")));
    edge::write(&config, input.to_string().as_bytes(), 0o600)?;
    let catalog = edge::text(&place.catalog());
    let release = Release {
        sha: &build.sha, previous, unit: edge::UNIT, catalog: &catalog,
        launch: &launch, selected: &selected, dropped: &dropped,
    };
    let common = plan::build_args(&release, &edge::text(&bin), &edge::text(&config));
    for action in ["build", "green"] {
        let extra = ["--apply", action, "--sha", &build.sha].map(str::to_owned);
        let said = script(place, "dev-release.py", &[common.clone(), extra.to_vec()].concat())?;
        if said["state"] != "green" {
            return Err(format!("the release did not pass \"{action}\": {said}"));
        }
        say(&format!("{action}: ok"));
    }
    let args = plan::rollout_args(&release);
    let said = script(place, "rollout-rust-http.py", &args)?;
    if said["state"] != "planned" {
        return Err(format!("the rollout refuses this plan: {said}"));
    }
    if let Some(taken) = said["occupied"].as_str() {
        say(&format!("warning: {taken}"));
    }
    let beside = launch.profiles.iter().map(|p| Path::new(p).with_file_name("state.workflow-jobs.json"));
    let jobs = beside.into_iter().find(|p| p.exists()).unwrap_or_default();
    Ok(Ready { sha: build.sha.clone(), previous: previous.to_owned(), args, moves, jobs })
}

fn download(work: &Path, build: &plan::Build) -> Res<()> {
    let (bin, ui) = (work.join("bin"), work.join("ui"));
    let done = work.join("downloaded");
    if done.exists() {
        say("the build is already here");
        return Ok(());
    }
    let list = edge::github(&format!("actions/runs/{}/artifacts?per_page=100", build.run))?;
    edge::fetch(&plan::artifact(&list, plan::UI)?, &ui)?;
    edge::fetch(&plan::artifact(&list, plan::BINARIES)?, &bin)?;
    let packed = bin.join("release-binaries.tar.zst");
    edge::run("tar", &["--zstd", "-C", &edge::text(&bin), "-xf", &edge::text(&packed)])?;
    let _ = std::fs::remove_file(&packed);
    let source = edge::read(&bin.join("SOURCE_SHA"))?;
    if source.trim() != build.sha {
        return Err(format!("the programs were built from {}, not from {}", source.trim(), build.sha));
    }
    for (name, sum) in plan::sums(&edge::read(&bin.join("SHA256SUMS"))?) {
        let path = bin.join(&name);
        if edge::sha256(&path)? != sum {
            return Err(format!("{name} differs from its checksum"));
        }
        edge::install(&path, &path)?;
    }
    edge::write(&done, b"", 0o600)?;
    say(&format!("downloaded CI run {} of {}", build.run, build.sha));
    Ok(())
}

/// The rollout scripts come from the version that is being installed.
fn sources(place: &Place, sha: &str) -> Res<()> {
    let (repo, tree) = (edge::text(&place.repo()), edge::text(&place.sources()));
    edge::run("git", &["-C", &repo, "fetch", "--quiet", "origin", "main"])?;
    if place.sources().exists() {
        edge::run("git", &["-C", &tree, "checkout", "--quiet", "--detach", sha])?;
    } else {
        edge::run("git", &["-C", &repo, "worktree", "add", "--quiet", "--detach", &tree, sha])?;
    }
    Ok(())
}

/// Gives every owner that runs a program of the previous release the same program of the new one.
/// Takes the named owners out of the start. Their profile and database stay, so the old start line brings them back.
fn leave_out(launch: &mut Launch, drop: &[String]) -> Res<Vec<String>> {
    if drop.is_empty() {
        return Ok(vec![]);
    }
    let name = |path: &String| Ok(edge::json(Path::new(path))?["owner"]["instance"].as_str().map(str::to_owned));
    let instances = launch.profiles.iter().map(name).collect::<Res<Vec<_>>>()?;
    let (stay, gone) = plan::drop_owners(&launch.profiles, &instances, drop)?;
    launch.profiles = stay;
    gone.iter().for_each(|path| say(&format!("left out of the start: {path}")));
    Ok(gone)
}

fn move_owners(place: &Place, launch: &Launch, sha: &str, previous: &str, bin: &Path) -> Res<(Vec<String>, Vec<Move>)> {
    let me = edge::chain(bin)?.first().map_or(0, |a| a.uid);
    let old = programs_of(&place.runners(previous))?;
    let runners = place.runners(sha);
    edge::private_dir(&runners)?;
    let (mut selected, mut moves) = (Vec::new(), Vec::new());
    for path in &launch.profiles {
        let profile = edge::json(Path::new(path))?;
        let program = plan::program(&profile).map(Path::new);
        let name = match program {
            Some(p) => plan::from_release(&edge::text(p), &edge::sha256(p)?, &old),
            None => None,
        };
        let Some(name) = name else {
            selected.push(path.clone());
            continue;
        };
        let next = runners.join(&name);
        edge::install(&bin.join(&name), &next)?;
        let others = plan::untrusted(&edge::chain(&next)?, me);
        if !others.is_empty() {
            return Err(format!("others can replace {}: {}", next.display(), others.join(", ")));
        }
        let (file, bytes) = plan::moved_profile(&profile, &edge::text(&next))?;
        let target = Path::new(path).with_file_name(file);
        edge::write(&target, &bytes, 0o600)?;
        selected.push(edge::text(&target));
        let home = profile["owner"]["code_home"].as_str().unwrap_or_default();
        moves.push(Move {
            from: program.map(edge::text).unwrap_or_default(),
            to: edge::text(&next),
            log: Path::new(home).join("native-diag.log"),
        });
    }
    say(&format!("{} of {} adapters move to the new programs", moves.len(), selected.len()));
    Ok((selected, moves))
}

/// Adapters of herder's own list are changed while the new version runs, without another restart.
/// One that fails keeps its old program, which still works.
fn move_listed(place: &Place, sha: &str) -> Res<Vec<String>> {
    let launch = plan::launch(&edge::read(&place.dropin())?)?;
    let Some(list) = launch.owner_list else { return Ok(vec![]) };
    let list = edge::json(Path::new(&list))?;
    let paths = list["profiles"].as_array().into_iter().flatten().filter_map(Value::as_str);
    let profiles = paths.map(|p| edge::json(Path::new(p))).collect::<Res<Vec<_>>>()?;
    let (runners, bin) = (place.runners(sha), place.work(sha).join("bin"));
    let root = runners.parent().map(edge::text).unwrap_or_default();
    let mut notes = vec![];
    for (name, instances) in plan::listed_moves(&profiles, &root, sha) {
        let next = runners.join(&name);
        edge::install(&bin.join(&name), &next)?;
        let mut args = vec!["update".to_owned(), "--apply".into(), "--unit".into(), edge::UNIT.into(),
            "--runner".into(), edge::text(&next), edge::sha256(&next)?];
        args.extend(instances.iter().flat_map(|i| ["--instance".to_owned(), i.clone()]));
        let said = script(place, "adapter_refresh.py", &args)?;
        let who = instances.join(", ");
        match said["state"].as_str() {
            Some("completed" | "unchanged") => say(&format!("adapters of the list moved: {who}")),
            _ => notes.push(format!("adapters of the list keep their old program ({who}): {said}")),
        }
    }
    Ok(notes)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorkflowDecision { Missing, Current, Update, Attention }

fn workflow_decision(saved: Option<&str>, history: &[String], next: &str) -> WorkflowDecision {
    match saved {
        None => WorkflowDecision::Missing,
        Some(source) if source == next => WorkflowDecision::Current,
        Some(source) if history.iter().any(|known| known == source) => WorkflowDecision::Update,
        Some(_) => WorkflowDecision::Attention,
    }
}

#[derive(Debug)]
struct ReleaseWorkflow {
    name: String,
    source: String,
    history: Vec<String>,
}

fn git(place: &Place, args: &[String]) -> Res<String> {
    let tree = edge::text(&place.sources());
    let mut full = vec!["-C".to_owned(), tree];
    full.extend_from_slice(args);
    edge::run("git", &full.iter().map(String::as_str).collect::<Vec<_>>())
}

fn release_workflows(place: &Place, target: &str, history: &str, names: &std::collections::BTreeSet<String>) -> Res<Vec<ReleaseWorkflow>> {
    let paths = git(place, &[
        "ls-tree".into(), "-r".into(), "--name-only".into(), target.into(), "--".into(),
        "crates/herder/workflows".into(),
    ])?;
    let mut result = Vec::new();
    for path in paths.lines().filter(|path| path.ends_with(".ts")) {
        let name = Path::new(path).file_stem().and_then(|stem| stem.to_str())
            .ok_or_else(|| format!("workflow filename is not UTF-8: {path}"))?;
        if !names.contains(name) {
            continue;
        }
        let source = git(place, &["show".into(), format!("{target}:{path}")])?;
        let commits = git(place, &[
            "log".into(), "--full-history".into(), "--format=%H".into(), history.into(), "--".into(), path.into(),
        ])?;
        let mut texts = BTreeSet::from([source.clone()]);
        for commit in commits.lines().filter(|commit| !commit.is_empty()) {
            if let Ok(old) = git(place, &["show".into(), format!("{commit}:{path}")]) {
                texts.insert(old);
            }
        }
        result.push(ReleaseWorkflow { name: name.to_owned(), source, history: texts.into_iter().collect() });
    }
    Ok(result)
}

fn sync_saved_workflows(place: &Place, target: &str, history_sha: &str) -> Vec<String> {
    let launch = match edge::read(&place.dropin()).and_then(|text| plan::launch(&text)) {
        Ok(launch) => launch,
        Err(error) => return vec![format!("attention: saved workflows were not checked: {error}")],
    };
    let listed = match edge::mcp_call(&launch.port, &launch.public_origin, "workflow_list", serde_json::json!({})) {
        Ok(result) if result["isError"] != true => match result["structuredContent"]["workflows"].as_array() {
            Some(rows) => rows.clone(),
            None => return vec!["attention: saved workflows could not be listed: response had no workflow list".into()],
        },
        Ok(result) => return vec![format!("attention: saved workflows could not be listed: {result}")],
        Err(error) => return vec![format!("attention: saved workflows could not be listed: {error}")],
    };
    let names = listed.iter().filter(|item| item["builtin"] != true)
        .filter_map(|item| item["name"].as_str().map(str::to_owned)).collect::<std::collections::BTreeSet<_>>();
    let releases = match release_workflows(place, target, history_sha, &names) {
        Ok(releases) => releases,
        Err(error) => return vec![format!("attention: saved workflows were not checked: {error}")],
    };
    let mut notes = Vec::new();
    for release in releases {
        let definition = match edge::mcp_call(&launch.port, &launch.public_origin, "workflow_get", serde_json::json!({"name": release.name})) {
            Ok(result) if result["isError"] != true => result["structuredContent"]["workflow"].clone(),
            Ok(result) => {
                notes.push(format!("attention: saved workflow {} could not be read: {result}", release.name));
                continue;
            }
            Err(error) => {
                notes.push(format!("attention: saved workflow {} could not be read: {error}", release.name));
                continue;
            }
        };
        let saved = definition["source"].as_str().unwrap_or_default();
        match workflow_decision(Some(saved), &release.history, &release.source) {
            WorkflowDecision::Missing | WorkflowDecision::Current => {}
            WorkflowDecision::Attention => notes.push(format!(
                "attention: saved workflow {} differs from its file history; left unchanged", release.name
            )),
            WorkflowDecision::Update => {
                let Some(revision) = definition["revision"].as_u64() else {
                    notes.push(format!("attention: saved workflow {} has no revision; left unchanged", release.name));
                    continue;
                };
                let mut params = serde_json::json!({
                    "name": release.name,
                    "source": release.source,
                    "expected_revision": revision,
                });
                if let Some(triggers) = definition.get("triggers").filter(|value| !value.is_null()) {
                    params["triggers"] = triggers.clone();
                }
                let result = edge::mcp_call(&launch.port, &launch.public_origin, "workflow_save", params);
                match result {
                    Ok(result) if result["isError"] != true => say(&format!("saved workflow updated: {}", release.name)),
                    Ok(result) if result.to_string().contains("workflow_revision_conflict") => notes.push(format!(
                        "attention: saved workflow {} update conflicted; left unchanged", release.name
                    )),
                    Ok(result) => notes.push(format!(
                        "attention: saved workflow {} update failed; outcome unknown: {result}", release.name
                    )),
                    Err(error) => notes.push(format!(
                        "attention: saved workflow {} update failed; outcome unknown: {error}", release.name
                    )),
                }
            }
        }
    }
    notes
}

fn programs_of(folder: &Path) -> Res<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for entry in edge::at(folder, std::fs::read_dir(folder))?.flatten() {
        out.insert(entry.file_name().to_string_lossy().into_owned(), edge::sha256(&entry.path())?);
    }
    Ok(out)
}

fn script(place: &Place, name: &str, args: &[String]) -> Res<Value> {
    let file = place.sources().join("deploy/fleet").join(name);
    let args = [&[edge::text(&file)], args].concat();
    let (_, out, err) = edge::output(edge::command("python3", &args).current_dir(place.sources()))?;
    match plan::answer(&out) {
        Value::Null => Err(format!("{name} gave no answer: {}", err.trim())),
        said => Ok(said),
    }
}

/// The one restart. The script itself returns to the previous version if the new one does not settle;
/// an adapter that ran before and does not come up again is a reason to return as well.
pub fn apply(place: &Place, ready: &Ready) -> Res<bool> {
    let before = calm(ready)?;
    let ran = children(place);
    say(&format!("restarting: {} -> {}", ready.previous, ready.sha));
    let (since, old) = (now()?, edge::invocation().unwrap_or_default());
    let args = [ready.args.clone(), vec!["--apply".to_owned()]].concat();
    let result = script(place, "rollout-rust-http.py", &args)?;
    let expected = plan::expected(ready.moves.iter().map(|m| (m.from.as_str(), m.to.as_str())), &ran);
    let missing = if result["state"] == "completed" { missing(place, &expected) } else { vec![] };
    let log = plan::log(&journal(since), &old);
    log.last_words.iter().for_each(|l| say(&format!("the old version: {l}")));
    let mut notes = plan::attention(&result, &missing, log.panics);
    notes.extend(plan::harmed(&before, &jobs(&ready.jobs)));
    let next = plan::next(&result, &missing, running(place)? == ready.sha);
    if next == plan::Next::Finish {
        notes.extend(web_ui(place, &ready.sha));
        own_copy(place, &ready.sha);
        notes.extend(move_listed(place, &ready.sha).unwrap_or_else(|e| vec![format!("the adapters of the list: {e}")]));
        for note in sync_saved_workflows(place, &ready.sha, &ready.sha) {
            say(&note);
        }
    }
    notes.iter().for_each(|n| say(&format!("attention: {n}")));
    if next == plan::Next::Return {
        say("an adapter did not come up: returning to the version before");
        back(place)?;
        return Ok(false);
    }
    say(&format!("now running: {}", running(place)?));
    Ok(notes.is_empty())
}

fn now() -> Res<u64> {
    let clock = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    clock.map(|t| t.as_secs()).map_err(|e| e.to_string())
}

fn jobs(file: &Path) -> plan::Jobs {
    edge::json(file).map(|f| plan::jobs(&f)).unwrap_or_default()
}

/// Waits for a moment in which the restart cuts nothing, within bounds, and says which runs are open.
fn calm(ready: &Ready) -> Res<plan::Jobs> {
    let start = now()?;
    let mut told = String::new();
    loop {
        let (time, jobs) = (now()?, jobs(&ready.jobs));
        let sending = ready.moves.iter().any(|m| edge::read(&m.log).is_ok_and(|log| plan::sending(&log, time)));
        let Some(why) = plan::not_yet(sending, &jobs, time.saturating_sub(start)) else { return Ok(jobs) };
        if why != told {
            say(&format!("waiting: {why}"));
            told = why;
        }
        std::thread::sleep(Duration::from_secs(3));
    }
}

fn children(place: &Place) -> Vec<String> {
    edge::main_pid().map(|pid| edge::child_programs(place, &pid)).unwrap_or_default()
}

/// Adapters start one after another, so an absent one is looked for again for three minutes.
fn missing(place: &Place, expected: &[String]) -> Vec<String> {
    let mut left = plan::not_running(expected, &children(place));
    for _ in 0..18 {
        if left.is_empty() {
            break;
        }
        std::thread::sleep(place.pause);
        left = plan::not_running(expected, &children(place));
    }
    left
}

fn journal(since: u64) -> String {
    let since = format!("@{since}");
    edge::run("journalctl", &["--user", "-u", edge::UNIT, "--since", &since, "-o", "json"]).unwrap_or_default()
}

fn web_ui(place: &Place, sha: &str) -> Option<String> {
    ui::publish(place, sha, &place.work(sha).join("ui")).err().map(|e| format!("the web UI: {e}"))
}

/// The next rollout is made by the command of the version that now runs.
fn own_copy(place: &Place, sha: &str) {
    let new = place.work(sha).join("bin/herder-rollout");
    let own = place.home.join(".local/bin/herder-rollout");
    if new.exists() {
        let folder = own.parent().map_or(Ok(()), std::fs::create_dir_all);
        if let Err(error) = edge::at(&own, folder).and_then(|()| edge::install(&new, &own)) {
            say(&format!("warning: this command was not updated: {error}"));
        }
    }
}

pub fn back(place: &Place) -> Res<bool> {
    let before = running(place)?;
    let launch = plan::launch(&edge::read(&place.dropin())?)?;
    let args = ["--catalog", &edge::text(&place.catalog()), "--port", &launch.port, "rollback", "--apply"];
    let result = script(place, "dev-release.py", &args.map(str::to_owned))?;
    let good = result["state"] == "green";
    if !good {
        say(&format!("attention: the return failed: {result}"));
    }
    let now = running(place)?;
    if good && now != before {
        for note in sync_saved_workflows(place, &now, &before) {
            say(&note);
        }
    }
    let note = web_ui(place, &now);
    note.iter().for_each(|n| say(&format!("attention: {n}")));
    say(&format!("now running: {now}"));
    Ok(good && note.is_none())
}

#[cfg(test)]
mod workflow_reconcile_tests {
    use super::*;

    #[test]
    fn saved_workflow_decision_table() {
        for (saved, history, next, expected) in [
            (None, vec!["old"], "new", WorkflowDecision::Missing),
            (Some("new"), vec!["old", "new"], "new", WorkflowDecision::Current),
            (Some("old"), vec!["old", "older"], "new", WorkflowDecision::Update),
            (Some("older"), vec!["old", "older"], "new", WorkflowDecision::Update),
            (Some("manual"), vec!["old"], "new", WorkflowDecision::Attention),
        ] {
            let history = history.into_iter().map(str::to_owned).collect::<Vec<_>>();
            assert_eq!(workflow_decision(saved, &history, next), expected);
        }
    }
}
