mod carrier;
mod compose;
mod io;
mod model;

use carrier::Target;
use io::Result;
use model::{Attempt, Carrier, Job, Next, Outcome, Snapshot, Start};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const HELP: &str = "shared-rollout STATE SECONDS compose /compose.yml SERVICE sha256:ID -- /probe [args]
shared-rollout STATE SECONDS k3s /kubeconfig CONTEXT NS DEPLOYMENT CONTAINER REPO@sha256:DIGEST -- /probe [args]
shared-rollout STATE SECONDS folder /current /releases/NEW UNIT.service -- /probe [args]
shared-rollout status RUN_DIRECTORY
shared-rollout recover RUN_DIRECTORY";

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let code = match run(&args) {
        Ok(code) => code,
        Err(message) => {
            eprintln!("rollout: {message}");
            2
        }
    };
    std::process::exit(code);
}

fn run(args: &[String]) -> Result<i32> {
    match args {
        [cmd] if cmd == "--help" => {
            println!("{HELP}");
            Ok(0)
        }
        [cmd, run] if cmd == "status" => status(Path::new(run)),
        [cmd, run] if cmd == "recover" => launch(&io::private_dir(Path::new(run))?, true),
        [cmd, run] if cmd == "worker" || cmd == "recover-worker" => {
            let run = Path::new(run);
            worker(run, cmd == "recover-worker").inspect_err(|err| event(run, err))
        }
        [state, request @ ..] => submit(Path::new(state), request),
        _ => Err(HELP),
    }
}

fn submit(state: &Path, request: &[String]) -> Result<i32> {
    let cwd = std::env::current_dir().map_err(|_| "cannot resolve project working directory")?;
    let job = model::parse(request, cwd).ok_or(HELP)?;
    let probe = fs::metadata(&job.check[0]).map_err(|_| "project probe is unavailable")?;
    use std::os::unix::fs::PermissionsExt;
    if !probe.is_file() || probe.permissions().mode() & 0o111 == 0 {
        return Err("project probe must be an executable file outside the replaced service");
    }
    let id = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "clock is before epoch")?
        .as_nanos();
    let root = io::private_dir(state)?;
    let run = io::private_dir(&root.join(format!("{id}-{}", std::process::id())))?;
    let me = std::env::current_exe().map_err(|_| "cannot locate watcher executable")?;
    fs::copy(me, run.join("watcher")).map_err(|_| "cannot stage independent watcher")?;
    if let Carrier::Compose { file, .. } = &job.carrier {
        compose::prepare(file, &run)?;
    }
    io::write(&run.join("job.json"), &job)?;
    launch(&run, false)
}

fn launch(run: &Path, recover: bool) -> Result<i32> {
    if run
        .to_str()
        .is_none_or(|p| p.contains(['$', '%', '\n', '\r']))
    {
        return Err("state path cannot be passed safely to the user manager");
    }
    let id = run_id(run)?;
    let short = Duration::from_secs(5);
    let uid = io::text(Command::new("id").arg("-u"), short)?;
    let linger = io::text(
        Command::new("loginctl").args(["show-user", uid.trim(), "--property=Linger", "--value"]),
        short,
    )?;
    if linger.trim() != "yes" {
        return Err("enable user-manager lingering before deploying; no switch attempted");
    }
    println!("rollout receipt: {}", run.display());
    let path = std::env::var("PATH").map_err(|_| "PATH is unavailable")?;
    let launcher = Command::new("systemd-run")
        .args([
            "--user",
            "--wait",
            "--collect",
            "--quiet",
            "--service-type=exec",
            "--property=Restart=on-abnormal",
            "--property=RestartSec=1s",
            "--property=StandardOutput=null",
            "--property=StandardError=null",
            &format!("--unit=shared-rollout-{id}"),
            &format!("--setenv=PATH={path}"),
        ])
        .arg(run.join("watcher"))
        .arg(if recover { "recover-worker" } else { "worker" })
        .arg(run)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let launch = match launcher {
        Err(_) => Launcher::NotInvoked,
        Ok(mut child) => match child.wait() {
            Ok(exit) => Launcher::Exited(exit.code()),
            Err(_) => Launcher::WaitFailed,
        },
    };
    status_after_launch(run, Some(launch))
}

fn run_id(run: &Path) -> Result<&str> {
    let id = run
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("invalid receipt directory")?;
    let Some((time, pid)) = id.split_once('-') else {
        return Err("invalid receipt directory");
    };
    if time.parse::<u128>().is_err() || pid.parse::<u32>().is_err() {
        return Err("invalid receipt directory");
    }
    Ok(id)
}

fn code(outcome: Outcome) -> i32 {
    match outcome {
        Outcome::Accepted => 0,
        Outcome::Restored => 1,
        Outcome::NotStarted => 2,
        Outcome::RestoreFailed => 3,
    }
}

#[derive(Clone, Copy)]
enum Launcher {
    NotInvoked,
    WaitFailed,
    Exited(Option<i32>),
}

fn no_receipt(launch: Option<Launcher>) -> (&'static str, i32) {
    match launch {
        Some(Launcher::NotInvoked) => ("cannot execute systemd-run; this attempt did not start a watcher", 2),
        Some(Launcher::WaitFailed | Launcher::Exited(None)) => (
            "watcher launch unconfirmed: systemd-run wait was interrupted; check status for this run, not a second deploy",
            4,
        ),
        Some(Launcher::Exited(Some(0))) => (
            "systemd-run exited without a terminal receipt; check status for this run, not a second deploy",
            4,
        ),
        Some(Launcher::Exited(Some(_))) => (
            "systemd-run failed without a terminal receipt; check the user manager and status for this run, not a second deploy",
            4,
        ),
        None => ("no terminal receipt yet; check status for this run, not a second deploy", 4),
    }
}

fn status(run: &Path) -> Result<i32> {
    status_after_launch(run, None)
}

fn status_after_launch(run: &Path, launch: Option<Launcher>) -> Result<i32> {
    run_id(run)?;
    if let Ok(report) = fs::read_to_string(run.join("report")) {
        print!("{report}");
    }
    if let Some(result) = io::optional::<Outcome>(&run.join("result.json"))? {
        println!("result: {result:?}");
        return Ok(code(result));
    }
    let (message, code) = no_receipt(launch);
    eprintln!("{message}");
    Ok(code)
}

fn event(run: &Path, line: &str) {
    // A diagnostic write failure must never prevent attempting rollback.
    if let Ok(mut report) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(run.join("report"))
    {
        let _ = writeln!(report, "{line}");
    }
}

fn finish(run: &Path, outcome: Outcome) -> Result<i32> {
    io::write(&run.join("result.json"), &outcome)?;
    Ok(code(outcome))
}

fn worker(run: &Path, recover: bool) -> Result<i32> {
    let id = run_id(run)?;
    let root = run.parent().ok_or("missing state folder")?;
    let _lock = match io::lock(&root.join("lock")) {
        Ok(lock) => lock,
        Err(reason) => {
            event(run, reason);
            // Do not write a terminal receipt for a potentially running worker of this run.
            if !recover && !run.join("snapshot.json").exists() {
                return finish(run, Outcome::NotStarted);
            }
            return Err(reason);
        }
    };
    let result = io::optional::<Outcome>(&run.join("result.json"))?;
    if let Some(outcome) = result
        && (!recover || outcome != Outcome::RestoreFailed)
    {
        return Ok(code(outcome));
    }
    let job: Job = io::read(&run.join("job.json"))?;
    let target = Target {
        carrier: &job.carrier,
        run,
        id,
    };
    let active_file = root.join("active.json");
    let active: Option<String> = io::optional(&active_file)?;
    let earlier = match active.as_deref() {
        Some(other) if other != id && run_id(Path::new(other)).ok() == Some(other) => {
            io::optional(&root.join(other).join("result.json"))?
        }
        _ => None,
    };
    match model::start(active.as_deref(), id, earlier, recover) {
        Start::Block => {
            event(
                run,
                "not switched: another rollout needs recovery; inspect active.json",
            );
            if recover {
                return Err("this is not the active recovery receipt");
            }
            finish(run, Outcome::NotStarted)
        }
        Start::Recover => {
            let saved = io::read(&run.join("snapshot.json"))?;
            event(
                run,
                "candidate: interrupted or previously failed; resuming restoration",
            );
            restore(run, &target, &job, &saved)
        }
        Start::Prepare => {
            let saved = match target.snapshot() {
                Ok(saved) => saved,
                Err(reason) => {
                    event(run, reason);
                    return finish(run, Outcome::NotStarted);
                }
            };
            io::write(&run.join("snapshot.json"), &saved)?;
            io::write(&active_file, &id)?;
            event(run, "previous and candidate recorded; switching candidate");
            let check = match target.switch(&saved, false) {
                Ok(()) => verify(&target, &job, &saved, &saved.candidate),
                Err(reason) => {
                    event(run, reason);
                    Attempt::SwitchFailed
                }
            };
            event(run, &format!("candidate: {check:?}"));
            match model::after_check(false, check) {
                Next::Finish(outcome) => finish(run, outcome),
                Next::Restore => restore(run, &target, &job, &saved),
            }
        }
    }
}

fn restore(run: &Path, target: &Target<'_>, job: &Job, saved: &Snapshot) -> Result<i32> {
    event(run, "restoring recorded previous release");
    let switched = match target.switch(saved, true) {
        Ok(()) => true,
        Err(reason) => {
            event(run, reason);
            false
        }
    };
    let check = verify(target, job, saved, &saved.previous);
    event(run, &format!("previous: {check:?}"));
    let verdict = if switched {
        check
    } else {
        Attempt::SwitchFailed
    };
    let Next::Finish(outcome) = model::after_check(true, verdict) else {
        unreachable!()
    };
    finish(run, outcome)
}

fn verify(target: &Target<'_>, job: &Job, saved: &Snapshot, release: &str) -> Attempt {
    let deadline = Instant::now() + Duration::from_secs(job.seconds);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Attempt::Unavailable;
        }
        if target.ready(saved, release, remaining.min(Duration::from_secs(5))) {
            break;
        }
        std::thread::sleep(
            deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_secs(1)),
        );
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Attempt::TimedOut;
    }
    let mut cmd = Command::new(&job.check[0]);
    cmd.args(&job.check[1..]).current_dir(&job.cwd);
    let observed = io::bounded(&cmd, remaining, false)
        .ok()
        .map(|out| out.status);
    model::probe_attempt(observed, Instant::now().cmp(&deadline))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_receipt_distinguishes_uninvoked_launcher_from_ambiguous_exit() {
        for (launch, code, message) in [
            (None, 4, "no terminal receipt"),
            (Some(Launcher::NotInvoked), 2, "cannot execute systemd-run"),
            (Some(Launcher::WaitFailed), 4, "wait was interrupted"),
            (Some(Launcher::Exited(None)), 4, "wait was interrupted"),
            (
                Some(Launcher::Exited(Some(0))),
                4,
                "exited without a terminal receipt",
            ),
            (
                Some(Launcher::Exited(Some(1))),
                4,
                "failed without a terminal receipt",
            ),
        ] {
            let (got_message, got_code) = no_receipt(launch);
            assert_eq!(got_code, code);
            assert!(got_message.contains(message));
        }
    }

    #[test]
    fn public_receipt_contract() {
        for (result, expected) in [
            (Outcome::Accepted, 0),
            (Outcome::Restored, 1),
            (Outcome::NotStarted, 2),
            (Outcome::RestoreFailed, 3),
        ] {
            assert_eq!(code(result), expected);
        }
        for (path, expected) in [
            ("/state/42-100", Some("42-100")),
            ("/state", None),
            ("/state/a-100", None),
            ("/state/42-100-8", None),
        ] {
            assert_eq!(run_id(Path::new(path)).ok(), expected);
        }
    }
}
