//! The shared, plain-file memory used by all harnesses.
use super::channel::Memory;
use serde_yaml_ng::{Mapping, Value};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq)]
pub struct Document {
    pub fields: Mapping,
    pub body: String,
}

pub fn project_name(origin: Option<&str>, fallback: &Path) -> String {
    origin
        .and_then(|url| url.trim_end_matches('/').rsplit('/').next())
        .map(|name| name.trim_end_matches(".git").to_ascii_lowercase())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| {
            fallback
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("project")
                .to_ascii_lowercase()
        })
}

pub fn parse_document(input: &str) -> Result<Document, String> {
    let mut parts = input.splitn(3, "---");
    let _ = parts.next();
    let yaml = parts.next().ok_or("missing front matter")?;
    let body = parts
        .next()
        .ok_or("missing body")?
        .trim_start_matches(['\r', '\n'])
        .to_owned();
    let fields = serde_yaml_ng::from_str(yaml).map_err(|e| e.to_string())?;
    match fields {
        Value::Mapping(fields) => Ok(Document { fields, body }),
        _ => Err("front matter is not a map".into()),
    }
}

pub fn render_document(fields: &Mapping, body: &str) -> Result<String, String> {
    let yaml =
        serde_yaml_ng::to_string(&Value::Mapping(fields.clone())).map_err(|e| e.to_string())?;
    Ok(format!(
        "---\n{}---\n\n{}\n",
        yaml.trim_end(),
        body.trim_end()
    ))
}

pub fn index_line(fields: &Mapping, file: &str) -> String {
    let title = fields
        .get(Value::String("name".into()))
        .and_then(Value::as_str)
        .unwrap_or(file);
    let description = fields
        .get(Value::String("description".into()))
        .and_then(Value::as_str)
        .unwrap_or("");
    format!("- [{}]({}): {}", title, file, description)
}

pub fn parse_index(input: &str) -> Vec<String> {
    input
        .lines()
        .filter(|line| line.starts_with("- ["))
        .map(str::to_owned)
        .collect()
}

fn value(fields: &Mapping, key: &str) -> Option<Value> {
    fields.get(Value::String(key.into())).cloned().or_else(|| {
        fields
            .get(Value::String("metadata".into()))
            .and_then(Value::as_mapping)
            .and_then(|m| m.get(Value::String(key.into())).cloned())
    })
}

pub fn memory_from_document(document: &Document, file: &str) -> Result<Memory, String> {
    let mut map = serde_json::Map::new();
    for key in [
        "id", "text", "kind", "source", "anchors", "until", "check", "root", "commit", "from", "at",
    ] {
        if let Some(value) = value(&document.fields, key)
            .or_else(|| (key == "id").then(|| Value::String(file.trim_end_matches(".md").into())))
        {
            map.insert(
                key.into(),
                serde_json::to_value(value).map_err(|e| e.to_string())?,
            );
        }
    }
    if !map.contains_key("text") {
        map.insert("text".into(), document.body.trim().into());
    }
    if !map.contains_key("kind")
        || !matches!(map.get("kind"), Some(serde_json::Value::String(kind)) if ["code", "decision", "lesson", "fact"].contains(&kind.as_str()))
    {
        map.insert("kind".into(), serde_json::json!("fact"));
    }
    if !map.contains_key("anchors") {
        map.insert("anchors".into(), serde_json::json!([]));
    }
    if let Some(serde_json::Value::Array(anchors)) = map.get_mut("anchors") {
        for anchor in anchors.iter_mut() {
            if let serde_json::Value::String(file) = anchor {
                *anchor = serde_json::json!({"file": file, "fragments": []});
            }
        }
    }
    map.entry("from".into())
        .or_insert_with(|| serde_json::json!("file"));
    serde_json::from_value(serde_json::Value::Object(map)).map_err(|e| e.to_string())
}

pub struct MemoryFiles {
    pub root: PathBuf,
    pub project: String,
}

impl MemoryFiles {
    pub fn from_cwd(cwd: &Path) -> Self {
        let root = std::env::var_os("AGENT_HERDER_MEMORY_DIR")
            .map(PathBuf::from)
            .or_else(|| std::env::home_dir().map(|h| h.join("memory")))
            .unwrap_or_else(|| PathBuf::from("memory"));
        let origin = std::process::Command::new("git")
            .args([
                "-C",
                &cwd.display().to_string(),
                "config",
                "--get",
                "remote.origin.url",
            ])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned());
        let project = project_name(origin.as_deref(), cwd);
        Self { root, project }
    }
    pub fn project_dir(&self) -> PathBuf {
        self.root.join(&self.project)
    }
    pub fn read(&self) -> (Vec<(Memory, Document)>, Vec<String>) {
        read_dir(&self.project_dir())
    }
    pub fn write(&self, memory: &Memory, body: &str) -> io::Result<()> {
        fs::create_dir_all(self.project_dir())?;
        let path = self.project_dir().join(format!("{}.md", memory.id));
        let mut fields = match fs::read_to_string(&path)
            .ok()
            .and_then(|s| parse_document(&s).ok())
        {
            Some(d) => d.fields,
            None => Mapping::new(),
        };
        fields.insert(
            Value::String("name".into()),
            Value::String(memory.id.clone()),
        );
        fields.insert(
            Value::String("description".into()),
            Value::String(body.lines().next().unwrap_or(body).to_owned()),
        );
        fields.insert(
            Value::String("modified".into()),
            Value::String(
                chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now())
                    .date_naive()
                    .to_string(),
            ),
        );
        let known = serde_yaml_ng::to_value(memory).map_err(io::Error::other)?;
        if let Value::Mapping(known) = known {
            for (key, value) in known {
                fields.insert(key, value);
            }
        }
        let rendered = render_document(&fields, body).map_err(io::Error::other)?;
        let tmp = path.with_extension("md.tmp");
        fs::write(&tmp, rendered)?;
        fs::rename(tmp, path)?;
        rebuild_index(&self.project_dir())
    }

    pub fn remove(&self, id: &str) -> io::Result<()> {
        let path = self.project_dir().join(format!("{id}.md"));
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        rebuild_index(&self.project_dir())
    }
}

/// Human-facing, bounded summary for `herder memory brief`.
pub fn brief(cwd: &Path, limit: usize) -> String {
    let files = MemoryFiles::from_cwd(cwd);
    let mut lines: Vec<(String, String)> = Vec::new();
    for dir in [files.project_dir(), files.root.join("common")] {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.file_name().and_then(|n| n.to_str()) != Some("MEMORY.md") {
                continue;
            }
            if let Ok(text) = fs::read_to_string(path) {
                for line in parse_index(&text) {
                    let file = line
                        .split("](")
                        .nth(1)
                        .and_then(|rest| rest.split(')').next())
                        .unwrap_or("");
                    let modified = dir
                        .join(file)
                        .is_file()
                        .then(|| fs::read_to_string(dir.join(file)).ok())
                        .flatten()
                        .and_then(|text| parse_document(&text).ok())
                        .and_then(|doc| value(&doc.fields, "modified"))
                        .and_then(|v| v.as_str().map(str::to_owned))
                        .unwrap_or_default();
                    lines.push((modified, line));
                }
            }
        }
    }
    lines.sort_by(|a, b| b.0.cmp(&a.0));
    let header = format!("project: {}\n", files.project);
    let footer = "Read: ~/memory/<project>/MEMORY.md. Write one .md file with front matter, then update MEMORY.md.\n";
    let mut output = header;
    let mut omitted = 0;
    for (_, line) in lines {
        if output.len() + line.len() + footer.len() + 1 <= limit {
            output.push_str(&line);
            output.push('\n');
        } else {
            omitted += 1;
        }
    }
    output.push_str(&format!("left out: {}\n{}", omitted, footer));
    output
}

fn read_dir(dir: &Path) -> (Vec<(Memory, Document)>, Vec<String>) {
    let mut records = Vec::new();
    let mut bad = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return (records, bad);
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.file_name().and_then(|x| x.to_str()) == Some("MEMORY.md") {
            continue;
        }
        if path.extension().and_then(|x| x.to_str()) != Some("md") {
            continue;
        }
        let name = path
            .file_name()
            .and_then(|x| x.to_str())
            .unwrap_or_default()
            .to_owned();
        match fs::read_to_string(&path)
            .ok()
            .and_then(|s| parse_document(&s).ok())
            .and_then(|d| memory_from_document(&d, &name).ok())
        {
            Some(memory) => {
                let d = parse_document(&fs::read_to_string(&path).unwrap_or_default()).unwrap();
                records.push((memory, d));
            }
            None => bad.push(name),
        }
    }
    records.sort_by(|a, b| a.0.id.cmp(&b.0.id));
    (records, bad)
}

fn rebuild_index(dir: &Path) -> io::Result<()> {
    let mut lines = Vec::new();
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|x| x.to_str()) == Some("md") {
                if let Ok(text) = fs::read_to_string(&path) {
                    if let Ok(d) = parse_document(&text) {
                        lines.push(index_line(
                            &d.fields,
                            path.file_name().unwrap().to_str().unwrap(),
                        ));
                    }
                }
            }
        }
    }
    lines.sort();
    fs::write(
        dir.join("MEMORY.md"),
        lines.join("\n") + if lines.is_empty() { "" } else { "\n" },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn origin_names_are_shared_by_worktrees() {
        assert_eq!(
            project_name(
                Some("https://github.com/a/Agent-Herder.git"),
                Path::new("copy")
            ),
            "agent-herder"
        );
    }
    #[test]
    fn unknown_front_matter_survives_render() {
        let d = parse_document("---\nname: x\nmetadata:\n  type: project\nextra: yes\n---\n\nFact")
            .unwrap();
        assert!(render_document(&d.fields, &d.body)
            .unwrap()
            .contains("extra: yes"));
    }
    #[test]
    fn malformed_is_reportable_not_fatal() {
        assert!(parse_document("not memory").is_err());
    }
}
