//! CI-mark advice is advisory. Run the scanner shipped with this binary, not
//! a repository's working-copy executable, against its committed metadata.
use super::ci_marks_prefilter::might_need_touch;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    io::{Read, Seek, SeekFrom},
    os::unix::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const SCANNER: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../scripts/ci_marks.py"
));
const MAX_PATHS: usize = 8;
const MAX_OUTPUT: u64 = 16 * 1024;

fn edit_paths(input: &Value) -> Vec<&str> {
    let Some(tool) = input["tool_name"].as_str() else {
        return vec![];
    };
    let args = &input["tool_input"];
    let mut paths = BTreeSet::new();
    if matches!(
        tool,
        "Edit" | "MultiEdit" | "Write" | "edit" | "multiedit" | "write"
    ) {
        for key in ["file_path", "filePath", "path"] {
            if let Some(path) = args[key].as_str() {
                paths.insert(path);
            }
        }
    } else if matches!(tool, "apply_patch" | "patch") {
        if let Some(patch) = args["command"]
            .as_str()
            .or_else(|| args["patch"].as_str())
            .or_else(|| args["patchText"].as_str())
            .or_else(|| args.as_str())
        {
            for line in patch.lines() {
                for prefix in [
                    "*** Update File: ",
                    "*** Add File: ",
                    "*** Delete File: ",
                    "*** Move to: ",
                ] {
                    if let Some(path) = line.strip_prefix(prefix) {
                        paths.insert(path);
                    }
                }
                if paths.len() >= MAX_PATHS {
                    break;
                }
            }
        }
    }
    paths
        .into_iter()
        .filter(|p| valid_path(p))
        .take(MAX_PATHS)
        .collect()
}

fn valid_path(path: &str) -> bool {
    !path.is_empty() && path.len() <= 4096 && !path.chars().any(char::is_control)
}

fn managed_python_patch(name: &str, version: &str, platform: &str) -> Option<u32> {
    let (release, abi) = name.strip_prefix("cpython-")?.split_once(platform)?;
    if abi.is_empty() {
        return None;
    }
    match release.strip_prefix(version)? {
        "" => Some(0), // uv's optional minor-version symlink
        suffix => {
            let patch = suffix.strip_prefix('.')?;
            if !patch.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            patch.parse().ok()
        }
    }
}

// Some deployed Ubuntu hosts still ship Python 3.10 as `python3`. Pick an
// installed 3.11+ interpreter without executing a project's shim or using uv
// to download anything during a hook.
fn python_in(managed: Option<&Path>) -> Option<std::path::PathBuf> {
    let managed: Vec<_> = managed
        .filter(|path| path.is_absolute())
        .and_then(|path| path.read_dir().ok())
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .collect();
    let platform = format!("-{}-{}-", std::env::consts::OS, std::env::consts::ARCH);
    for minor in (11..=15).rev() {
        let version = format!("3.{minor}");
        let executable = format!("python{version}");
        for root in ["/usr/local/bin", "/opt/homebrew/bin", "/usr/bin"] {
            let path = Path::new(root).join(&executable);
            if path.is_file() {
                return Some(path);
            }
        }
        if let Some((_, path)) = managed
            .iter()
            .filter_map(|entry| {
                let name = entry.file_name();
                let patch = managed_python_patch(name.to_str()?, &version, &platform)?;
                let path = entry.path().join("bin").join(&executable);
                path.is_file().then_some((patch, path))
            })
            .max()
        {
            return Some(path);
        }
    }
    None
}

fn path_punctuation(c: char) -> bool {
    matches!(
        c,
        '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' | '"' | '\'' | ':' | ',' | ';' | '!' | '?'
    )
}

fn mentioned_paths<'a>(parts: &[&'a str]) -> Vec<&'a str> {
    let mut paths = Vec::new();
    for (index, fragment) in parts.iter().flat_map(|text| text.split('`').enumerate()) {
        let quoted = index % 2 == 1;
        let words = if quoted {
            vec![fragment.trim()]
        } else {
            fragment.split_whitespace().collect()
        };
        for word in words {
            let word = if quoted {
                word
            } else {
                word.trim_start_matches(path_punctuation)
                    .trim_end_matches(|c| path_punctuation(c) || c == '.')
            };
            if valid_path(word)
                && !word.contains("://")
                && !word.starts_with("//")
                && (quoted
                    || word.contains(['/', '.'])
                    || matches!(word, "Dockerfile" | "Makefile"))
                && !paths.contains(&word)
            {
                paths.push(word);
                if paths.len() == MAX_PATHS {
                    return paths;
                }
            }
        }
    }
    paths
}

pub(in crate::application) fn brief(
    cwd: &Path,
    parts: &[&str],
    deadline: Instant,
) -> Option<String> {
    let paths = mentioned_paths(parts);
    scanner(cwd, &["list", "--brief"], &paths, deadline).filter(|text| !text.is_empty())
}

fn scanner(cwd: &Path, mode: &[&str], paths: &[&str], deadline: Instant) -> Option<String> {
    if !cwd.is_absolute() || paths.is_empty() || Instant::now() >= deadline {
        return None;
    }
    let mut file = tempfile::tempfile().ok()?;
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let managed = home
        .as_deref()
        .map(|home| home.join(".local/share/uv/python"));
    let python = python_in(managed.as_deref()).unwrap_or_else(|| "python3".into());
    let mut command = Command::new(python);
    command
        .args(["-I", "-B", "-c", SCANNER])
        .args(mode)
        .arg("--")
        .args(paths)
        .current_dir(cwd)
        .env("PATH", "/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin")
        .env("GIT_CONFIG_COUNT", "2")
        .env("GIT_CONFIG_KEY_0", "core.fsmonitor")
        .env("GIT_CONFIG_VALUE_0", "false")
        .env("GIT_CONFIG_KEY_1", "core.hooksPath")
        .env("GIT_CONFIG_VALUE_1", "/dev/null")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::from(file.try_clone().ok()?))
        .stderr(Stdio::null())
        .process_group(0);
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("GIT_")
            && !matches!(
                name.to_str(),
                Some(
                    "GIT_CONFIG_COUNT"
                        | "GIT_CONFIG_KEY_0"
                        | "GIT_CONFIG_VALUE_0"
                        | "GIT_CONFIG_KEY_1"
                        | "GIT_CONFIG_VALUE_1"
                        | "GIT_NO_LAZY_FETCH"
                        | "GIT_NO_REPLACE_OBJECTS"
                        | "GIT_TERMINAL_PROMPT"
                )
            )
        {
            command.env_remove(name);
        }
    }
    let mut child = command.spawn().ok()?;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                // The group belongs to the scanner and its git children.
                unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
                let _ = child.wait();
                return None;
            }
        }
    };
    if !status.success() {
        return None;
    }
    file.seek(SeekFrom::Start(0)).ok()?;
    let mut output = String::new();
    file.take(MAX_OUTPUT + 1).read_to_string(&mut output).ok()?;
    (output.len() as u64 <= MAX_OUTPUT).then(|| output.trim().to_owned())
}

pub(super) fn hook(input: &Value, deadline: Instant) -> Value {
    let paths = edit_paths(input);
    let Some(cwd) = input["cwd"].as_str().map(Path::new) else {
        return json!({});
    };
    if !cwd.is_absolute() || might_need_touch(cwd, &paths) == Some(false) {
        return json!({});
    }
    match scanner(cwd, &["touch"], &paths, deadline).filter(|text| !text.is_empty()) {
        Some(text) => json!({"hookSpecificOutput":{"additionalContext":text}}),
        None => json!({}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uv_python_directory_names_accept_full_patch_versions_and_aliases() {
        for (name, expected) in [
            ("cpython-3.11-linux-x86_64-gnu", Some(0)),
            ("cpython-3.11.9-linux-x86_64-gnu", Some(9)),
            ("cpython-3.11.15-linux-x86_64-gnu", Some(15)),
            ("cpython-3.110.15-linux-x86_64-gnu", None),
            ("cpython-3.11.15-linux-aarch64-gnu", None),
            ("cpython-3.11.15-linux-x86_64-", None),
            ("cpython-3.11.15rc1-linux-x86_64-gnu", None),
            ("pypy-3.11.15-linux-x86_64-gnu", None),
        ] {
            assert_eq!(
                managed_python_patch(name, "3.11", "-linux-x86_64-"),
                expected,
                "{name}"
            );
        }
    }

    #[test]
    fn only_native_edit_paths_are_candidates() {
        for (tool, args, expected) in [
            ("Edit", json!({"file_path":"old.py"}), vec!["old.py"]),
            ("Read", json!({"file_path":"old.py"}), vec![]),
            ("mcp__Edit", json!({"file_path":"old.py"}), vec![]),
            (
                "apply_patch",
                json!({"command":"*** Update File: old.py\n+*** Add File: not-a-header\n*** Move to: new.py"}),
                vec!["new.py", "old.py"],
            ),
            ("patch", json!({"patchText":"*** Delete File: old.py"}), vec!["old.py"]),
            ("write", json!({"filePath":"bad\nname"}), vec![]),
        ] {
            assert_eq!(
                edit_paths(&json!({"tool_name":tool,"tool_input":args})),
                expected
            );
        }
    }

    #[test]
    fn only_item_path_mentions_are_candidates() {
        assert_eq!(
            mentioned_paths(&[
                "Edit `directory with space/old.rs` and (fresh.py).",
                "Then ./src/. See https://example.com/a. Also [old.rs], and `(quoted).py`. "
            ]),
            ["directory with space/old.rs", "fresh.py", "./src/", "old.rs", "(quoted).py"]
        );
    }

    #[test]
    fn invalid_paths_are_skipped() {
        assert!(valid_path("a path/with spaces"));
        assert!(!valid_path(""));
        assert!(!valid_path("newline\n"));
        assert!(!valid_path(&"x".repeat(4097)));
    }
}
