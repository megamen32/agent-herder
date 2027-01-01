//! `herder-rollout`: installs a green main on this machine, checks it and can take it back.
mod edge;
mod owner_storage;
mod plan;
mod steps;
mod ui;

use edge::{Place, Res};
use steps::say;

const HELP: &str = "herder-rollout status            what runs and what is ready to install
herder-rollout plan [SHA]       download, check and build; the running herder stays as it is
herder-rollout apply [SHA]      the same, then one restart, the checks and the web UI
herder-rollout auto             automatically apply a new green main once
herder-rollout back             return to the version before
plan and apply take --drop-owner INSTANCE: the new start leaves that owner out, its files stay.
Without SHA: the newest main with green Linux CI. SHA: all 40 characters.";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args == ["--version"] {
        println!("{}", option_env!("HERDER_RELEASE_VERSION").unwrap_or("local"));
        return;
    }
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let code = match run(&words) {
        Ok(true) => 0,
        Ok(false) => 1,
        Err(error) => {
            say(&format!("stopped: {error}"));
            2
        }
    };
    std::process::exit(code);
}

fn run(words: &[&str]) -> Res<bool> {
    let place = Place::from_env()?;
    let plan::Asked { action, sha, drop } = plan::asked(words).ok_or(format!("unknown arguments\n{HELP}"))?;
    let changes = ["plan", "apply-here", "auto-here", "back-here"].contains(&action);
    let _alone = changes.then(|| edge::alone(&place)).transpose()?;
    match action {
        "status" => status(&place),
        "plan" => prepared(&place, sha, &drop).map(|_| true),
        "apply" => {
            let Some(build) = newer(&place, sha)? else { return Ok(true) };
            detached(&place, "apply-here", &build.sha, &drop)
        }
        "auto" if sha.is_none() => {
            let Some(build) = newer(&place, None)? else { return Ok(true) };
            if started(&place, &build.sha)? {
                return Ok(true);
            }
            detached(&place, "auto-here", &build.sha, &[])
        }
        "back" => detached(&place, "back-here", &steps::running(&place)?, &[]),
        "apply-here" => match prepared(&place, sha, &drop)? {
            Some(ready) => activate(&place, &ready),
            None => Ok(true),
        },
        "auto-here" => auto_here(&place, sha),
        "back-here" => steps::back(&place),
        _ => Err(format!("unknown command {action}\n{HELP}")),
    }
}

fn status(place: &Place) -> Res<bool> {
    say(&format!("running: {}", steps::running(place)?));
    say(&format!("newest green main: {}", steps::target(None)?.sha));
    Ok(true)
}

fn newer(place: &Place, sha: Option<&str>) -> Res<Option<plan::Build>> {
    let (running, build) = (steps::running(place)?, steps::target(sha)?);
    if build.sha == running {
        say(&format!("already running: {running}"));
        return Ok(None);
    }
    Ok(Some(build))
}

fn prepared(place: &Place, sha: Option<&str>, drop: &[String]) -> Res<Option<steps::Ready>> {
    let Some(build) = newer(place, sha)? else { return Ok(None) };
    let ready = steps::prepare(place, &build, &steps::running(place)?, drop)?;
    say(&format!("ready: {} -> {}", ready.previous, ready.sha));
    Ok(Some(ready))
}

// Record the restart attempt independently of the snapshot. A failed readiness check
// or a later \`back\` must not make the scheduler restart the same release in a loop.
fn activation_record(place: &Place, sha: &str) -> std::path::PathBuf {
    place.work(sha).join("activation-attempted")
}

fn started(place: &Place, sha: &str) -> Res<bool> {
    let path = activation_record(place, sha);
    let exists = edge::at(&path, path.try_exists())?;
    if exists {
        say(&format!("automatic rollout already attempted: {sha}; use apply {sha} to retry"));
    }
    Ok(exists)
}

fn activate(place: &Place, ready: &steps::Ready) -> Res<bool> {
    if let Err(error) = edge::write(&activation_record(place, &ready.sha), b"restart attempted\n", 0o600) {
        say(&format!("warning: could not record the activation attempt: {error}"));
    }
    steps::apply(place, ready)
}

fn auto_here(place: &Place, scheduled: Option<&str>) -> Res<bool> {
    let Some(build) = newer(place, None)? else { return Ok(true) };
    if scheduled != Some(build.sha.as_str()) || started(place, &build.sha)? {
        return Ok(true);
    }
    let running = steps::running(place)?;
    // A green run found behind live is not an update. The regular deploy guard
    // still checks ancestry against the actual live process before activation.
    let comparison = edge::github(&format!("compare/{running}...{}?per_page=1", build.sha))?;
    if comparison["status"] != "ahead" {
        say(&format!("automatic rollout: {} is not ahead of {running}", build.sha));
        return Ok(true);
    }
    let ready = steps::prepare(place, &build, &running, &[])?;
    let record = activation_record(place, &ready.sha);
    edge::write(&record, b"restart attempted\n", 0o600)?;
    edge::sync_directory(&place.work(&ready.sha))?;
    steps::apply(place, &ready)
}

/// Runs in a unit of its own: whoever asked may be an agent that herder started, and the restart
/// ends those. The unit's fixed name also keeps a second rollout out.
fn detached(place: &Place, action: &str, sha: &str, drop: &[String]) -> Res<bool> {
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let work = place.work(sha);
    edge::private_dir(&work)?;
    let log = work.join(format!("{action}.log"));
    say(&format!("log: {}", log.display()));
    let automatic = action == "auto-here";
    if !automatic {
        edge::write(&log, b"", 0o600)?;
    }
    let path = std::env::var("PATH").unwrap_or_default();
    let args = [
        "--user", "--collect", if automatic { "--property=Type=exec" } else { "--wait" },
        "--quiet", "--unit=herder-rollout",
        &format!("--setenv=PATH={path}"),
        &format!("--property=StandardOutput=append:{}", log.display()),
        &format!("--property=StandardError=append:{}", log.display()),
        &edge::text(&me), action,
    ]
    .map(str::to_owned);
    let sha = if ["apply-here", "auto-here"].contains(&action) { vec![sha.to_owned()] } else { vec![] };
    let drop = drop.iter().flat_map(|name| ["--drop-owner".to_owned(), name.clone()]).collect();
    let mut command = edge::command("systemd-run", &[args.to_vec(), sha, drop].concat());
    if automatic {
        command.env("LC_ALL", "C");
    }
    let (good, _, err) = edge::output(&mut command)?;
    if automatic && !good && plan::rollout_unit_conflict(&err) {
        say("automatic rollout: herder-rollout unit already exists; skipping this tick");
        return Ok(true);
    }
    // A scheduled workflow exits on admission, before the unit waits for quiet.
    if !automatic {
        say(edge::read(&log)?.trim_end());
    }
    if !err.trim().is_empty() {
        say(err.trim());
    }
    Ok(good)
}
