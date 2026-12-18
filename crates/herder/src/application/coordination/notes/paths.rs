use super::*;

pub(super) fn normal(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                normalized.pop();
            }
            Component::CurDir => {}
            _ => normalized.push(part),
        }
    }
    normalized
}

pub(super) fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

pub(super) fn absolute(path: &str, local: bool) -> Result<String> {
    let raw = required(path, 4096)?;
    let expanded = if local && (raw == "~" || raw.starts_with("~/")) {
        PathBuf::from(std::env::var_os("HOME").ok_or(Error("invalid_workspace"))?)
            .join(raw.trim_start_matches('~').trim_start_matches('/'))
    } else {
        PathBuf::from(raw)
    };
    if !expanded.is_absolute() || raw.chars().any(char::is_control) {
        return Err(Error("invalid_workspace"));
    }
    Ok(normal(&expanded).to_string_lossy().into_owned())
}

pub(super) fn paths(values: Vec<String>, cwd: Option<&str>) -> Result<Vec<String>> {
    if values.len() > 64 {
        return Err(Error("invalid_arguments"));
    }
    let mut paths = Vec::new();
    for p in &values {
        let p = required(p, 4096)?;
        let p = if Path::new(p).is_absolute() {
            let absolute = normal(Path::new(p));
            let relative = cwd
                .and_then(|cwd| absolute.strip_prefix(cwd).ok())
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(&absolute);
            relative.to_string_lossy().into_owned()
        } else {
            p.strip_prefix("./").unwrap_or(p).to_owned()
        };
        if !paths.contains(&p) {
            paths.push(p);
        }
    }
    Ok(paths)
}

pub(super) fn expires(now: i64, ttl: Option<u64>) -> Result<i64> {
    let ttl = ttl.unwrap_or(1800);
    if !(60..=604_800).contains(&ttl) {
        return Err(Error("invalid_ttl"));
    }
    Ok(now + ttl as i64 * 1000)
}
