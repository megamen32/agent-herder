//! Reads the journals of OpenCode and Codex and the skills' own files. Read only.
use super::{Project, Skill, Window, uses::{Opened, project_of, skills_opened}};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fs::{self, File},
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    time::{Duration, UNIX_EPOCH},
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

pub(super) struct Look<'a> {
    pub names: &'a BTreeSet<String>,
    pub window: Window,
    /// Folder of each project without links, and as the caller wrote it.
    pub projects: Vec<(Project, String)>,
}

/// The text of a skill and when it was last changed; none when it cannot be read.
pub(super) struct Text {
    pub text: String,
    pub changed: i64,
}

fn real(folder: &str) -> String {
    fs::canonicalize(folder).map_or_else(|_| folder.to_owned(), |path| path.to_string_lossy().into_owned())
}

pub(super) fn real_projects(projects: &[Project]) -> Vec<(Project, String)> {
    projects
        .iter()
        .map(|project| (Project { name: project.name.clone(), folder: real(&project.folder) }, project.folder.clone()))
        .collect()
}

impl Look<'_> {
    fn project(&self, folder: Option<&str>) -> Option<String> {
        let roots: Vec<_> = self.projects.iter().map(|(project, _)| project.clone()).collect();
        let found = project_of(&real(folder?), &roots)?;
        self.projects.iter().find(|(project, _)| project.folder.trim_end_matches('/') == found).map(|(_, written)| written.clone())
    }

    fn opened(&self, call: (&str, &Value), chat: &str, folder: Option<&str>, at: i64) -> Vec<Opened> {
        let skills = skills_opened(call.0, call.1, self.names);
        let project = if skills.is_empty() { None } else { self.project(folder) };
        skills
            .into_iter()
            .map(|skill| Opened { skill, chat: chat.to_owned(), project: project.clone(), at })
            .collect()
    }
}

pub(super) fn opencode(path: &Path, look: &Look) -> Result<Vec<Opened>> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(Duration::from_secs(30))?;
    let has = |table: &str| db.query_row("SELECT count(*) FROM sqlite_master WHERE type='table' AND name=?1", [table], |row| row.get::<_, i64>(0));
    let mut opened = Vec::new();
    let mut read = false;
    // Tools lay inside assistant messages before they became rows of session_part; both kinds of chat are there.
    for (table, kinds) in [("session_part", "'tool'"), ("session_message", "'tool','shell','assistant'")] {
        if has(table)? == 0 {
            continue;
        }
        read = true;
        let mut query = db.prepare(&format!(
            "SELECT r.session_id, r.time_created, CAST(r.data AS TEXT), s.directory, r.type
             FROM {table} r LEFT JOIN session_v2 s ON s.id = r.session_id
             WHERE r.type IN ({kinds}) AND r.time_created BETWEEN ?1 AND ?2
               AND CAST(r.data AS TEXT) LIKE '%skill%'"
        ))?;
        let mut rows = query.query([look.window.from, look.window.to])?;
        while let Some(row) = rows.next()? {
            let (chat, at): (String, i64) = (row.get(0)?, row.get(1)?);
            let (body, folder, kind): (String, Option<String>, String) = (row.get(2)?, row.get(3)?, row.get(4)?);
            let Ok(body) = serde_json::from_str::<Value>(&body) else { continue };
            let chat = format!("opencode:{chat}");
            opened.extend(opencode_calls(&kind, &body).into_iter().flat_map(|call| look.opened(call, &chat, folder.as_deref(), at)));
        }
    }
    if read { Ok(opened) } else { Err("no OpenCode tool tables".into()) }
}

fn opencode_calls<'a>(kind: &str, body: &'a Value) -> Vec<(&'a str, &'a Value)> {
    let tool = |body: &'a Value| (body["name"].as_str().or(body["tool"].as_str()).unwrap_or_default(), &body["state"]["input"]);
    match kind {
        "shell" => vec![("shell", &body["command"])],
        "assistant" => body["content"].as_array().into_iter().flatten().filter(|part| part["type"] == "tool").map(tool).collect(),
        _ => vec![tool(body)],
    }
}

pub(super) fn codex(root: &Path, look: &Look) -> Result<Vec<Opened>> {
    let mut files = Vec::new();
    journals(root, look.window.from, &mut files)?;
    let mut opened = Vec::new();
    for file in files {
        let chat = format!("codex:{}", file.file_stem().unwrap_or_default().to_string_lossy());
        let mut folder: Option<String> = None;
        let mut lines = BufReader::new(File::open(&file)?);
        let mut line = Vec::new();
        while { line.clear(); lines.read_until(b'\n', &mut line)? > 0 } {
            let text = String::from_utf8_lossy(&line);
            // Chats are long: only these two kinds of line are worth parsing.
            if !text.contains("\"session_meta\"") && !text.contains("SKILL.md") && !text.contains("skill\"") {
                continue;
            }
            let Ok(record) = serde_json::from_str::<Value>(&text) else { continue };
            let payload = &record["payload"];
            if record["type"] == "session_meta" {
                folder = payload["cwd"].as_str().map(str::to_owned).or(folder);
                continue;
            }
            let at = record["timestamp"].as_str().and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok()).map(|at| at.timestamp_millis());
            let (Some(at), Some(call)) = (at.filter(|at| (look.window.from..=look.window.to).contains(at)), codex_call(payload)) else {
                continue;
            };
            opened.extend(look.opened(call, &chat, folder.as_deref(), at));
        }
    }
    Ok(opened)
}

fn codex_call(payload: &Value) -> Option<(&str, &Value)> {
    let input = match payload["type"].as_str()? {
        "function_call" => &payload["arguments"],
        "custom_tool_call" => &payload["input"],
        "local_shell_call" => &payload["action"],
        _ => return None,
    };
    Some((payload["name"].as_str().unwrap_or_default(), input))
}

fn changed(path: &Path) -> std::io::Result<i64> {
    let at = fs::metadata(path)?.modified()?;
    Ok(at.duration_since(UNIX_EPOCH).map_or(0, |at| at.as_millis() as i64))
}

/// Every journal changed since `from`, in all folders below.
fn journals(root: &Path, from: i64, into: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            journals(&path, from, into)?;
        } else if path.extension().is_some_and(|end| end == "jsonl") && changed(&path)? >= from {
            into.push(path);
        }
    }
    Ok(())
}

pub(super) fn texts(skills: &[Skill]) -> BTreeMap<String, Text> {
    let read = |skill: &Skill| {
        let source = PathBuf::from(skill.source.as_ref()?);
        let path = if source.is_dir() { source.join("SKILL.md") } else { source };
        Some((skill.name.clone(), Text { text: fs::read_to_string(&path).ok()?, changed: changed(&path).ok()? }))
    };
    skills.iter().filter_map(read).collect()
}
