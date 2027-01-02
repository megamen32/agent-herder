//! CI-mark advice is advisory. Run the scanner shipped with this binary, not
//! a repository's working-copy executable, against its committed metadata.
use serde_json::{json, Value};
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
        if let Some(patch) = args["patch"].as_str().or_else(|| args.as_str()) {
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

fn scanner(cwd: &Path, path: &str, deadline: Instant) -> Option<String> {
    if !cwd.is_absolute() || !valid_path(path) || Instant::now() >= deadline {
        return None;
    }
    let mut file = tempfile::tempfile().ok()?;
    let mut command = Command::new("python3");
    command
        .args(["-I", "-B", "-c", SCANNER, "touch", "--", path])
        .current_dir(cwd)
        .env("PATH", "/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin")
        .env("GIT_CONFIG_COUNT", "2")
        .env("GIT_CONFIG_KEY_0", "core.fsmonitor")
        .env("GIT_CONFIG_VALUE_0", "false")
        .env("GIT_CONFIG_KEY_1", "core.hooksPath")
        .env("GIT_CONFIG_VALUE_1", "/dev/null")
        .env("GIT_NO_LAZY_FETCH", "1")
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

fn advice(cwd: &Path, paths: &[&str], deadline: Instant) -> String {
    paths
        .iter()
        .filter_map(|path| scanner(cwd, path, deadline))
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn hook(input: &Value, deadline: Instant) -> Value {
    let paths = edit_paths(input);
    let Some(cwd) = input["cwd"].as_str().map(Path::new) else {
        return json!({});
    };
    let text = advice(cwd, &paths, deadline);
    if text.is_empty() {
        json!({})
    } else {
        json!({"hookSpecificOutput":{"additionalContext":text}})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_native_edit_paths_are_candidates() {
        for (tool, args, expected) in [
            ("Edit", json!({"file_path":"old.py"}), vec!["old.py"]),
            ("Read", json!({"file_path":"old.py"}), vec![]),
            ("mcp__Edit", json!({"file_path":"old.py"}), vec![]),
            (
                "apply_patch",
                json!({"patch":"*** Update File: old.py\n+*** Add File: not-a-header\n*** Move to: new.py"}),
                vec!["new.py", "old.py"],
            ),
            ("write", json!({"filePath":"bad\nname"}), vec![]),
        ] {
            assert_eq!(
                edit_paths(&json!({"tool_name":tool,"tool_input":args})),
                expected
            );
        }
    }

    #[test]
    fn invalid_paths_are_skipped() {
        assert!(valid_path("a path/with spaces"));
        assert!(!valid_path(""));
        assert!(!valid_path("newline\n"));
        assert!(!valid_path(&"x".repeat(4097)));
    }
}
