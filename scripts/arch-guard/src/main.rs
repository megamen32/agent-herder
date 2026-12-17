mod harness;
use arch_guard::{violations, Change, Status};
use std::{
    error::Error,
    process::{Command, Stdio},
};

fn git(args: &[&str]) -> Result<Vec<u8>, Box<dyn Error>> {
    let output = Command::new("git").args(args).output()?;
    if !output.status.success() {
        return Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(output.stdout)
}

// Patterns are anchored to the entire path; * matches any sequence, including '/'.
fn matches(pattern: &[u8], path: &[u8]) -> bool {
    match pattern.split_first() {
        None => path.is_empty(),
        Some((b'*', rest)) => (0..=path.len()).any(|i| matches(rest, &path[i..])),
        Some((c, rest)) => path.first() == Some(c) && matches(rest, &path[1..]),
    }
}

fn lines(revision: &str, path: &str) -> Result<usize, Box<dyn Error>> {
    let data = git(&["show", &format!("{revision}:{path}")])?;
    if data.contains(&0) {
        return Ok(0);
    }
    Ok(data.iter().filter(|&&b| b == b'\n').count()
        + usize::from(!data.is_empty() && !data.ends_with(b"\n")))
}

fn run() -> Result<(), Box<dyn Error>> {
    let base = String::from_utf8(git(&["merge-base", "origin/main", "HEAD"])?)?;
    let base = base.trim();
    let diff = git(&[
        "diff",
        "--numstat",
        "-z",
        "--find-renames",
        base,
        "HEAD",
        "--",
    ])?;
    let config = std::fs::read_to_string("scripts/arch-guard/allowlist.txt")?;
    let patterns: Vec<_> = config
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect();
    let mut fields = diff.split(|&b| b == 0);
    let mut failures = Vec::new();
    for path in std::str::from_utf8(&git(&[
        "ls-tree",
        "-r",
        "--name-only",
        "HEAD",
        "crates/herder/src/",
    ])?)?
    .lines()
    {
        if path.ends_with(".rs") && !path.starts_with("crates/herder/src/adapters/") {
            let source = std::fs::read_to_string(path)?;
            failures.extend(
                harness::check(path, &source, &config).map_err(|e| format!("{path}: {e}"))?,
            );
        }
    }
    while let Some(entry) = fields.next().filter(|v| !v.is_empty()) {
        let mut parts = entry.splitn(3, |&b| b == b'\t');
        parts.next().ok_or("invalid numstat")?;
        parts.next().ok_or("invalid numstat")?;
        let path = parts.next().ok_or("invalid numstat")?;
        let (old, new, renamed) = if path.is_empty() {
            (
                fields.next().ok_or("missing old path")?,
                fields.next().ok_or("missing new path")?,
                true,
            )
        } else {
            (path, path, false)
        };
        let old = std::str::from_utf8(old)?;
        let new = std::str::from_utf8(new)?;
        if patterns
            .iter()
            .any(|p| matches(p.as_bytes(), new.as_bytes()))
        {
            continue;
        }
        let old_exists = Command::new("git")
            .args(["cat-file", "-e", &format!("{base}:{old}")])
            .stderr(Stdio::null())
            .status()?
            .success();
        let new_exists = Command::new("git")
            .args(["cat-file", "-e", &format!("HEAD:{new}")])
            .stderr(Stdio::null())
            .status()?
            .success();
        let status = if !new_exists {
            Status::Deleted
        } else if !old_exists {
            Status::Added
        } else if renamed {
            Status::Renamed
        } else {
            Status::Modified
        };
        let change = Change {
            path: new,
            status,
            base: if old_exists { lines(base, old)? } else { 0 },
            head: if new_exists { lines("HEAD", new)? } else { 0 },
        };
        failures.extend(violations(&[change]));
    }
    if failures.is_empty() {
        println!("arch-guard: passed (base {base})");
        return Ok(());
    }
    for failure in failures {
        eprintln!("arch-guard: {failure}");
    }
    Err("architecture policy violated".into())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("arch-guard: {error}");
        std::process::exit(1);
    }
}
