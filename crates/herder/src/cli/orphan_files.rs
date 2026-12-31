//! Offline command for the monthly workflow. Only this adapter accesses disk.
mod opencode;
mod policy;

use policy::{Decision, decide, script_paths, transcript_paths};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs::{self, File, FileType, Metadata, OpenOptions},
    io::{self, Read, Seek, SeekFrom},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::SystemTime,
};

const DAY: u64 = 86_400;
const QUIET_DAYS: u64 = 30;
const MAX_ENTRIES: usize = 100_000;
const MAX_SOURCES: usize = 768; // independent budgets for recent, old and script sources
const MAX_BYTES: usize = 96 * 1024 * 1024;
const SOURCE_TAIL: usize = 512 * 1024;
const ITEM_BYTES: usize = 12_000;

pub fn run(mut args: impl Iterator<Item = OsString>) -> Option<io::Result<()>> {
    if args.next()? != "--orphan-files-preview" {
        return None;
    }
    Some((|| {
        let Some(home) = args.next().filter(|_| args.next().is_none()) else {
            return Err(io::Error::other(
                "usage: --orphan-files-preview ABSOLUTE_HOME",
            ));
        };
        let home = PathBuf::from(home);
        if !home.is_absolute() || home == Path::new("/") {
            return Err(io::Error::other(
                "expected an absolute home directory, not /",
            ));
        }
        let report = scan(&home.canonicalize()?, Path::new("/tmp"), SystemTime::now())?;
        println!("{report}");
        Ok(())
    })())
}

fn age_days(now: SystemTime, modified: SystemTime) -> u64 {
    now.duration_since(modified).unwrap_or_default().as_secs() / DAY
}

fn loose_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    !name.starts_with('.')
        && !name.chars().any(char::is_control)
        && ![
            "secret",
            "password",
            "token",
            "credential",
            "private",
            "gitcrypt",
            "id_rsa",
        ]
        .iter()
        .any(|word| name.contains(word))
        && ![".key", ".pem", ".env", ".pfx", ".p12", ".ovpn"]
            .iter()
            .any(|suffix| name.ends_with(suffix))
}

fn file_kind(path: &Path) -> Option<&'static str> {
    match path.extension()?.to_str()? {
        "jsonl" => Some("JSONL"),
        "sh" | "bash" | "zsh" | "fish" | "py" | "pl" | "rb" | "js" | "mjs" | "ts" => Some("script"),
        _ => None,
    }
}

struct Source {
    path: PathBuf,
    metadata: Metadata,
    modified: SystemTime,
}

fn source(path: PathBuf, uid: u32) -> Option<Source> {
    let metadata = fs::symlink_metadata(&path).ok()?;
    if !metadata.is_file() || metadata.uid() != uid || metadata.nlink() != 1 {
        return None;
    }
    let modified = metadata.modified().ok()?;
    Some(Source {
        path,
        metadata,
        modified,
    })
}

// This also refuses a same-name replacement, symlink, FIFO or device opened
// between discovery and reading. Only the evidence sources are read.
fn read_source(source: &Source, budget: usize) -> io::Result<(String, usize, bool)> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&source.path)?;
    let current = file.metadata()?;
    if !current.is_file()
        || current.uid() != source.metadata.uid()
        || current.nlink() != 1
        || current.dev() != source.metadata.dev()
        || current.ino() != source.metadata.ino()
    {
        return Err(io::Error::other("evidence changed during discovery"));
    }
    let cap = budget.min(SOURCE_TAIL);
    let start = current.len().saturating_sub(cap as u64);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    File::take(file, cap as u64).read_to_end(&mut bytes)?;
    let read = bytes.len();
    let bytes = if start == 0 {
        &bytes[..]
    } else {
        bytes
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(&[][..], |pos| &bytes[pos + 1..])
    };
    let text = String::from_utf8_lossy(bytes);
    Ok((text.into_owned(), read, start != 0))
}

// Restrict the walk to known evidence folders. Directory entries that are
// symlinks are not followed, including the prefixes of configured roots.
fn real_dir(home: &Path, relative: &str) -> io::Result<Option<PathBuf>> {
    let mut path = home.to_path_buf();
    for part in Path::new(relative).components() {
        path.push(part);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return Ok(None),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        }
    }
    Ok(Some(path))
}

#[derive(Default)]
struct Coverage {
    remaining_entries: usize,
    read: usize,
    incomplete: bool,
}

fn walk(
    dir: &Path,
    depth: usize,
    coverage: &mut Coverage,
    visit: &mut impl FnMut(PathBuf, FileType),
) -> io::Result<()> {
    let entries = fs::read_dir(dir)?;
    for entry in entries {
        if coverage.remaining_entries == 0 {
            coverage.incomplete = true;
            break;
        }
        coverage.remaining_entries -= 1;
        let (path, kind) = match entry.and_then(|entry| Ok((entry.path(), entry.file_type()?))) {
            Ok(pair) => pair,
            Err(_) => {
                coverage.incomplete = true;
                continue;
            }
        };
        if kind.is_dir() && depth > 0 {
            if walk(&path, depth - 1, coverage, visit).is_err() {
                coverage.incomplete = true;
            }
        } else if kind.is_file() {
            visit(path, kind);
        }
    }
    Ok(())
}

fn scan(home: &Path, tmp: &Path, now: SystemTime) -> io::Result<Value> {
    let uid = unsafe { libc::geteuid() };
    let mut coverage = Coverage {
        remaining_entries: MAX_ENTRIES,
        ..Coverage::default()
    };
    let (mut loose, mut scripts) = (BTreeMap::new(), Vec::new());
    // Walk home and tmp independently so a busy /tmp cannot starve transcripts.
    for root in [home, tmp] {
        coverage.remaining_entries = MAX_ENTRIES;
        walk(root, 0, &mut coverage, &mut |path, _| {
            let Some(entry) = source(path, uid) else {
                return;
            };
            let age = age_days(now, entry.modified);
            if age >= QUIET_DAYS
                && entry
                    .path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(loose_name)
            {
                loose.insert(entry.path.clone(), age);
            }
            if file_kind(&entry.path) == Some("script") {
                scripts.push(entry);
            }
        })?;
    }
    let (mut old, mut recent) = (Vec::new(), Vec::new());
    for (root, depth, kind) in [
        ("scripts", 0, "script"),
        ("bin", 0, "script"),
        (".local/bin", 0, "script"),
        (".claude/projects", 3, "JSONL"),
        (".claude-rc/projects", 3, "JSONL"),
        (".claude-rc2/projects", 3, "JSONL"),
        (".codex/sessions", 3, "JSONL"),
        (".codex/archived_sessions", 0, "JSONL"),
    ] {
        let dir = match real_dir(home, root) {
            Ok(Some(dir)) => dir,
            Ok(None) => continue,
            Err(_) => {
                coverage.incomplete = true;
                continue;
            }
        };
        coverage.remaining_entries = MAX_ENTRIES;
        if walk(&dir, depth, &mut coverage, &mut |path, _| {
            if file_kind(&path) != Some(kind) {
                return;
            }
            let Some(entry) = source(path, uid) else {
                return;
            };
            if kind == "script" {
                scripts.push(entry);
            } else if age_days(now, entry.modified) < QUIET_DAYS {
                recent.push(entry);
            } else {
                old.push(entry);
            }
        })
        .is_err()
        {
            coverage.incomplete = true;
        }
    }
    let mut history = BTreeMap::new();
    let mut referenced = BTreeSet::new();
    for (mut sources, kind) in [(old, "history"), (recent, "recent"), (scripts, "script")] {
        if loose.is_empty() {
            break;
        }
        sources.sort_unstable_by(|a, b| b.modified.cmp(&a.modified).then(a.path.cmp(&b.path)));
        coverage.incomplete |= sources.len() > MAX_SOURCES;
        let mut budget = MAX_BYTES;
        for entry in sources.into_iter().take(MAX_SOURCES) {
            if budget == 0 {
                coverage.incomplete = true;
                break;
            }
            let Ok((text, used, partial)) = read_source(&entry, budget) else {
                coverage.incomplete = true;
                continue;
            };
            budget -= used;
            coverage.read += 1;
            coverage.incomplete |= partial;
            if kind == "history" {
                for path in transcript_paths(&text, home, &loose, false) {
                    history.entry(path).or_insert_with(|| {
                        entry
                            .path
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned()
                    });
                }
            } else if kind == "recent" {
                referenced.extend(transcript_paths(&text, home, &loose, true));
            } else {
                referenced.extend(script_paths(
                    &text,
                    entry.path.parent().unwrap_or(home),
                    home,
                    &loose,
                ));
            }
        }
    }
    if !loose.is_empty()
        && opencode::observe(
            home,
            now,
            &loose,
            &mut history,
            &mut referenced,
            &mut coverage,
        )
        .is_err()
    {
        coverage.incomplete = true;
    }
    Ok(report(loose, &history, &referenced, &coverage))
}

fn report(
    loose: BTreeMap<PathBuf, u64>,
    history: &BTreeMap<PathBuf, String>,
    referenced: &BTreeSet<PathBuf>,
    coverage: &Coverage,
) -> Value {
    let mut count = 0;
    let mut text = format!(
        "Предпросмотр брошенных файлов: ничего не перемещено и не удалено. Просмотрено источников: {}. \
        Историческое упоминание — повод проверить, а не разрешение на уборку.\n",
        coverage.read,
    );
    if coverage.incomplete {
        text.push_str(
            "Просмотр неполный: часть источников пропущена из-за лимитов или ошибок чтения.\n",
        );
    }
    let checked = loose.len();
    let mut rows = loose.into_iter().collect::<Vec<_>>();
    rows.sort_unstable_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let mut shown = 0;
    for (path, age) in rows {
        let evidence = history.get(&path);
        if let (Decision::Review(reason), Some(session)) = (
            decide(
                age,
                QUIET_DAYS,
                evidence.is_some(),
                referenced.contains(&path),
            ),
            evidence,
        ) {
            count += 1;
            let line = format!("\n- {path:?} — {age} дн.; {reason} ({session:?}).");
            if text.len() + line.len() <= ITEM_BYTES {
                text.push_str(&line);
                shown += 1;
            }
        }
    }
    if count > shown {
        text.push_str(&format!(
            "\n\nНе вошли в напоминание из-за лимита размера: {}.",
            count - shown
        ));
    }
    json!({"review": count, "shown": shown, "checked": checked, "partial": coverage.incomplete, "text": text})
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn classifies_safe_names_sources_and_future_mtimes() {
        assert!(loose_name("left-over.json"));
        assert!(!loose_name("oauth-token.json"));
        assert!(!loose_name(".env"));
        assert_eq!(file_kind(Path::new("session.jsonl")), Some("JSONL"));
        assert_eq!(file_kind(Path::new("read.sh")), Some("script"));
        let epoch = SystemTime::UNIX_EPOCH;
        assert_eq!(age_days(epoch, epoch + Duration::from_secs(DAY)), 0);
        assert_eq!(age_days(epoch + Duration::from_secs(DAY), epoch), 1);
    }

    #[test]
    fn report_is_bounded_and_explains_partial_coverage() {
        let files: BTreeMap<_, _> = (0..100)
            .map(|i| (PathBuf::from(format!("/tmp/f{i}")), 45))
            .collect();
        let history = files
            .keys()
            .cloned()
            .map(|path| (path, "session.jsonl".into()))
            .collect();
        let report = report(
            files,
            &history,
            &BTreeSet::new(),
            &Coverage {
                incomplete: true,
                ..Coverage::default()
            },
        );
        assert_eq!(report["review"], 100);
        assert!(report["shown"].as_u64().unwrap() < 100);
        assert!(
            report["text"]
                .as_str()
                .unwrap()
                .contains("Просмотр неполный")
        );
    }

    #[test]
    fn fixture_reports_abandoned_path_without_touching_any_file() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let canonical = root.path().canonicalize()?;
        let home = canonical.join("home");
        let tmp = canonical.join("tmp");
        let projects = home.join(".claude/projects/demo");
        fs::create_dir_all(&projects)?;
        fs::create_dir(&tmp)?;
        let now = SystemTime::now();
        let before = now - Duration::from_secs(45 * DAY);
        let write = |path: &Path, content: &str, time| -> io::Result<()> {
            fs::write(path, content)?;
            File::open(path)?.set_modified(time)
        };
        let left = tmp.join("left.txt");
        let foreign = home.join("foreign.txt");
        let protected = home.join("protected.txt");
        let busy = tmp.join("busy.txt");
        let oc_left = home.join("oc-left.txt");
        for path in [&left, &foreign, &protected, &busy, &oc_left] {
            write(path, "unchanged", before)?;
        }
        let historical = json!({"type":"assistant","message":{"content":[left, protected, busy]}});
        write(
            &projects.join("old-session.jsonl"),
            &historical.to_string(),
            before,
        )?;
        let opencode = home.join(".local/share/opencode");
        fs::create_dir_all(&opencode)?;
        let db = rusqlite::Connection::open(opencode.join("opencode.db")).unwrap();
        db.execute_batch(
            "CREATE TABLE session_v2(id TEXT, directory TEXT, time_updated INTEGER);
             CREATE TABLE session_message(id TEXT, session_id TEXT, type TEXT, seq INTEGER, data TEXT);
             CREATE TABLE session_part(message_id TEXT, session_id TEXT, ordinal INTEGER, data TEXT);
             INSERT INTO session_message VALUES ('m-recent', 's-recent', 'user', 1, '{}');",
        )
        .unwrap();
        for (id, updated) in [("s-old", before), ("s-recent", now)] {
            db.execute(
                "INSERT INTO session_v2 VALUES (?1, ?2, ?3)",
                rusqlite::params![
                    id,
                    home.to_str().unwrap(),
                    updated.duration_since(SystemTime::UNIX_EPOCH)
                        .unwrap()
                        .as_millis() as i64,
                ],
            )
            .unwrap();
        }
        db.execute(
            "INSERT INTO session_message VALUES ('m-old', 's-old', 'assistant', 1, ?1)",
            [json!({"content":[{"type":"text","text":oc_left}]}).to_string()],
        )
        .unwrap();
        db.execute(
            "INSERT INTO session_part VALUES ('m-recent', 's-recent', 0, ?1)",
            [json!({"type":"text","text":busy}).to_string()],
        )
        .unwrap();
        drop(db);
        write(&home.join("keep.sh"), "cat \"$HOME/protected.txt\"\n", now)?;
        std::os::unix::fs::symlink(&left, tmp.join("symlink.txt"))?;

        let value = scan(&home, &tmp, now)?;
        let text = value["text"].as_str().unwrap();
        assert_eq!(value["review"], 2, "{value}");
        assert_eq!(value["checked"], 5);
        assert_eq!(value["partial"], false);
        assert!(
            text.lines()
                .any(|line| line.contains("/left.txt") && line.contains("old-session.jsonl"))
        );
        assert!(
            text.lines()
                .any(|line| line.contains("/oc-left.txt") && line.contains("OpenCode s-old"))
        );
        for path in [&foreign, &protected, &busy] {
            assert!(!text.contains(path.file_name().unwrap().to_str().unwrap()));
        }
        for path in [&left, &foreign, &protected, &busy, &oc_left] {
            assert_eq!(fs::read_to_string(path)?, "unchanged");
            assert_eq!(fs::metadata(path)?.modified()?, before);
        }
        println!(
            "fixture: review=2 (Claude JSONL + OpenCode v2); foreign, script-referenced and recently referenced files unchanged"
        );
        Ok(())
    }
}
