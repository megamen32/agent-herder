//! `leakwatch fingerprint|seed|once|run`. See docs/leak-watch.md.

use leak_watch::access::{Access, Tell};
use leak_watch::fingerprint::{make, Fingerprints, Matcher};
use leak_watch::git::{list, Account, Checker};
use leak_watch::plan::{to_check, Repo, Seen, State, Task};
use leak_watch::report::{by_place, fresh, text, worth_telling, Finding};
use leak_watch::shape::Shapes;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Error, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

struct Place(PathBuf);

impl Place {
    fn read<T: serde::de::DeserializeOwned + Default>(&self, name: &str) -> io::Result<T> {
        match std::fs::read(self.0.join(name)) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(Error::other),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(T::default()),
            Err(e) => Err(e),
        }
    }

    fn write<T: serde::Serialize>(&self, name: &str, value: &T) -> io::Result<()> {
        let temp = self.0.join(format!("{name}.new"));
        let mut file = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&temp)?;
        file.write_all(&serde_json::to_vec(value)?)?;
        std::fs::rename(temp, self.0.join(name))
    }
}

fn env(name: &str, default: String) -> String {
    std::env::var(name).unwrap_or(default)
}

fn accounts(home: &str) -> Vec<Account> {
    env("LEAKWATCH_ACCOUNTS", format!("{home}/.config/gh")).split(':').map(|p| Account(p.into())).collect()
}

/// Reads {"name": "value"} from stdin, writes only fingerprints. Keeps the key, so old findings stay known.
fn fingerprint(place: &Place) -> io::Result<()> {
    let mut input = String::new();
    io::stdin().read_to_string(&mut input)?;
    let secrets: BTreeMap<String, String> = serde_json::from_str(&input).map_err(|_| Error::other("жду JSON {имя: значение} на входе"))?;
    let old: Fingerprints = place.read("fingerprints.json")?;
    let key = if old.key.is_empty() {
        let mut raw = [0u8; 32];
        std::fs::File::open("/dev/urandom")?.read_exact(&mut raw)?;
        raw.iter().map(|b| format!("{b:02x}")).collect()
    } else {
        old.key
    };
    let prints = make(&secrets, &key);
    place.write("fingerprints.json", &prints)?;
    println!("ключей: {}, слишком простых для проверки: {} ({})", secrets.len(), prints.too_simple.len(), prints.too_simple.join(", "));
    Ok(())
}

/// Tells the owner. Without a command the finding only goes to findings.jsonl and the service log.
fn notify(message: &str) -> io::Result<()> {
    let Ok(command) = std::env::var("LEAKWATCH_NOTIFY") else { return Ok(()) };
    let mut child = Command::new("sh").args(["-c", &command]).stdin(Stdio::piped()).stdout(Stdio::null()).spawn()?;
    child.stdin.take().expect("piped").write_all(message.as_bytes())?;
    if child.wait()?.success() { Ok(()) } else { Err(Error::other("команда уведомления не сработала")) }
}

/// Told first, remembered after: if the owner could not be told, the repository is checked again next round.
fn record(place: &Place, found: Vec<Finding>) -> io::Result<()> {
    let mut known: BTreeSet<String> = place.read("known.json")?;
    for place_found in by_place(found) {
        let new = fresh(place_found, &mut known);
        if new.is_empty() {
            continue;
        }
        if new.iter().any(worth_telling) {
            notify(&text(&new))?;
        }
        println!("{}", text(&new));
        let mut log = std::fs::OpenOptions::new().append(true).create(true).mode(0o600).open(place.0.join("findings.jsonl"))?;
        for f in &new {
            writeln!(log, "{}", serde_json::to_string(f)?)?;
        }
        place.write("known.json", &known)?;
    }
    Ok(())
}

/// One round. A repository that failed keeps its old state and is tried again next time.
/// Fails if GitHub did not give an account's list: nothing in that account was checked.
fn round(place: &Place, accounts: &[Account], all: bool, seed: bool) -> io::Result<()> {
    let prints: Fingerprints = place.read("fingerprints.json")?;
    let cache = place.0.join("cache");
    let checker = Checker { matcher: Matcher::new(&prints), shapes: Shapes::default(), key: &prints.key, cache: &cache };
    let mut state: State = place.read("state.json")?;
    let mut refused = Vec::new();
    for account in accounts {
        let repos: Vec<Repo> = match list(account, all) {
            Ok(repos) => repos,
            Err(e) => {
                refused.push(format!("{}: {}", account.0.display(), e.to_string().trim()));
                continue;
            }
        };
        for (repo, task) in to_check(&repos, &state).into_iter().map(|(r, t)| (r.clone(), t)).collect::<Vec<_>>() {
            let url = repo.url();
            let done = match task {
                Task::Since(before) if !seed => checker.check(account, &repo, &url, &before),
                _ => checker.tips_only(account, &url).map(|t| (Vec::new(), t)),
            };
            match done {
                Ok((found, tips)) => {
                    if let Err(e) = record(place, found) {
                        eprintln!("{}: {e}, повторю", repo.name);
                        continue;
                    }
                    state.insert(repo.name.clone(), Seen { public: repo.public, pushed: repo.pushed.clone(), tips });
                    place.write("state.json", &state)?;
                }
                Err(e) => eprintln!("{}: {e}", repo.name),
            }
        }
    }
    if refused.is_empty() { Ok(()) } else { Err(Error::other(format!("GitHub не дал список репозиториев, они не проверены. {}", refused.join("; ")))) }
}

fn run(place: &Place, accounts: &[Account]) -> io::Result<()> {
    let every = Duration::from_secs(env("LEAKWATCH_EVERY", "60".into()).parse().map_err(Error::other)?);
    let mut full: Option<Instant> = None;
    let mut access = Access::default();
    let start = Instant::now();
    loop {
        // Once an hour every repository: catches what a short list missed and repositories that became public.
        let all = full.is_none_or(|t| t.elapsed() > Duration::from_secs(3600));
        let result = round(place, accounts, all, false);
        match &result {
            Err(e) => eprintln!("проверка: {e}"),
            Ok(()) if all => full = Some(Instant::now()),
            Ok(()) => {}
        }
        let (next, tell) = access.after(result.is_ok(), start.elapsed());
        let sent = match (tell, &result) {
            (Some(Tell::Lost), Err(e)) => notify(&format!("Проверка GitHub на утечки не работает уже 15 минут: {e}")),
            (Some(Tell::Back), _) => notify("Проверка GitHub на утечки снова работает, пропущенные пуши проверены."),
            _ => Ok(()),
        };
        match sent {
            Ok(()) => access = next,
            Err(e) => eprintln!("{e}, повторю"),
        }
        std::thread::sleep(every);
    }
}

fn main() -> io::Result<()> {
    let home = env("HOME", "/".into());
    let dir = env("LEAKWATCH_STATE", format!("{home}/.local/state/leakwatch"));
    std::fs::create_dir_all(Path::new(&dir).join("cache"))?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    let place = Place(dir.into());
    match std::env::args().nth(1).as_deref() {
        Some("fingerprint") => fingerprint(&place),
        Some("seed") => round(&place, &accounts(&home), true, true),
        Some("once") => round(&place, &accounts(&home), true, false),
        Some("run") => run(&place, &accounts(&home)),
        _ => Err(Error::other("команды: fingerprint, seed, once, run")),
    }
}
