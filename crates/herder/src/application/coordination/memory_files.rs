//! File adapter for memory shared with other harnesses.
use super::{
    channel::Code,
    memory_format::{self as format, BriefRow, Document, valid_name},
    memory_fs::Dir,
    memory_record::Memory,
};
use std::{
    fs,
    io::{self, BufRead, BufReader, Read},
    path::{Path, PathBuf},
    time::SystemTime,
};

const INDEX: &str = "MEMORY.md";

pub fn root() -> io::Result<PathBuf> {
    std::env::var_os("AGENT_HERDER_MEMORY_DIR")
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|h| h.join("memory")))
        .filter(|path| !path.as_os_str().is_empty())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "shared memory path is not configured",
            )
        })
}

/// Resolve the same checkout for the CLI and the session hook, without
/// invoking Git. Only repository-local configuration is needed.
pub(super) struct Checkout {
    pub(super) project: String,
    pub(super) current: PathBuf,
    pub(super) primary: PathBuf,
}

impl Checkout {
    pub(super) fn resolve(cwd: &Path) -> io::Result<Self> {
        let cwd = cwd.canonicalize()?;
        if !cwd.is_dir() {
            return Err(io::Error::other("--cwd must be a directory"));
        }
        let repo = match git2::Repository::discover(&cwd) {
            Ok(repo) => Some(repo),
            Err(error) if error.code() == git2::ErrorCode::NotFound => None,
            Err(error) => return Err(io::Error::other(error)),
        };
        let current = repo
            .as_ref()
            .and_then(git2::Repository::workdir)
            .unwrap_or(&cwd)
            .to_owned();
        let common_dir = repo
            .as_ref()
            .map(|repo| repo.commondir().canonicalize())
            .transpose()?;
        let primary = common_dir
            .as_deref()
            .filter(|dir| dir.file_name().is_some_and(|name| name == ".git"))
            .and_then(Path::parent)
            .unwrap_or(&current)
            .to_owned();
        let origin = common_dir
            .and_then(|dir| git2::Config::open(&dir.join("config")).ok())
            .and_then(|config| config.get_string("remote.origin.url").ok());
        let project = format::project_name(origin.as_deref(), &primary).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "invalid project directory")
        })?;
        Ok(Self {
            project,
            current,
            primary,
        })
    }
}

pub(super) fn project(cwd: &Path) -> Option<String> {
    Checkout::resolve(cwd).ok().map(|checkout| checkout.project)
}

pub(super) struct MemoryFiles<'a> {
    root: &'a Path,
    project: &'a str,
}

impl<'a> MemoryFiles<'a> {
    pub(super) fn new(root: &'a Path, project: &'a str) -> Result<Self, Code> {
        valid_name(project)
            .then_some(Self { root, project })
            .ok_or("invalid_topic")
    }

    pub(super) fn project_dir(&self) -> PathBuf {
        self.root.join(self.project)
    }

    pub(super) fn read(&self) -> io::Result<(Vec<Memory>, Vec<String>)> {
        let dir = match Dir::project(self.root, self.project, false) {
            Ok(dir) => dir,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Default::default()),
            Err(error) => return Err(error),
        };
        let mut records = Vec::new();
        let mut bad = Vec::new();
        for entry in fs::read_dir(self.project_dir())? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(id) = name.to_str().and_then(|n| n.strip_suffix(".md")) else {
                continue;
            };
            if format::reserved(id) {
                continue;
            }
            let record = dir.read(&name.to_string_lossy()).ok().and_then(|mut file| {
                let mut text = String::new();
                file.read_to_string(&mut text).ok()?;
                let doc = format::parse_document(&text).ok()?;
                format::memory_from_document(&doc, id).ok()
            });
            match record {
                Some(record) => records.push(record),
                None => bad.push(name.to_string_lossy().into_owned()),
            }
        }
        records.sort_by(|a, b| a.id.cmp(&b.id));
        bad.sort();
        Ok((records, bad))
    }

    pub(super) fn change(
        &self,
        id: &str,
        date: &str,
        decide: impl FnOnce(Option<&Memory>) -> Result<Option<Memory>, Code>,
    ) -> io::Result<Result<Option<Memory>, Code>> {
        if !valid_name(id) {
            return Ok(Err("invalid_memory_id"));
        }
        let dir = Dir::project(self.root, self.project, true)?;
        let _lock = dir.lock()?;
        let name = format!("{id}.md");
        let before = match optional(dir.read(&name))? {
            Some(mut file) => {
                let mut text = String::new();
                file.read_to_string(&mut text)?;
                let Ok(doc) = format::parse_document(&text) else {
                    return Ok(Err("memory_file_unparseable"));
                };
                let Ok(memory) = format::memory_from_document(&doc, id) else {
                    return Ok(Err("memory_file_unparseable"));
                };
                Some((memory, doc))
            }
            None => None,
        };
        let next = match decide(before.as_ref().map(|(memory, _)| memory)) {
            Ok(next) => next,
            Err(code) => return Ok(Err(code)),
        };
        replace(&dir, &name, before.map(|(_, doc)| doc), next.as_ref(), date)?;
        Ok(Ok(next))
    }

    pub(super) fn import(&self, records: Vec<Memory>) -> io::Result<usize> {
        let dir = Dir::project(self.root, self.project, true)?;
        let _lock = dir.lock()?;
        const RECEIPT: &str = ".legacy-memory-imported";
        if optional(dir.read(RECEIPT))?.is_some() {
            return Ok(0);
        }
        let mut written = 0;
        for memory in records {
            let name = format!("{}.md", memory.id);
            if let Some(mut existing) = optional(dir.read(&name))? {
                // Recover an entry if an earlier import stopped after publishing
                // the record but before publishing the index. Keep hand-written lines.
                let mut text = String::new();
                existing.read_to_string(&mut text)?;
                let doc = format::parse_document(&text).map_err(io::Error::other)?;
                format::memory_from_document(&doc, &memory.id).map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        "existing memory file cannot be imported",
                    )
                })?;
                let index = read_index(&dir)?;
                if !index.split(|byte| *byte == b'\n').any(|line| {
                    std::str::from_utf8(line).ok().and_then(format::linked_file)
                        == Some(name.as_str())
                }) {
                    let line = format::index_line(&doc.fields, &name);
                    dir.stage(&format::edit_index(&index, &name, Some(&line)))?
                        .publish(INDEX)?;
                }
            } else {
                let date = memory
                    .at
                    .as_deref()
                    .and_then(|at| at.get(..10))
                    .unwrap_or_default();
                replace(&dir, &name, None, Some(&memory), date)?;
                written += 1;
            }
        }
        dir.stage(b"complete\n")?.publish(RECEIPT)?;
        Ok(written)
    }

    fn brief_rows(&self) -> io::Result<Vec<BriefRow>> {
        let mut index =
            match Dir::project(self.root, self.project, false).and_then(|dir| dir.read(INDEX)) {
                Ok(index) => index,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
                Err(e) => return Err(e),
            };
        let mut bytes = Vec::new();
        // The brief is an index, not a full-text search of the memory files.
        index.read_to_end(&mut bytes)?;
        Ok(bytes
            .split(|byte| *byte == b'\n')
            .filter_map(|line| {
                let line = std::str::from_utf8(line).ok()?.trim_end_matches('\r');
                let name = format::linked_file(line)?;
                let file = dir.read(name).ok();
                let modified = file
                    .as_ref()
                    .and_then(|file| file.metadata().ok()?.modified().ok());
                let stamp = file
                    .and_then(read_header)
                    .and_then(|doc| {
                        format::value(&doc.fields, "modified")
                            .or_else(|| format::value(&doc.fields, "at"))
                            .and_then(|value| value.as_str())
                            .map(format::date_key)
                    })
                    .filter(|date| *date != 0)
                    .or_else(|| {
                        modified.map(|time| {
                            let when: chrono::DateTime<chrono::Utc> = time.into();
                            format::date_key(&when.date_naive().to_string())
                        })
                    })
                    .unwrap_or_default();
                Some((
                    stamp,
                    modified.unwrap_or(SystemTime::UNIX_EPOCH),
                    line.to_owned(),
                ))
            })
            .collect())
    }
}

fn read_header(file: fs::File) -> Option<Document> {
    // Never read the body, and bound the work on broken files with no delimiter.
    let mut reader = BufReader::new(file.take(64 * 1024));
    let mut header = String::new();
    reader.read_line(&mut header).ok()?;
    if header.trim_end_matches(['\r', '\n']) != "---" {
        return None;
    }
    loop {
        let start = header.len();
        if reader.read_line(&mut header).ok()? == 0 {
            return None;
        }
        if header[start..].trim_end_matches(['\r', '\n']) == "---" {
            return format::parse_document(&header).ok();
        }
    }
}

fn optional<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn read_index(dir: &Dir) -> io::Result<Vec<u8>> {
    let mut index = Vec::new();
    if let Some(mut file) = optional(dir.read(INDEX))? {
        file.read_to_end(&mut index)?;
    }
    Ok(index)
}

/// The project lock is held from before the record/index reads to both renames.
fn replace(
    dir: &Dir,
    name: &str,
    before: Option<Document>,
    next: Option<&Memory>,
    date: &str,
) -> io::Result<()> {
    let index = read_index(dir)?;
    let plan = next
        .map(|memory| {
            let fields = format::record_fields(before.map(|doc| doc.fields), memory, date)?;
            let record = format::render_document(&fields, &memory.text)?;
            Ok::<_, serde_yaml_ng::Error>((record, format::index_line(&fields, name)))
        })
        .transpose()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid memory metadata"))?;
    let updated = format::edit_index(&index, name, plan.as_ref().map(|(_, line)| line.as_str()));
    let staged_index = (updated != index)
        .then(|| dir.stage(&updated))
        .transpose()?;
    if let Some((record, _)) = plan {
        dir.stage(record.as_bytes())?.publish(name)?;
        if let Some(index) = staged_index {
            index.publish(INDEX)?;
        }
        Ok(())
    } else {
        // Publish the removal from the index first. If interrupted, the
        // surviving document can still be read and the removal retried.
        if let Some(index) = staged_index {
            index.publish(INDEX)?;
        }
        dir.remove(name)
    }
}

/// Best-effort memory context for the hand-out and first answer.
pub fn records(topic: &str) -> Vec<Memory> {
    root()
        .ok()
        .and_then(|root| {
            MemoryFiles::new(&root, super::lessons::memory_project(topic))
                .ok()?
                .read()
                .ok()
        })
        .map_or_else(Vec::new, |(records, _)| records)
}

/// Local, bounded index of the checkout's project, then common memory.
pub fn brief(cwd: &Path, limit: usize) -> io::Result<String> {
    let root = root()?;
    let checkout = Checkout::resolve(cwd)?;
    brief_in(&root, &checkout.project, false, limit)
}

pub(super) fn brief_in(
    root: &Path,
    project: &str,
    common_only: bool,
    limit: usize,
) -> io::Result<String> {
    let own = if common_only {
        vec![]
    } else {
        MemoryFiles { root, project }.brief_rows()?
    };
    let common = if !common_only && project == "common" {
        vec![]
    } else {
        MemoryFiles {
            root,
            project: "common",
        }
        .brief_rows()?
    };
    Ok(format::render_brief(project, own, common, limit.min(8000)))
}

#[cfg(test)]
#[path = "memory_files_tests.rs"]
mod tests;
