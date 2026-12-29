use super::*;

/// A branch or commit the sandbox may name: plain characters only, never an option or a range.
pub(crate) fn valid_reference(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with(['.', '-', '/'])
        && !name.contains("..")
        && !name.contains("//")
        && !name.ends_with('/')
        && !name.ends_with('.')
        && !name.ends_with(".lock")
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"/._-".contains(&byte))
}

pub(crate) struct UnmergedBranch {
    pub(crate) branch: String,
    pub(crate) remote: bool,
    pub(crate) committed_at: i64,
    pub(crate) committed: String,
    pub(crate) commit: String,
}

/// `outside_main`, `unique` and `equivalent` for one branch tip, each from a fixed git command.
/// `git cherry` ignores merge commits, so `unique` and `equivalent` do not count them either.
pub(crate) async fn branch_numbers(repo: &Path, main_commit: &str, commit: &str) -> Result<[u64; 3], String> {
    let outside = git(
        repo,
        GIT_OUTPUT_LIMIT,
        &["rev-list", "--count", &format!("{main_commit}..{commit}")],
    )
    .await?;
    let plain = git(
        repo,
        GIT_OUTPUT_LIMIT,
        &[
            "rev-list",
            "--count",
            "--no-merges",
            &format!("{main_commit}..{commit}"),
        ],
    )
    .await?;
    let fresh = git(
        repo,
        GIT_OUTPUT_LIMIT,
        &[
            "rev-list",
            "--count",
            "--no-merges",
            "--cherry-pick",
            "--right-only",
            &format!("{main_commit}...{commit}"),
        ],
    )
    .await?;
    let count = |text: String| {
        text.trim()
            .parse::<u64>()
            .map_err(|_| "git rev-list returned no count".to_owned())
    };
    let (outside, plain, fresh) = (count(outside)?, count(plain)?, count(fresh)?);
    Ok([outside, fresh, plain.saturating_sub(fresh)])
}

/// Days since 1970-01-01 of a civil date.
pub(crate) fn civil_day(year: i64, month: u32, day: u32) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month = i64::from(if month > 2 { month - 3 } else { month + 9 });
    let day_of_year = (153 * month + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146097 + day_of_era - 719468
}

pub(crate) fn civil_day_of(date: &str) -> Option<i64> {
    let (year, rest) = date.split_once('-')?;
    let (month, day) = rest.split_once('-')?;
    Some(civil_day(
        year.parse().ok()?,
        month.parse().ok()?,
        day.parse().ok()?,
    ))
}

/// Today's civil date in the process time zone, the zone git reports local dates in.
pub(crate) fn today_local() -> Option<(i64, u32, u32)> {
    local_date_at(unix_ms() / 1000)
}

#[cfg(any(unix, windows))]
fn local_date_at(seconds: u64) -> Option<(i64, u32, u32)> {
    let now: libc::time_t = seconds.try_into().ok()?;
    // Each CRT writes into our own initialized tm; never read the shared
    // static result buffer of localtime. Microsoft uses destination-first
    // localtime_s and reports a nonzero error code instead of a null pointer.
    let mut local: libc::tm = unsafe { std::mem::zeroed() };
    #[cfg(unix)]
    let succeeded = unsafe { !libc::localtime_r(&now, &mut local).is_null() };
    #[cfg(windows)]
    let succeeded = unsafe { libc::localtime_s(&mut local, &now) == 0 };
    succeeded.then(|| (
        i64::from(local.tm_year + 1900),
        (local.tm_mon + 1) as u32,
        local.tm_mday as u32,
    ))
}

#[cfg(not(any(unix, windows)))]
fn local_date_at(_: u64) -> Option<(i64, u32, u32)> {
    None
}

#[cfg(all(test, any(unix, windows)))]
mod local_date_tests {
    use super::*;

    #[test]
    fn local_date_reads_the_crt_calendar_and_rejects_overflow() {
        // 2023-11-14 22:13 UTC: all civil time zones yield the 14th or 15th.
        let date = local_date_at(1_700_000_000).expect("local CRT date");
        assert!(matches!(date, (2023, 11, 14 | 15)));
        assert_eq!(local_date_at(u64::MAX), None);
    }
}

/// Local and remote-tracking branches of one repository whose tip is not an ancestor of `main`.
pub(crate) async fn git_branches(path: &str, main: &str) -> Result<Value, String> {
    if !valid_reference(main) {
        return Err(format!("main is not a valid branch name: {main}"));
    }
    let directory = Path::new(path);
    if !directory.is_absolute() || !directory.is_dir() {
        return Err(format!("path is not an existing directory: {path}"));
    }
    let repo = directory
        .canonicalize()
        .map_err(|error| format!("path is not readable: {path}: {error}"))?;
    let resolved = git(
        &repo,
        GIT_OUTPUT_LIMIT,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &format!("{main}^{{commit}}"),
        ],
    )
    .await;
    let main_commit = match resolved {
        Ok(commit) => commit,
        Err(error) if error.contains("not a git repository") => {
            return Err(format!("path is not a git repository: {}", repo.display()));
        }
        Err(_) => return Err(format!("branch {main} is not found in {}", repo.display())),
    };
    let listing = git(
        &repo,
        GIT_LISTING_LIMIT,
        &[
            "for-each-ref",
            &format!("--no-merged={main_commit}"),
            "--format=%(refname)%09%(committerdate:unix)%09%(committerdate:format-local:%Y-%m-%d)%09%(objectname)",
            "refs/heads",
            "refs/remotes",
        ],
    )
    .await?;
    let mut branches = Vec::new();
    for line in listing.lines() {
        let mut fields = line.split('\t');
        let (Some(name), Some(committed_at), Some(committed), Some(commit)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        // `origin/HEAD` only mirrors the default branch of the remote.
        if name.ends_with("/HEAD") {
            continue;
        }
        let (remote, branch) = match name.strip_prefix("refs/heads/") {
            Some(branch) => (false, branch),
            None => (true, name.strip_prefix("refs/remotes/").unwrap_or(name)),
        };
        branches.push(UnmergedBranch {
            branch: branch.to_owned(),
            remote,
            committed_at: committed_at.parse().unwrap_or(0),
            committed: committed.to_owned(),
            commit: commit.to_owned(),
        });
    }
    let (repo, main) = (repo.as_path(), main_commit.as_str());
    // Eight branches at a time keep a large repository inside the call's time limit.
    let counts: Vec<_> = branches
        .iter()
        .map(|branch| branch_numbers(repo, main, &branch.commit))
        .collect();
    let numbers: Vec<Result<[u64; 3], String>> = stream::iter(counts).buffered(8).collect().await;
    let worktrees = git(
        repo,
        GIT_LISTING_LIMIT,
        &["worktree", "list", "--porcelain"],
    )
    .await?;
    let mut worktree_of: BTreeMap<String, String> = BTreeMap::new();
    let mut worktree = None;
    for line in worktrees.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            worktree = Some(path.to_owned());
        }
        if let Some(branch) = line.strip_prefix("branch refs/heads/")
            && let Some(path) = &worktree
        {
            worktree_of.insert(branch.to_owned(), path.clone());
        }
    }
    let today = today_local().map(|(year, month, day)| civil_day(year, month, day));
    let mut report = Vec::new();
    let mut older_than_one_day = 0;
    let mut squash_only = 0;
    for (branch, numbers) in branches.into_iter().zip(numbers) {
        let [outside_main, unique, equivalent] = numbers?;
        let age_days = today
            .zip(civil_day_of(&branch.committed))
            .map_or(0, |(today, committed)| (today - committed).max(0));
        older_than_one_day += u64::from(age_days > 1);
        squash_only += u64::from(outside_main > 0 && unique == 0);
        // A remote-tracking branch is checked out through its local name.
        let local = if branch.remote {
            branch
                .branch
                .split_once('/')
                .map_or(branch.branch.as_str(), |(_, rest)| rest)
        } else {
            branch.branch.as_str()
        };
        report.push(json!({
            "branch": branch.branch,
            "remote": branch.remote,
            "age_days": age_days,
            "committed_at": branch.committed_at,
            "committed": branch.committed,
            "outside_main": outside_main,
            "unique": unique,
            "equivalent": equivalent,
            "worktree_path": worktree_of.get(local),
        }));
    }
    let summary = format!(
        "{} unmerged={} older_than_1d={older_than_one_day} squash_only={squash_only}",
        repo.display(),
        report.len()
    );
    Ok(json!({
        "repo": repo.display().to_string(),
        "main": main,
        "main_commit": main_commit,
        "branches": report,
        "summary": summary,
    }))
}
