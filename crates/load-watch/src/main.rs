//! Command line of the watch.

use load_watch::cli::{self, Action, Target};
use load_watch::permit::{self, Permit};
use load_watch::store::{now_ms, zone_offset_s, Store};
use load_watch::{fleet, report, service, watch};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

type Fallible<T> = Result<T, Box<dyn std::error::Error>>;

fn home() -> PathBuf {
    std::env::var_os("HOME").map_or_else(|| "/".into(), PathBuf::from)
}

fn hostname() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: the buffer is as long as the length passed, less the final zero byte.
    unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len() - 1) };
    let end = buf.iter().position(|b| *b == 0).unwrap_or(0);
    String::from_utf8_lossy(&buf[..end]).trim_end_matches(".local").to_string()
}

fn status(store: &Store) -> Fallible<String> {
    let now = now_ms();
    let records = store.last_day(now);
    let last = records.iter().map(|r| r.end_ms).max();
    let state = if service::running() { "работает" } else { "ОСТАНОВЛЕН" };
    let last = last.map_or("замеров ещё нет, первый через 5 минут после старта".to_string(), |ms| {
        format!("последний замер {} мин назад", (now - ms) / 60_000)
    });
    let me = records.iter().flat_map(|r| &r.rows).filter(|r| r.who == "сервис loadwatch" || r.what.starts_with("loadwatch"));
    let secs: f64 = records.iter().map(|r| r.secs).sum();
    let own = me.map(|r| r.cpu_s).fold(0.0, |a, b| a + b) / secs.max(1.0) * 100.0;
    let active = store.permits()?.iter().filter(|p| p.active(now)).count();
    Ok(format!("{}: {state}, {last}, сам ест {own:.1}% одного ядра, разрешений: {active}\n", hostname()))
}

fn allowed(store: &Store) -> Fallible<String> {
    let now = now_ms();
    let list: Vec<String> = store
        .permits()?
        .iter()
        .filter(|p| p.active(now))
        .map(|p| format!("{}: {}, {}\n", hostname(), p.pattern, report::until(p, zone_offset_s())))
        .collect();
    Ok(if list.is_empty() { format!("{}: разрешений нет\n", hostname()) } else { list.concat() })
}

fn perform(action: Action, store: &Store) -> Fallible<String> {
    let now = now_ms();
    match action {
        Action::Who => {
            let report = report::build(&store.last_day(now), &store.permits()?, now);
            Ok(report::text(&hostname(), &report, zone_offset_s()))
        }
        Action::Status => status(store),
        Action::Allowed => allowed(store),
        Action::Allow { pattern, ttl_ms, why } => {
            let new = Permit { pattern, until_ms: ttl_ms.map(|t| now + t), why };
            store.save_permits(&permit::granted(&store.permits()?, new, now))?;
            allowed(store)
        }
        Action::Deny { pattern } => {
            store.save_permits(&permit::revoked(&store.permits()?, &pattern))?;
            allowed(store)
        }
        Action::Start => service::start().map_err(Into::into).and_then(|()| status(store)),
        Action::Stop => service::stop().map_err(Into::into).and_then(|()| status(store)),
        Action::Install => {
            std::fs::create_dir_all(&store.dir)?;
            let exe = std::env::current_exe()?;
            service::install(&exe.to_string_lossy(), &store.dir.to_string_lossy())?;
            status(store)
        }
        Action::Run => watch::run(store),
        Action::Sample { until_eof } => {
            let record = watch::sample(|| {
                if until_eof {
                    eprintln!("ready");
                    let _ = std::io::copy(&mut std::io::stdin(), &mut std::io::sink());
                } else {
                    std::thread::sleep(Duration::from_secs(10));
                }
            });
            Ok(serde_json::to_string(&record)? + "\n")
        }
    }
}

fn on_machines(target: Target, args: &[String]) -> Fallible<bool> {
    let path = home().join(".config/loadwatch/machines");
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let chosen: Vec<_> =
        fleet::parse(&text).into_iter().filter(|m| matches!(target, Target::All) || target == Target::One(&m.name)).collect();
    if chosen.is_empty() {
        return Err(format!("нет такой машины в {}", path.display()).into());
    }
    let asked: Vec<_> = chosen.into_iter().map(|m| (args.to_vec(), m)).collect();
    let threads: Vec<_> = asked.into_iter().map(|(args, m)| std::thread::spawn(move || fleet::ask(&m, &args))).collect();
    let mut all_fine = true;
    for thread in threads {
        let (text, fine) = thread.join().map_err(|_| "сбой опроса машины")?;
        println!("{text}");
        all_fine &= fine;
    }
    Ok(all_fine)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dir = std::env::var_os("LOADWATCH_STATE").map_or_else(|| home().join(".local/state/loadwatch"), PathBuf::from);
    let done = || -> Fallible<bool> {
        let (target, rest) = cli::target(&args)?;
        let action = cli::action(&rest)?;
        if target != Target::Here {
            return on_machines(target, &rest);
        }
        print!("{}", perform(action, &Store { dir })?);
        Ok(true)
    };
    match done() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(2)
        }
    }
}
