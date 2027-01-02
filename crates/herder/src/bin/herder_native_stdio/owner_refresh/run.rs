//! The edge of owner refresh: the watch loop, the reload of the list, the per-instance tasks and
//! the status file. Every decision is made by the pure modules beside this file.
use super::{
    backoff::Failure,
    list,
    plan::{self, Action, Wanted},
    reload::{self, Entry, Unread},
    runner::{Launch, RunnerSpec, runner_args},
    settle::{self, Outcome},
    stamp::{self, Stamp},
    status::{self, Row, State},
};
use crate::local_owner::{
    owner_multi::{LiveOwners, SwapError},
    scoped_profile::{self, OpenedOwner, OwnerProfile},
};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// How often the watched files are stat'ed.
pub const POLL: Duration = Duration::from_secs(3);
/// How long a swap waits for a call in flight (a ChatGPT send may take minutes).
pub const SWAP_PATIENCE: Duration = Duration::from_secs(600);

/// Whether the owner is served through an AHAP runner. A profile may still name a script that
/// herder does not start, because it serves that harness itself.
pub fn runs_ahap(owner: &OwnerProfile) -> bool {
    owner.has_ahap_runner()
        && !owner.has_native_codex_binding()
        && !crate::local_owner::owner_launch::has_native_opencode_binding(owner)
}

/// The launch of an owner's runner, from its profile. None when it has no runner.
pub fn launch_of(owner: &OwnerProfile) -> Option<Launch> {
    if !runs_ahap(owner) {
        return None;
    }
    let spec = RunnerSpec {
        harness: owner.kind.clone(),
        node: owner.node.clone(),
        instance: owner.instance.clone(),
        script: owner
            .ahap_script
            .as_ref()
            .map(|script| script.to_string_lossy().into_owned()),
        direct: owner.ahap_args.clone(),
        lease_writer: owner.lease_writer().is_some(),
        has_runner: owner.has_ahap_runner(),
    };
    runner_args(&spec).ok().map(|args| Launch {
        executable: owner.executable.clone(),
        args,
    })
}

/// What the planner needs to know about one opened profile.
pub fn wanted_of(opened: &OpenedOwner) -> Wanted {
    Wanted {
        instance: opened.owner.instance.clone(),
        principal: opened.owner.principal.clone(),
        fingerprint: opened.fingerprint.clone().unwrap_or_default(),
        // A degraded profile is kept in the roster, but cannot supply a hot-swap launch.
        launch: (!opened.adapter_offline_at_launch()).then(|| launch_of(&opened.owner)).flatten(),
        needs_claim: opened.owner.has_native_codex_binding()
            || crate::local_owner::owner_launch::has_native_opencode_binding(&opened.owner),
    }
}

/// Reads and opens every usable profile of the list. A broken or untrusted list is an error;
/// a broken listed profile is logged and left out.
pub fn load_listed(
    list_path: &Path,
    service_exec: bool,
) -> Result<Vec<(String, PathBuf, OpenedOwner)>, &'static str> {
    let (opened, unread) = open_paths(&read_list(list_path)?, service_exec);
    for (path, why) in &unread {
        log_unread(path, why);
    }
    Ok(opened)
}

fn read_list(list_path: &Path) -> Result<Vec<PathBuf>, &'static str> {
    let text = scoped_profile::read_trusted_text(list_path, list::MAX_LIST_BYTES)
        .map_err(|_| "owner list unreadable or untrusted")?;
    list::parse(&text)
}

fn log_unread(path: &Path, why: &Unread) {
    herder::qlog!("owner list: profile not read path={} cause={}", path.display(), why.reason());
}

/// Opens one listed profile. A busy gate is told apart from a failure.
fn open_listed(path: &Path, service_exec: bool) -> Result<OpenedOwner, Unread> {
    match scoped_profile::open_http_owner(path) {
        Ok(mut opened) => {
            if service_exec {
                opened.enable_service_account_exec();
            }
            Ok(opened)
        }
        Err(error) => {
            let kind = error.downcast_ref::<std::io::Error>().map(std::io::Error::kind);
            Err(if settle::open_is_busy(kind) {
                Unread::Busy
            } else {
                Unread::Failed(error.to_string())
            })
        }
    }
}

type OpenedPaths = (Vec<(String, PathBuf, OpenedOwner)>, Vec<(PathBuf, Unread)>);

fn open_paths(paths: &[PathBuf], service_exec: bool) -> OpenedPaths {
    let (mut ready, mut unread) = (Vec::new(), Vec::new());
    for path in paths {
        match open_listed(path, service_exec) {
            Ok(opened) => ready.push((opened.owner.instance.clone(), path.clone(), opened)),
            Err(why) => unread.push((path.clone(), why)),
        }
    }
    (ready, unread)
}

/// The status file next to the list: `<list>.status.json`.
pub fn status_path(list_path: &Path) -> PathBuf {
    PathBuf::from(format!("{}.status.json", list_path.display()))
}

/// Stat of one file; None when it is missing.
fn stat(path: &Path) -> Option<Stamp> {
    let meta = fs::metadata(path).ok()?;
    Some(stamp::stamp(meta.mtime(), meta.mtime_nsec(), meta.len(), meta.ino()))
}

fn stamp_set(list_path: &Path, listed: &[PathBuf]) -> Vec<Option<Stamp>> {
    std::iter::once(list_path)
        .chain(listed.iter().map(PathBuf::as_path))
        .map(stat)
        .collect()
}

/// Atomic write, mode 0600: a temp file in the same directory, then rename.
fn write_status(path: &Path, text: &str) -> std::io::Result<()> {
    let temp = PathBuf::from(format!("{}.tmp-{}", path.display(), std::process::id()));
    let _ = fs::remove_file(&temp);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)?;
    file.write_all(text.as_bytes())?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    drop(file);
    fs::rename(&temp, path)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
}

/// Configuration of one watch.
pub struct Options {
    pub list: PathBuf,
    /// The `--trusted-owner-profile` arguments: instance, wanted facts, path.
    pub base: Vec<Entry>,
    /// The profiles of the list that the process started with.
    pub listed: Vec<Entry>,
    /// The profiles of the list get the same service-account exec as the arguments.
    pub service_exec: bool,
}

/// The watch loop, as a background task of the running process.
pub fn start(live: LiveOwners, options: Options) {
    live.set_desired_profiles(reload::effective(&options.base, &options.listed).into_iter()
        .map(|(id, want, _)| (id, want.fingerprint)).collect());
    tokio::spawn(watch(live, options));
}

struct Memory {
    failures: HashMap<String, Failure>,
    outcomes: HashMap<String, Outcome>,
    busy: HashSet<String>,
    shown: HashMap<String, (State, Option<String>, u64)>,
    last_document: Option<String>,
}

/// The watched set as the loop last saw it: the effective profiles and the listed paths.
struct Loaded {
    effective: Vec<Entry>,
    listed: Vec<PathBuf>,
    stamps: Option<Vec<Option<Stamp>>>,
    unread: Vec<(PathBuf, Unread)>,
    /// When the list is read again although no file changed.
    retry_at: Option<u64>,
}

async fn watch(live: LiveOwners, options: Options) {
    let (done, mut finished) = tokio::sync::mpsc::unbounded_channel::<(String, Outcome)>();
    let mut interval = tokio::time::interval(POLL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut loaded = Loaded {
        effective: reload::effective(&options.base, &options.listed),
        listed: Vec::new(),
        stamps: None,
        unread: Vec::new(),
        retry_at: None,
    };
    let mut memory = Memory {
        failures: HashMap::new(),
        outcomes: HashMap::new(),
        busy: HashSet::new(),
        shown: HashMap::new(),
        last_document: None,
    };
    let status = status_path(&options.list);
    loop {
        interval.tick().await;
        let mut dirty = false;
        while let Ok((instance, outcome)) = finished.try_recv() {
            dirty = true;
            memory.busy.remove(&instance);
            let previous = memory.failures.get(&instance).copied();
            match settle::settle(previous, &outcome, now_ms()) {
                Some(record) => memory.failures.insert(instance.clone(), record),
                None => memory.failures.remove(&instance),
            };
            if outcome == Outcome::Current {
                memory.outcomes.remove(&instance);
            } else {
                memory.outcomes.insert(instance.clone(), outcome);
            }
        }
        // Stat only: the list is read again when a stamp moved.
        let now_stamps = stamp_set(&options.list, &loaded.listed);
        let changed = loaded.stamps.as_ref().is_none_or(|before| stamp::changed(before, &now_stamps));
        if changed || loaded.retry_at.is_some_and(|at| now_ms() >= at) {
            dirty = true;
            if changed {
                // A changed file resets the backoff of every item, and lets a refused runner try again.
                memory.failures.clear();
            }
            loaded = match reload(&options, &loaded) {
                Some(next) => {
                    live.set_desired_profiles(next.effective.iter().map(|(id, want, _)| (id.clone(), want.fingerprint.clone())).collect());
                    live.set_caller_instances(next.effective.iter().map(|(id, _, _)| id.clone()).collect());
                    next
                }
                // A broken list keeps the set as it was, until the list is fixed.
                None => Loaded { stamps: Some(now_stamps), retry_at: None, ..loaded },
            };
        }
        let waiting_work = !memory.failures.is_empty() || !memory.busy.is_empty() || !memory.outcomes.is_empty();
        let awaiting_native = memory.shown.values().any(|(state, _, _)| *state == State::Failed);
        if !dirty && !waiting_work && !awaiting_native {
            continue;
        }
        let seats = live.seats();
        let wanted: Vec<Wanted> = loaded.effective.iter().map(|(_, want, _)| want.clone()).collect();
        let rows = plan::plan(&seats, &wanted);
        let now = now_ms();
        let starts: Vec<(String, Action)> = plan::startable(
            &rows,
            &memory.busy,
            |name| memory.failures.get(name).copied(),
            now,
        )
        .into_iter()
        .map(|(name, action)| (name.clone(), action.clone()))
        .collect();
        for (instance, action) in starts {
            memory.busy.insert(instance.clone());
            let path = loaded
                .effective
                .iter()
                .find(|(name, _, _)| *name == instance)
                .map(|(_, _, path)| path.clone());
            let live = live.clone();
            let done = done.clone();
            let service_exec = options.service_exec;
            tokio::spawn(async move {
                let outcome = carry_out(&live, &instance, action, path, service_exec).await;
                let _ = done.send((instance, outcome));
            });
        }
        let table = status_table(&rows, &seats, &loaded.effective, &memory, now, &live.active_retries());
        for (instance, state, reason, _) in &table.changed {
            herder::qlog!(
                "owner refresh instance={instance} state={} reason={}",
                state.as_str(),
                reason.as_deref().unwrap_or("-")
            );
        }
        memory.shown = table.shown;
        memory.outcomes.retain(|instance, _| rows.iter().any(|(name, _)| name == instance));
        let document = status::document(&table.rows, &loaded.unread).to_string();
        if memory.last_document.as_deref() != Some(document.as_str()) {
            if let Err(error) = write_status(&status, &document) {
                herder::qlog!("owner refresh status not written path={} cause={error}", status.display());
            }
            memory.last_document = Some(document);
        }
    }
}

/// The rows of the status document, the state each instance shows, and the changes to log.
struct Table {
    rows: Vec<Row>,
    shown: HashMap<String, (State, Option<String>, u64)>,
    changed: Vec<(String, State, Option<String>, u64)>,
}

fn status_table(
    rows: &[(String, Action)],
    seats: &[plan::Seat],
    effective: &[Entry],
    memory: &Memory,
    now: u64,
    retries: &HashMap<String, String>,
) -> Table {
    let mut table = Table { rows: Vec::new(), shown: HashMap::new(), changed: Vec::new() };
    for (instance, action) in rows {
        let seat = seats.iter().find(|seat| seat.instance == *instance);
        let down = seat
            .filter(|seat| !seat.available)
            .map(|seat| seat.reason.clone().unwrap_or_else(|| "adapter unavailable".into()));
        let (state, mut reason) = settle::row_state(
            action,
            memory.busy.contains(instance),
            down.as_deref(),
            memory.outcomes.get(instance),
        );
        // Native owners without a runner cannot reclaim production at refresh.
        // Keep the failure/status and show the next step in its existing reason.
        if state == State::Failed && matches!(action, Action::Keep)
            && seat.is_some_and(|seat| !seat.available && seat.runner == plan::Runner::None)
            && effective.iter().any(|(name, want, _)| name == instance && want.needs_claim
                && retries.get(instance) != Some(&want.fingerprint))
            && let Some(reason) = reason.as_mut()
        {
            reason.push_str("; restart required to retry native startup");
        }
        let at = match memory.shown.get(instance) {
            Some((old_state, old_reason, at)) if *old_state == state && *old_reason == reason => *at,
            _ => {
                table.changed.push((instance.clone(), state, reason.clone(), now));
                now
            }
        };
        table.shown.insert(instance.clone(), (state, reason.clone(), at));
        table.rows.push(Row {
            instance: instance.clone(),
            executable: executable_of(seats, effective, instance),
            runner: seat.map(|seat| seat.runner),
            state,
            reason,
            at_ms: at,
        });
    }
    table
}

/// The executable shown for an instance: the seat's, else the wanted profile's.
fn executable_of(seats: &[plan::Seat], wanted: &[Entry], instance: &str) -> String {
    seats
        .iter()
        .find(|seat| seat.instance == instance)
        .and_then(|seat| seat.launch.as_ref())
        .or_else(|| {
            wanted
                .iter()
                .find(|(name, _, _)| name == instance)
                .and_then(|(_, want, _)| want.launch.as_ref())
        })
        .map_or_else(String::new, |launch| launch.executable.display().to_string())
}

/// Reads the list again and reopens the profiles it names. None when the list cannot be used.
fn reload(options: &Options, before: &Loaded) -> Option<Loaded> {
    let paths = read_list(&options.list)
        .map_err(|reason| herder::qlog!("owner list not reloaded cause={reason}"))
        .ok()?;
    let stamps = stamp_set(&options.list, &paths);
    let (ready, unread) = open_paths(&paths, options.service_exec);
    for (path, why) in unread.iter().filter(|row| !before.unread.contains(row)) {
        log_unread(path, why);
    }
    let opened: Vec<Entry> = ready
        .into_iter()
        .map(|(instance, path, opened)| (instance, wanted_of(&opened), path))
        .collect();
    let listed = reload::carried(&paths, &opened, &before.effective);
    Some(Loaded {
        effective: reload::effective(&options.base, &listed),
        listed: paths,
        stamps: Some(stamps),
        retry_at: reload::retry_at(&unread, now_ms()),
        unread,
    })
}

async fn carry_out(
    live: &LiveOwners,
    instance: &str,
    action: Action,
    path: Option<PathBuf>,
    service_exec: bool,
) -> Outcome {
    match action {
        Action::Swap(launch) => match live.swap(instance, launch, SWAP_PATIENCE).await {
            Ok(()) => Outcome::Current,
            Err(SwapError::Busy) => Outcome::Waiting,
            Err(SwapError::Failed(error)) => Outcome::Failed(error),
            Err(SwapError::Refused(error)) => Outcome::Refused(error),
        },
        Action::Add | Action::Reconnect => {
            let Some(path) = path else {
                return Outcome::Failed("profile path unknown".into());
            };
            let opened = match tokio::task::spawn_blocking(move || open_listed(&path, service_exec)).await {
                Ok(Ok(opened)) => opened,
                Ok(Err(Unread::Busy)) => return Outcome::Waiting,
                Ok(Err(Unread::Failed(error))) => return Outcome::Failed(error),
                Err(error) => return Outcome::Failed(error.to_string()),
            };
            let result = if action == Action::Add {
                live.add(opened).await
            } else {
                live.reconnect(opened).await
            };
            match result {
                Ok(()) => Outcome::Current,
                Err(error) => Outcome::Failed(error),
            }
        }
        _ => Outcome::Current,
    }
}

#[cfg(test)]
#[path = "run_tests.rs"]
mod tests;
