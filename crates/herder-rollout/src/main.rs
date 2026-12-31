//! `herder-rollout`: installs a green main on this machine, checks it and can take it back.
mod edge;
mod plan;
mod steps;
mod ui;

use edge::{Place, Res};
use steps::say;

const HELP: &str = "herder-rollout status            what runs and what is ready to install
herder-rollout plan [SHA]       download, check and build; the running herder stays as it is
herder-rollout apply [SHA]      the same, then one restart, the checks and the web UI
herder-rollout back             return to the version before
plan and apply take --drop-owner INSTANCE: the new start leaves that owner out, its files stay.
Without SHA: the newest main that CI finished green. SHA: all 40 characters.";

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
    let changes = ["plan", "apply-here", "back-here"].contains(&action);
    let _alone = changes.then(|| edge::alone(&place)).transpose()?;
    match action {
        "status" => status(&place),
        "plan" => prepared(&place, sha, &drop).map(|_| true),
        "apply" => {
            let Some(build) = newer(&place, sha)? else { return Ok(true) };
            detached(&place, "apply-here", &build.sha, &drop)
        }
        "back" => detached(&place, "back-here", &steps::running(&place)?, &[]),
        "apply-here" => match prepared(&place, sha, &drop)? {
            Some(ready) => steps::apply(&place, &ready),
            None => Ok(true),
        },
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

/// Runs in a unit of its own: whoever asked may be an agent that herder started, and the restart
/// ends those. The unit's fixed name also keeps a second rollout out.
fn detached(place: &Place, action: &str, sha: &str, drop: &[String]) -> Res<bool> {
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let work = place.work(sha);
    edge::private_dir(&work)?;
    let log = work.join(format!("{action}.log"));
    say(&format!("log: {}", log.display()));
    edge::write(&log, b"", 0o600)?;
    let path = std::env::var("PATH").unwrap_or_default();
    let args = [
        "--user", "--collect", "--wait", "--quiet", "--unit=herder-rollout",
        &format!("--setenv=PATH={path}"),
        &format!("--property=StandardOutput=append:{}", log.display()),
        &format!("--property=StandardError=append:{}", log.display()),
        &edge::text(&me), action,
    ]
    .map(str::to_owned);
    let sha = if action == "apply-here" { vec![sha.to_owned()] } else { vec![] };
    let drop = drop.iter().flat_map(|name| ["--drop-owner".to_owned(), name.clone()]).collect();
    let (good, _, err) = edge::output(&mut edge::command("systemd-run", &[args.to_vec(), sha, drop].concat()))?;
    say(edge::read(&log)?.trim_end());
    if !err.trim().is_empty() {
        say(err.trim());
    }
    Ok(good)
}
