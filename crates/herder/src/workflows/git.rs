use super::*;

/// One sandbox `git()` call is bounded in time; every git argument is assembled by the host.
pub(crate) const GIT_TIMEOUT: Duration = Duration::from_secs(20);

/// One sandbox `herder()` read is bounded in time like an MCP read of the same tool.
pub(crate) const HERDER_READ_TIMEOUT: Duration = Duration::from_secs(20);

pub(crate) const GIT_OUTPUT_LIMIT: usize = 64 * 1024;

pub(crate) const GIT_DIFF_DEFAULT_LIMIT: usize = 120_000;

// Ref and worktree listings grow with the repository; the herder checkout needs tens of KiB.
pub(crate) const GIT_LISTING_LIMIT: usize = 1024 * 1024;

pub(crate) fn git_command(repo: &Path, args: &[&str]) -> tokio::process::Command {
    let path = std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into());
    let mut command = tokio::process::Command::new("git");
    command
        .args([
            "--no-pager",
            "--no-optional-locks",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.pager=cat",
            "-c",
            "core.quotepath=false",
            "-c",
            "diff.external=",
        ])
        .args(args)
        .current_dir(repo)
        .env_clear()
        .env("PATH", path)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C");
    // Dates are reported in local time: git and the host must agree on the zone.
    if let Some(zone) = std::env::var_os("TZ") {
        command.env("TZ", zone);
    }
    command
}

/// One read-only git command with bounded output. The caller bounds the whole call in time;
/// dropping it kills the child.
pub(crate) async fn git(repo: &Path, limit: usize, args: &[&str]) -> Result<String, String> {
    let output = git_command(repo, args)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|error| format!("git could not start: {error}"))?;
    if output.stdout.len() + output.stderr.len() > limit {
        return Err(format!(
            "git {} produced more than {} KiB",
            args[0],
            limit / 1024
        ));
    }
    if !output.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args[0],
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .trim_end()
        .to_owned())
}

pub(crate) async fn read_bounded<R>(mut reader: R, limit: usize) -> io::Result<(Vec<u8>, bool)>
where
    R: AsyncRead + Unpin,
{
    let mut output = Vec::with_capacity(limit.min(8192));
    let mut buffer = [0u8; 8192];
    let mut truncated = false;
    loop {
        let read = reader.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        let available = limit.saturating_sub(output.len());
        let kept = available.min(read);
        output.extend_from_slice(&buffer[..kept]);
        truncated |= kept < read;
    }
    Ok((output, truncated))
}

pub(crate) async fn git_diff_output(
    repo: &Path,
    args: &[&str],
    max_bytes: usize,
) -> Result<(Vec<u8>, bool), String> {
    let mut child = git_command(repo, args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| format!("git diff could not start: {error}"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "git diff stdout was not piped".to_owned())?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| "git diff stderr was not piped".to_owned())?;
    let (stdout, stderr) = tokio::join!(
        read_bounded(stdout, max_bytes),
        read_bounded(stderr, GIT_OUTPUT_LIMIT)
    );
    let status = child
        .wait()
        .await
        .map_err(|error| format!("git diff could not wait: {error}"))?;
    let (stdout, truncated) = stdout.map_err(|error| format!("git diff stdout failed: {error}"))?;
    let stderr = stderr
        .map_err(|error| format!("git diff stderr failed: {error}"))?
        .0;
    if !status.success() {
        return Err(format!(
            "git diff failed: {}",
            String::from_utf8_lossy(&stderr).trim()
        ));
    }
    Ok((stdout, truncated))
}

pub(crate) fn parse_name_status_z(names: &str) -> Vec<(String, String)> {
    let mut parts = names.split('\0').filter(|part| !part.is_empty());
    let mut rows = Vec::new();
    while let Some(status) = parts.next() {
        let path = if status.starts_with(['R', 'C']) {
            parts.next();
            parts.next()
        } else {
            parts.next()
        };
        if let Some(path) = path {
            rows.push((status.to_owned(), path.to_owned()));
        }
    }
    rows
}

pub(crate) fn valid_repo_path(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('-')
        && !Path::new(path).is_absolute()
        && !path.split('/').any(|part| part == "..")
        && !path.chars().any(char::is_control)
}

pub(crate) fn diff_omitted_paths(
    diff: &str,
    limit: usize,
    files: &[String],
    raw_truncated: bool,
) -> Vec<String> {
    let mut headers: Vec<(usize, String)> = diff
        .lines()
        .enumerate()
        .filter_map(|(line, text)| {
            let path = text.strip_prefix("diff --git a/")?.split_once(" b/")?.1;
            let offset = diff.lines().take(line).map(|part| part.len() + 1).sum();
            Some((offset, path.to_owned()))
        })
        .collect();
    headers.sort_by_key(|(offset, _)| *offset);
    files
        .iter()
        .filter(|file| {
            let Some((index, _)) = headers
                .iter()
                .enumerate()
                .find(|(_, (_, path))| path == *file)
            else {
                return true;
            };
            let start = headers[index].0;
            let end = headers
                .get(index + 1)
                .map(|header| header.0)
                .unwrap_or(diff.len());
            start >= limit || end > limit || (raw_truncated && index + 1 == headers.len())
        })
        .cloned()
        .collect()
}

pub(crate) async fn git_diff(
    repo_path: &str,
    base: &str,
    head: &str,
    files: Option<Vec<String>>,
    max_bytes: usize,
    full: bool,
) -> Result<Value, String> {
    if !valid_reference(base) || !valid_reference(head) {
        return Err("git diff refs must be valid branch or commit names".into());
    }
    if let Some(files) = &files
        && files.iter().any(|file| !valid_repo_path(file))
    {
        return Err(
            "git diff files must be repository-relative paths without '..' or options".into(),
        );
    }
    let repo = Path::new(repo_path);
    if !repo.is_dir() {
        return Err("git diff path must be an existing directory".into());
    }
    let base_ref = format!("{base}^{{commit}}");
    let head_ref = format!("{head}^{{commit}}");
    let base_commit = git(
        repo,
        GIT_OUTPUT_LIMIT,
        &["rev-parse", "--verify", &base_ref],
    )
    .await
    .map_err(|error| format!("git diff ref validation failed: {error}"))?;
    let head_commit = git(
        repo,
        GIT_OUTPUT_LIMIT,
        &["rev-parse", "--verify", &head_ref],
    )
    .await
    .map_err(|error| format!("git diff ref validation failed: {error}"))?;
    let range = format!("{base_commit}...{head_commit}");
    let mut name_args = vec!["diff", "--name-status", "-z", range.as_str()];
    let mut numstat_args = vec!["diff", "--numstat", range.as_str()];
    let context = if full {
        "--unified=999999"
    } else {
        "--unified=3"
    };
    let mut diff_args = vec![
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        context,
        range.as_str(),
    ];
    let file_args: Vec<String> = files
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(|file| format!(":(literal){file}"))
        .collect();
    if !file_args.is_empty() {
        name_args.push("--");
        name_args.extend(file_args.iter().map(String::as_str));
        numstat_args.push("--");
        numstat_args.extend(file_args.iter().map(String::as_str));
        diff_args.push("--");
        diff_args.extend(file_args.iter().map(String::as_str));
    }
    let names = git(repo, GIT_OUTPUT_LIMIT, &name_args).await?;
    let stats = git(repo, GIT_OUTPUT_LIMIT, &numstat_args).await?;
    let (raw_diff, raw_truncated) = git_diff_output(repo, &diff_args, max_bytes).await?;
    let mut full_diff = String::from_utf8_lossy(&raw_diff).into_owned();
    if !full && !raw_truncated && full_diff.len() < max_bytes {
        let changed_signatures: Vec<String> = full_diff
            .lines()
            .filter_map(|line| line.strip_prefix('+'))
            .filter_map(|line| {
                let name = [
                    "fn ",
                    "function ",
                    "const ",
                    "let ",
                    "var ",
                    "class ",
                    "interface ",
                    "type ",
                    "enum ",
                    "struct ",
                    "trait ",
                ]
                .into_iter()
                .filter_map(|marker| line.split_once(marker).map(|(_, rest)| rest))
                .next()?
                .split(['(', '<', ':', '=', ' ', ';'])
                .next()?;
                (!name.is_empty()
                    && name
                        .chars()
                        .all(|character| character.is_ascii_alphanumeric() || character == '_'))
                .then(|| name.to_owned())
            })
            .collect();
        for name in changed_signatures {
            let remaining = max_bytes - full_diff.len();
            if remaining == 0 {
                break;
            }
            let grep_args = [
                "grep",
                "-n",
                "--fixed-strings",
                name.as_str(),
                head_commit.as_str(),
                "--",
            ];
            if let Ok(callsites) = git(repo, GIT_OUTPUT_LIMIT, &grep_args).await
                && !callsites.is_empty()
            {
                let lines = callsites.lines().take(30).collect::<Vec<_>>().join("\n");
                let context = format!("\n--- bounded call sites for {name} ---\n{lines}\n");
                if context.len() <= remaining {
                    full_diff.push_str(&context);
                }
            }
        }
    }
    let name_rows = parse_name_status_z(&names);
    let files_for_omission: Vec<String> = name_rows.iter().map(|(_, path)| path.clone()).collect();
    let truncated = raw_truncated || full_diff.len() > max_bytes;
    let end = if truncated {
        let mut end = max_bytes;
        while end > 0 && !full_diff.is_char_boundary(end) {
            end -= 1;
        }
        end
    } else {
        full_diff.len()
    };
    let diff = &full_diff[..end];
    let mut rows = Vec::new();
    for ((status, path), stat_line) in name_rows.iter().zip(stats.lines()) {
        let stat_parts: Vec<&str> = stat_line.split('\t').collect();
        let additions = stat_parts
            .first()
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(0);
        let deletions = stat_parts
            .get(1)
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(0);
        rows.push(json!({
            "path": path,
            "status": status,
            "additions": additions,
            "deletions": deletions,
        }));
    }
    Ok(json!({
        "base_commit": base_commit,
        "head_commit": head_commit,
        "files": rows,
        "diff": diff,
        "truncated": truncated,
        "omitted": if truncated { diff_omitted_paths(&full_diff, end, &files_for_omission, raw_truncated) } else { Vec::new() },
    }))
}
