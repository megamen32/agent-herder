//! Edge: where the local request records are, and reading only their new
//! complete lines from a byte cursor.
use std::{
    fs,
    io::{self, BufRead, BufReader, Seek, SeekFrom},
    path::{Path, PathBuf},
};

/// The local records of one home folder.
#[derive(Clone, Debug, Default)]
pub struct Sources {
    /// `~/.codex*/sessions`.
    pub codex: Vec<PathBuf>,
    /// `(account, ~/.claude*/projects)`; the account is the folder name.
    pub claude: Vec<(String, PathBuf)>,
    /// `~/.local/share/opencode/opencode.db`.
    pub opencode: Option<PathBuf>,
    /// Copies of proxy logs, `<herder state>/limit-readings/requests`.
    pub proxy: Option<PathBuf>,
}

impl Sources {
    pub fn under(home: &Path) -> Self {
        let mut out = Self {
            opencode: Some(home.join(".local/share/opencode/opencode.db")),
            proxy: Some(home.join(".local/state/agent-herder/limit-readings/requests")),
            ..Self::default()
        };
        let mut names: Vec<String> = fs::read_dir(home)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        names.sort();
        for name in names {
            if name.starts_with(".codex") {
                out.codex.push(home.join(&name).join("sessions"));
            } else if name.starts_with(".claude") && home.join(&name).join("projects").is_dir() {
                out.claude.push((format!("claude:{name}"), home.join(&name).join("projects")));
            }
        }
        out
    }
}

/// Every `.jsonl` file below `dir` whose name passes `keep`, symlinks skipped.
pub(super) fn files(dir: &Path, keep: &dyn Fn(&str) -> bool) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let Ok(kind) = entry.file_type() else { continue };
            let path = entry.path();
            if kind.is_dir() {
                stack.push(path);
            } else if kind.is_file()
                && path.extension().is_some_and(|x| x == "jsonl")
                && path.file_name().and_then(|n| n.to_str()).is_some_and(keep)
            {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

/// Calls `line` for each complete new line from `offset` and returns the
/// offset after the last complete one. A half-written last line waits for
/// the next pass.
pub(super) fn new_lines(path: &Path, offset: u64, mut line: impl FnMut(&str)) -> io::Result<u64> {
    let mut file = fs::File::open(path)?;
    file.seek(SeekFrom::Start(offset))?;
    let mut reader = BufReader::new(file);
    let mut buffer = Vec::new();
    let mut offset = offset;
    loop {
        buffer.clear();
        let len = reader.read_until(b'\n', &mut buffer)?;
        if len == 0 || buffer.last() != Some(&b'\n') {
            return Ok(offset);
        }
        if let Ok(text) = std::str::from_utf8(&buffer) {
            line(text);
        }
        offset += len as u64;
    }
}
