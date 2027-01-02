//! Read-only inventory for the local disk offload planner. It works while the unit is stopped.
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs,
    io::{self, BufRead},
    path::{Path, PathBuf},
    process::Command,
};

type Paths = BTreeSet<PathBuf>;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const UNIT: &str = "agent-herder.service";

pub(super) fn handle(flag: Option<&OsStr>) -> Result<bool> {
    let dry_run = match flag.and_then(OsStr::to_str) {
        Some("--cleanup-paths") => false,
        Some("--cleanup-dry-run") => true,
        _ => return Ok(false),
    };
    if std::env::args_os().len() != 2 {
        return Err(
            "cleanup command takes no arguments (dry-run reads absolute paths on stdin)".into(),
        );
    }
    let home = std::env::home_dir().ok_or("no user home for agent-herder.service")?;
    let paths = inventory(&home)?;
    if dry_run {
        let protected = paths.iter().flat_map(|p| [p.clone(), resolve(p)]).collect();
        let candidates: Vec<_> = io::stdin().lock().lines().collect::<io::Result<_>>()?;
        for line in &candidates {
            if !Path::new(line).is_absolute() {
                return Err("each cleanup candidate must be an absolute path".into());
            }
        }
        let rows: Vec<_> = candidates.iter().map(|line| {
            let candidate = Path::new(line);
            json!({"path": candidate, "skip": overlaps(candidate, &resolve(candidate), &protected)})
        }).collect();
        println!("{}", json!({"unit": UNIT, "candidates": rows}));
    } else {
        let aliases: BTreeMap<_, _> = paths
            .iter()
            .filter_map(|path| {
                let resolved = resolve(path);
                (resolved != *path).then_some((path, resolved))
            })
            .collect();
        println!(
            "{}",
            json!({"unit": UNIT, "paths": paths, "resolved_aliases": aliases})
        );
    }
    Ok(true)
}

fn systemctl(args: &[&str]) -> Result<String> {
    let output = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .arg(UNIT)
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "systemctl {} {UNIT} failed: {}",
            args[0],
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }
    Ok(String::from_utf8(output.stdout)?)
}

/// A missing final component still has its existing ancestors (possibly symlinked).
fn resolve(path: &Path) -> PathBuf {
    for parent in path.ancestors() {
        if let Ok(physical) = parent.canonicalize()
            && let Ok(tail) = path.strip_prefix(parent)
        {
            return physical.join(tail);
        }
    }
    path.to_owned()
}

/// A move may remove a named path itself or any of its parents, through either spelling.
/// A broad cwd such as the account home does not pin every independently named child.
fn overlaps(candidate: &Path, physical: &Path, protected: &Paths) -> bool {
    protected
        .iter()
        .any(|name| name.starts_with(candidate) || name.starts_with(physical))
}

struct Syntax {
    token: Regex,
    source: Regex,
}

impl Syntax {
    fn new() -> Result<Self> {
        Ok(Self {
            // Path tokens in shell/systemd assignments, including quoted paths.
            // Skip URLs before matching whitespace-delimited tokens.
            token: Regex::new(r#"(?:"[^"\n]*"|'[^'\n]*'|[^\s"'=;|,(){}\[\]<>]+)"#)?,
            source: Regex::new(
                r#"(?m)(--trusted-owner-profile|--owner-profile-list|HERDER_PROCESS_CONFIG)(?:\s+|=)(?:"([^"\n]+)"|'([^'\n]+)'|([^\s;"']+))"#,
            )?,
        })
    }

    fn paths(&self, raw: &str, home: &Path, out: &mut Paths) {
        let expanded = expand(raw, home);
        for m in self.token.find_iter(&expanded) {
            let value = m.as_str().trim_matches(['"', '\'']);
            if let Some(path) =
                literal_path(value.trim_start_matches('-').trim_end_matches([':', '\\']))
            {
                out.insert(path);
            } else if (value.contains('=') || value.contains(' ')) && value != m.as_str() {
                // A quoted environment assignment or a whole quoted shell command.
                self.paths(value, home, out);
            }
        }
    }

    fn sources(
        &self,
        text: &str,
        home: &Path,
        profiles: &mut Paths,
        lists: &mut Paths,
        configs: &mut Paths,
    ) {
        let text = expand(text, home);
        for m in self.source.captures_iter(&text) {
            let Some(name) = (2..=4).find_map(|i| m.get(i)) else {
                continue;
            };
            let Some(path) = literal_path(name.as_str()) else {
                continue;
            };
            match &m[1] {
                "--trusted-owner-profile" => profiles.insert(path),
                "--owner-profile-list" => lists.insert(path),
                _ => configs.insert(path),
            };
        }
    }
}

fn literal_path(value: &str) -> Option<PathBuf> {
    (value.starts_with('/') && !value.starts_with("//") && value != "/" && !value.contains("://"))
        .then(|| PathBuf::from(value))
}

fn expand(value: &str, home: &Path) -> String {
    let home = home.to_string_lossy();
    value
        .replace("%h", &home[..])
        .replace("${HOME}", &home[..])
        .replace("$HOME/", &format!("{home}/"))
        .replace("~/", &format!("{home}/"))
}

fn json_paths(value: &Value, home: &Path, syntax: &Syntax, out: &mut Paths) {
    match value {
        Value::String(value) => {
            if let Some(path) = literal_path(&expand(value, home)) {
                out.insert(path);
            } else {
                syntax.paths(value, home, out);
            }
        }
        Value::Array(values) => values.iter().for_each(|v| json_paths(v, home, syntax, out)),
        Value::Object(values) => values
            .values()
            .for_each(|v| json_paths(v, home, syntax, out)),
        _ => {}
    }
}

fn inventory(home: &Path) -> Result<Paths> {
    let syntax = Syntax::new()?;
    // cat includes overridden on-disk lines; show includes loaded settings pending a daemon reload.
    let files = systemctl(&["cat"])?;
    let loaded = systemctl(&[
        "show",
        "-p",
        "ExecStart",
        "-p",
        "ExecStartPre",
        "-p",
        "ExecStartPost",
        "-p",
        "ExecReload",
        "-p",
        "ExecStop",
        "-p",
        "ExecStopPost",
        "-p",
        "Environment",
        "-p",
        "EnvironmentFiles",
        "-p",
        "WorkingDirectory",
        "-p",
        "MainPID",
        "-p",
        "FragmentPath",
        "-p",
        "DropInPaths",
    ])?;
    let mut env_files = Vec::new();
    for line in files.lines().map(str::trim) {
        if let Some(value) = line
            .strip_prefix("EnvironmentFile=")
            .filter(|s| !s.is_empty())
        {
            env_files.push(value.trim_matches('"').to_owned());
        }
    }
    for line in loaded.lines() {
        if let Some(value) = line.strip_prefix("EnvironmentFiles=")
            && let Some((name, optional)) = value.split_once(" (ignore_errors=")
        {
            env_files.push(format!(
                "{}{name}",
                if optional.starts_with("yes") { "-" } else { "" }
            ));
        }
    }

    let mut paths = Paths::new();
    let mut profiles = Paths::new();
    let mut lists = Paths::new();
    let mut configs = Paths::new();
    let mut sources = format!("{files}\n{loaded}");
    for entry in env_files {
        let expanded = expand(entry.trim_start_matches('-').trim_matches('"'), home);
        let path = PathBuf::from(expanded);
        paths.insert(path.clone());
        match fs::read_to_string(&path) {
            Ok(text) => sources.push_str(&format!("\n{text}")),
            Err(error) if entry.starts_with('-') && error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!("environment file {}: {error}", path.display()).into())
            }
        }
    }

    // Use loaded and on-disk arguments even if there is no process. While running, also
    // protect the actual command line, which can still be on an older deployment.
    let pid = loaded
        .lines()
        .find_map(|line| line.strip_prefix("MainPID="))
        .unwrap_or("0");
    if pid != "0" {
        let cmdline = fs::read(format!("/proc/{pid}/cmdline"))?;
        let args = std::str::from_utf8(&cmdline)?.split_terminator('\0');
        let mut flag = "";
        for arg in args {
            if let Some(path) = literal_path(arg) {
                paths.insert(path.clone());
                match flag {
                    "--trusted-owner-profile" => {
                        profiles.insert(path);
                    }
                    "--owner-profile-list" => {
                        lists.insert(path);
                    }
                    _ => {}
                }
            }
            flag = arg;
        }
    }
    syntax.paths(&sources, home, &mut paths);
    syntax.sources(&sources, home, &mut profiles, &mut lists, &mut configs);
    for list in &lists {
        let text = fs::read_to_string(list)
            .map_err(|error| format!("owner list {}: {error}", list.display()))?;
        profiles.extend(
            herder::owner_profile_list::parse(&text)
                .map_err(|error| format!("owner list {}: {error}", list.display()))?,
        );
    }
    paths.extend(lists);
    for path in profiles.into_iter().chain(configs) {
        let text = fs::read_to_string(&path)
            .map_err(|error| format!("configuration {}: {error}", path.display()))?;
        let decoded = serde_json::from_str(&text).map_err(|error| {
            format!(
                "invalid JSON in {} at line {}",
                path.display(),
                error.line()
            )
        })?;
        json_paths(&decoded, home, &syntax, &mut paths);
        paths.insert(path);
    }
    if paths.is_empty() {
        return Err("agent-herder.service yielded no paths".into());
    }
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configuration_names_paths_even_for_a_stopped_runner() {
        let syntax = Syntax::new().unwrap();
        let home = Path::new("/home/u");
        let text = r#"
[Service]
ExecStart=/usr/bin/env HERDER_PROCESS_CONFIG=%h/release/process.json /local/herder-http --trusted-owner-profile "/private/with spaces.conf" --owner-profile-list /private/owners.json
Environment="BIN=%h/adapters/runner" "URL=https://example.test/ignore"
"#;
        let mut paths = Paths::new();
        syntax.paths(text, home, &mut paths);
        assert!(paths.contains(Path::new("/home/u/adapters/runner")));
        assert!(paths.contains(Path::new("/private/with spaces.conf")));
        assert!(!paths.contains(Path::new("/ignore")));
        let mut lists = Paths::new();
        let mut profiles = Paths::new();
        let mut configs = Paths::new();
        syntax.sources(text, home, &mut profiles, &mut lists, &mut configs);
        assert_eq!(profiles, ["/private/with spaces.conf".into()].into());
        assert_eq!(lists, ["/private/owners.json".into()].into());
        assert_eq!(configs, ["/home/u/release/process.json".into()].into());
        json_paths(
            &json!({"owner":{"executable":"/cold space/bin","env":["~/other"]}}),
            home,
            &syntax,
            &mut paths,
        );
        assert!(paths.contains(Path::new("/cold space/bin")));
        assert!(paths.contains(Path::new("/home/u/other")));
    }

    #[test]
    fn cleanup_preserves_whole_path_components_and_physical_aliases() {
        let paths = Paths::from([
            "/home/u".into(),
            "/hot/v1/bin".into(),
            "/archive/v1/bin".into(),
        ]);
        let blocked =
            |path: &str, physical: &str| overlaps(Path::new(path), Path::new(physical), &paths);
        assert!(blocked("/hot/v1", "/hot/v1"));
        assert!(blocked("/alias", "/archive/v1"));
        assert!(blocked("/hot/v1/bin", "/hot/v1/bin"));
        assert!(!blocked("/hot/v10", "/archive/v10"));
        assert!(!blocked("/home/u/unrelated", "/home/u/unrelated"));
    }
}
