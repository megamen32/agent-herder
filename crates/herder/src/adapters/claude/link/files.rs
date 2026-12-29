use super::*;
use std::{
    fs, io,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::LazyLock,
};

fn mask(text: &str) -> String {
    static SECRET: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"(?is)-----BEGIN [^-]*PRIVATE KEY-----.*?-----END [^-]*PRIVATE KEY-----|(?:authorization|cookie|set-cookie)\s*[:=][^\r\n]*|(?:bearer\s+|(?:password|passwd|secret|(?:access[_-]?)?token|api[_-]?key)["']?\s*[:=]\s*)(?:"[^"]*"|'[^']*'|[^\s,;]+)|(?:sk-|gh[pousr]_|github_pat_|xox[baprs]-|AKIA)[\w-]+"#).unwrap()
    });
    SECRET.replace_all(text, "[REDACTED]").into_owned()
}

pub(super) fn private(path: &Path) -> io::Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(path) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            let dir = fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
                .open(path)?;
            let stat = dir.metadata()?;
            if stat.uid() != fs::metadata("/proc/self")?.uid() {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            if stat.permissions().mode() & 0o777 != 0o700 {
                dir.set_permissions(fs::Permissions::from_mode(0o700))?;
            }
            Ok(())
        }
        other => other,
    }
}

fn folder(root: &Path, title: &str) -> io::Result<PathBuf> {
    private(root)?;
    let name: String = mask(title)
        .chars()
        .take(48)
        .map(|c| {
            if c.is_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let date = chrono::Utc::now().date_naive();
    for i in 0.. {
        let suffix = if i == 0 {
            String::new()
        } else {
            format!("-{i}")
        };
        let path = root.join(format!("{date}-{name}{suffix}"));
        match fs::DirBuilder::new().mode(0o700).create(&path) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            result => return result.map(|_| path),
        }
    }
    unreachable!()
}

pub(super) fn save(path: &Path, data: &[u8]) -> io::Result<()> {
    use io::Write;
    let mut f = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(data)?;
    f.sync_all()
}

pub(super) fn write(
    root: &Path,
    title: &str,
    account: &str,
    chats: &[Chat],
    issues: &[String],
) -> io::Result<Value> {
    let dir = folder(root, title)?;
    let total: usize = chats.iter().map(|c| c.messages.len()).sum();
    let mut index = format!(
        "# {title}\n\n{} chats, {total} messages. Raw JSON is sensitive and unredacted.\n\n",
        chats.len()
    );
    for chat in chats {
        let key = &chat.key;
        let mut md = format!("# {}\n\n", chat.title);
        for m in &chat.messages {
            let date = m["timestamp"].as_str().unwrap_or("date unknown");
            let author = m["role"].as_str().unwrap_or("unknown");
            let text = m["text"].as_str().unwrap_or_default();
            md.push_str(&format!("## {date} · {author}\n\n{text}\n\n"));
        }
        save(&dir.join(format!("{key}.md")), mask(&md).as_bytes())?;
        let raw = json!({"sensitive":true,"metadata":chat.meta,"data":chat.rows});
        save(
            &dir.join(format!("{key}.json")),
            &serde_json::to_vec_pretty(&raw)?,
        )?;
        index.push_str(&format!(
            "- [{key}]({key}.md) — {} messages · {}\n",
            chat.messages.len(),
            chat.title
        ));
    }
    if !issues.is_empty() {
        index.push_str(&format!("\n## Unread\n\n- {}\n", issues.join("\n- ")))
    }
    save(&dir.join("index.md"), mask(&index).as_bytes())?;
    let mut result = json!({"directory":dir,"account":account,"messages":total,"chats":chats.len(),"unread":issues});
    if total == 0 || !issues.is_empty() {
        result["code"] = json!("claude_export_incomplete")
    }
    Ok(result)
}
