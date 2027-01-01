//! A check wait has no command and consumes no block round. Decisions use only the clock and the PR head rollup, which
//! is read on the host of the chat with the `gh` of the user there: the runner itself has no GitHub login.
use super::{ask::Target, wrap};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const LIMIT_S: u64 = 3 * 60 * 60;
pub const POLL_S: u64 = 30;
pub const RESULT_LINE: &str = "GitHub checks for ";
/// How many reads in a row may fail before the chat is told that herder cannot read its checks.
pub const UNREADABLE_READS: u32 = 5;
/// What `gh pr view` is asked for, wherever it runs.
pub const GH_FIELDS: &str = "state,isDraft,headRefName,baseRefName,mergeable,mergeStateStatus,mergeCommit,statusCheckRollup";

/// The PR in the final plain `WAIT: checks OWNER/REPO#N` line, as a canonical URL.
pub fn request(markdown: &str) -> Option<String> {
    let line = super::block::final_plain_line(markdown)?;
    let mut words = line.split_whitespace();
    if words.next()? != "WAIT:" || words.next()? != "checks" {
        return None;
    }
    let (repo, number) = words.next()?.split_once('#')?;
    let (owner, repo) = repo.split_once('/')?;
    let valid = |name: &str, extra: &str| {
        !name.is_empty()
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || extra.as_bytes().contains(&c))
    };
    if words.next().is_some()
        || !valid(owner, "-")
        || !valid(repo, "-_.")
        || matches!(repo, "." | "..")
        || !number.bytes().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let number: u64 = number.parse().ok().filter(|&n| n > 0)?;
    Some(format!("https://github.com/{owner}/{repo}/pull/{number}"))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wait {
    pub key: String,
    pub url: String,
    /// Where the blocks of the chat run: there `gh` reads, as the user of that host.
    #[serde(default)]
    pub target: Target,
    pub deadline_s: u64,
    pub poll_s: u64,
    /// The reads that failed in a row.
    #[serde(default)]
    pub failures: u32,
}

impl Wait {
    pub fn new(key: String, url: String, target: Target, now_s: u64) -> Self {
        Self {
            key,
            url,
            target,
            deadline_s: now_s.saturating_add(LIMIT_S),
            poll_s: now_s,
            failures: 0,
        }
    }

    pub fn delay(&self, now_s: u64) -> u64 {
        self.poll_s.min(self.deadline_s).saturating_sub(now_s)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Failed {
    name: String,
    conclusion: String,
    url: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    Waiting,
    Green,
    Red(Vec<Failed>),
    TooLong,
    UnknownPr,
    /// `UNREADABLE_READS` reads in a row failed: the first line of the last error.
    Unreadable(String),
}

/// The shared `gh pr view` rollup represents CheckRuns and legacy StatusContexts differently.
pub(crate) fn check_result(check: &Value) -> Option<&str> {
    check["conclusion"]
        .as_str()
        .filter(|text| !text.is_empty())
        .or(check["state"].as_str())
}

/// Pure: where a wait is read. A wait kept by a runner that knew no host is read where the remembered ask of its chat runs.
pub fn read_target(wait: &Wait, remembered: Option<&Target>) -> Target {
    if wait.target.host.is_empty() { remembered.cloned().unwrap_or_default() } else { wait.target.clone() }
}

/// Pure: the command that reads the PR head on the host of a chat, with the `gh` of the user there.
pub fn read_command(url: &str) -> String {
    format!("GH_PROMPT_DISABLED=1 gh pr view {} --json {GH_FIELDS}", wrap::quoted(url))
}

/// Pure: the rollup out of what `read_command` printed.
pub fn read_of(exit: Option<i64>, stdout: &str, stderr: &str) -> Result<Value, String> {
    let said = stderr.trim();
    let failure = |what: &str| if said.is_empty() { format!("gh pr view {what}") } else { format!("gh pr view {what}: {said}") };
    match exit {
        Some(0) => (),
        Some(code) => return Err(failure(&format!("failed (exit {code})"))),
        None => return Err(failure("ended without an exit code")),
    }
    let answer: Value = serde_json::from_str(stdout).map_err(|error| format!("invalid gh response: {error}"))?;
    if !matches!(answer["state"].as_str(), Some("OPEN" | "MERGED" | "CLOSED")) {
        return Err("invalid gh response: missing or unsupported PR state".into());
    }
    Ok(answer)
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or_default()
}

/// Pure: what one read means for the wait. `reading` is `None` when the deadline ended the wait before a read. A failed
/// read counts; `UNREADABLE_READS` in a row end the wait with the error, so a herder that cannot read never holds a chat
/// for the whole limit nor tells it the checks did not finish. An empty rollup is not proof: GitHub may still be
/// scheduling the first checks on a push. Skipped-only runs (e.g. on repository branches in integration mode) are
/// also not proof; a batch will publish a real commit status.
pub fn decide(wait: &mut Wait, now_s: u64, reading: Option<Result<&Value, &str>>) -> Decision {
    if let Some(Err(error)) = reading {
        if error.contains("Could not resolve to a PullRequest") || error.contains("Could not resolve to a Repository") {
            return Decision::UnknownPr;
        }
        wait.failures += 1;
        if wait.failures >= UNREADABLE_READS {
            return Decision::Unreadable(first_line(error).to_owned());
        }
    } else if reading.is_some_and(|read| read.is_ok()) {
        wait.failures = 0;
    }
    if now_s >= wait.deadline_s {
        return Decision::TooLong;
    }
    let Some(Ok(value)) = reading else { return Decision::Waiting };
    let Some(checks) = value["statusCheckRollup"].as_array().filter(|checks| !checks.is_empty()) else {
        return Decision::Waiting;
    };
    let mut failed = Vec::new();
    let mut passed = false;
    for check in checks {
        if check["status"].as_str().is_some_and(|s| s != "COMPLETED") {
            return Decision::Waiting;
        }
        let conclusion = match check_result(check) {
            None | Some("" | "PENDING" | "EXPECTED") => return Decision::Waiting,
            Some("SUCCESS") => {
                passed = true;
                continue;
            }
            Some("NEUTRAL" | "SKIPPED") => continue,
            Some(conclusion) => conclusion,
        };
        let field = |a: &str, b: &str| {
            check[a]
                .as_str()
                .or(check[b].as_str())
                .filter(|s| !s.is_empty())
        };
        failed.push(Failed {
            name: field("name", "context").unwrap_or("check").to_owned(),
            conclusion: conclusion.to_owned(),
            url: field("detailsUrl", "targetUrl")
                .map_or_else(|| format!("{}/checks", wait.url), str::to_owned),
        });
    }
    if !failed.is_empty() {
        Decision::Red(failed)
    } else if passed {
        Decision::Green
    } else {
        Decision::Waiting
    }
}

/// Use the usual output envelope, but mark it as coming from a wait, not a shell invocation.
pub fn message(wait: &Wait, decision: Decision) -> Option<String> {
    let body = match decision {
        Decision::Waiting => return None,
        Decision::Green => "all green".to_owned(),
        Decision::TooLong => "checks did not finish within 3 hours".to_owned(),
        Decision::UnknownPr => "unknown PR (not found or not visible to herder)".to_owned(),
        Decision::Unreadable(error) => {
            format!("herder cannot read the checks: {error}; read them yourself")
        }
        Decision::Red(checks) => checks
            .into_iter()
            .map(|check| format!("{}: {} {}", check.name, check.conclusion, check.url))
            .collect::<Vec<_>>()
            .join("\n"),
    };
    Some(format!(
        "{}\n{RESULT_LINE}{}:\n{body}",
        super::output::HEAD,
        wait.url
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const URL: &str = "https://github.com/owner/repo/pull/12";
    const REFUSED: &str = "gh pr view failed (exit 4): To get started with GitHub CLI, please run:  gh auth login";

    fn target() -> Target {
        Target { host: "server-100".into(), folder: "/w".into() }
    }

    #[test]
    fn only_a_final_plain_wait_line_counts() {
        for (text, expected) in [
            ("WAIT: checks owner/repo#12", Some(URL)),
            (
                "Thoughts.\r\n\r\n   WAIT: checks owner/repo#12  \r\n\r\n",
                Some(URL),
            ),
            ("```run\nls\n```\nWAIT: checks owner/repo#12", Some(URL)),
            ("WAIT: checks owner/repo#12\nmore text", None),
            ("```run\nWAIT: checks owner/repo#12", None),
            ("```run\nWAIT: checks owner/repo#12\n```", None),
            ("> WAIT: checks owner/repo#12", None),
            ("    WAIT: checks owner/repo#12", None),
            ("`WAIT: checks owner/repo#12`", None),
            ("WAIT: checks owner/repo#12 extra", None),
            ("WAIT: checks owner/repo#0", None),
            ("WAIT: checks owner/repo#18446744073709551616", None),
            ("WAIT: checks owner/repo#12;whoami", None),
            ("WAIT: checks owner/..#12", None),
            ("WAIT: checks owner/sub/repo#12", None),
            ("WAIT: checks https://github.com/owner/repo/pull/12", None),
        ] {
            assert_eq!(request(text).as_deref(), expected, "{text:?}");
        }
    }

    #[test]
    fn waits_keep_the_original_deadline_and_poll_no_later_than_it() {
        let mut wait = Wait::new("checks:answer".into(), URL.into(), target(), 5);
        assert_eq!(wait.deadline_s, 5 + LIMIT_S);
        assert_eq!(wait.delay(5), 0);
        wait.poll_s = wait.deadline_s + POLL_S;
        assert_eq!(wait.delay(wait.deadline_s - 1), 1);
        assert_eq!(wait.delay(wait.deadline_s + 1), 0);
        let json = serde_json::to_string(&wait).unwrap();
        assert_eq!(serde_json::from_str::<Wait>(&json).unwrap(), wait);
        // A wait kept by a runner that knew neither the host nor the count still loads.
        let old: Wait = serde_json::from_str(r#"{"key":"k","url":"u","deadline_s":9,"poll_s":3}"#).unwrap();
        assert_eq!((old.target.clone(), old.failures), (Target::default(), 0));
        assert_eq!(read_target(&old, Some(&target())), target(), "it is read where the remembered ask runs");
        assert_eq!(read_target(&old, None), Target::default(), "nothing known: the read fails and the chat is told");
        assert_eq!(read_target(&wait, Some(&Target { host: "mac".into(), folder: "/elsewhere".into() })), target(), "the host of the wait itself wins");
    }

    #[test]
    fn check_result_reads_both_github_types() {
        for (check, result) in [
            (
                json!({"status":"COMPLETED","conclusion":"FAILURE"}),
                Some("FAILURE"),
            ),
            (
                json!({"name":"build","status":"QUEUED","conclusion":""}),
                None,
            ),
            (
                json!({"context":"legacy","state":"SUCCESS"}),
                Some("SUCCESS"),
            ),
        ] {
            assert_eq!(check_result(&check), result);
        }
    }

    #[test]
    fn table_the_read_command_hands_the_pr_to_gh_as_one_word() {
        assert_eq!(read_command(URL), format!("GH_PROMPT_DISABLED=1 gh pr view '{URL}' --json {GH_FIELDS}"));
        assert_eq!(GH_FIELDS.split(',').last(), Some("statusCheckRollup"));
        // An apostrophe in the address ends no quote.
        assert_eq!(
            read_command("https://github.com/a/b'/pull/1"),
            format!("GH_PROMPT_DISABLED=1 gh pr view 'https://github.com/a/b'\\''/pull/1' --json {GH_FIELDS}")
        );
    }

    #[test]
    fn the_read_command_runs_gh_of_the_host_and_hands_it_the_pr_as_one_word() {
        let dir = tempfile::tempdir().unwrap();
        let gh = dir.path().join("gh");
        std::fs::write(&gh, "#!/bin/sh\nprintf '%s|%s|%s|%s\\n' \"$GH_PROMPT_DISABLED\" \"$1\" \"$2\" \"$3\"\n").unwrap();
        let mut rights = std::fs::metadata(&gh).unwrap().permissions();
        use std::os::unix::fs::PermissionsExt;
        rights.set_mode(0o755);
        std::fs::set_permissions(&gh, rights).unwrap();
        // The fake stands before the real `gh` of the machine, wherever that one is.
        let path = format!("{}:{}", dir.path().display(), std::env::var("PATH").unwrap_or_default());
        for url in [URL, "https://github.com/a/b'/pull/1"] {
            let read = std::process::Command::new("bash").env("PATH", &path).args(["-c", &read_command(url)]).output().unwrap();
            assert!(read.status.success(), "{}", String::from_utf8_lossy(&read.stderr));
            assert_eq!(String::from_utf8(read.stdout).unwrap(), format!("1|pr|view|{url}\n"));
        }
    }

    #[test]
    fn table_the_rollup_out_of_what_gh_printed_on_the_host() {
        let open = json!({"state":"OPEN","statusCheckRollup":[{"name":"lint","status":"COMPLETED","conclusion":"SUCCESS"}]});
        let merged = json!({"state":"MERGED","statusCheckRollup":[]});
        for (exit, stdout, stderr, expected) in [
            (Some(0), open.to_string(), "", Ok(open)),
            (Some(0), merged.to_string(), "warning: update available\n", Ok(merged)),
            (Some(4), "".into(), "To get started with GitHub CLI, please run:  gh auth login\n", Err(REFUSED.into())),
            (Some(1), "".into(), "".into(), Err("gh pr view failed (exit 1)".into())),
            (None, "".into(), "killed\n", Err("gh pr view ended without an exit code: killed".into())),
            (Some(0), r#"{"state":"DRAFT"}"#.into(), "".into(), Err("invalid gh response: missing or unsupported PR state".into())),
            (Some(0), r#"{"statusCheckRollup":[]}"#.into(), "".into(), Err("invalid gh response: missing or unsupported PR state".into())),
        ] {
            assert_eq!(read_of(exit, &stdout, stderr), expected, "{stdout:?} {stderr:?}");
        }
        let cut = read_of(Some(0), "{\"state\":\"OPEN\",\"statusCheckRollup\":[{\"name\":\"li", "").unwrap_err();
        assert!(cut.starts_with("invalid gh response: "), "{cut}");
    }

    #[test]
    fn waits_for_all_checks_and_explains_every_terminal_outcome() {
        let pending = json!({"name":"lint","status":"QUEUED","conclusion":""});
        let green = json!({"name":"fast","status":"COMPLETED","conclusion":"SUCCESS"});
        let skipped = json!({"name":"skip","status":"COMPLETED","conclusion":"SKIPPED"});
        let red = json!({"name":"smoke","status":"COMPLETED","conclusion":"FAILURE","detailsUrl":"https://check"});
        let cancelled = json!({"name":"unit","status":"COMPLETED","conclusion":"CANCELLED","detailsUrl":"https://cancelled"});
        let legacy = json!({"context":"legacy","state":"ERROR","targetUrl":"https://legacy"});
        let rollup = |checks| json!({"statusCheckRollup":checks});
        let unknown = "unknown PR (not found or not visible to herder)";
        let cases = [
            ("queued", 1, Some(Ok(rollup(vec![red.clone(), pending]))), Decision::Waiting, None),
            ("empty", 1, Some(Ok(rollup(vec![]))), Decision::Waiting, None),
            ("green with skipped", 1, Some(Ok(rollup(vec![green.clone(), skipped.clone()]))), Decision::Green, Some("all green".into())),
            ("all skipped", 1, Some(Ok(rollup(vec![skipped.clone()]))), Decision::Waiting, None),
            ("batch status", 1, Some(Ok(rollup(vec![skipped, json!({"context":"integration / batch","state":"SUCCESS"})]))), Decision::Green, Some("all green".into())),
            ("three red", 1, Some(Ok(rollup(vec![green, red, cancelled, legacy]))), Decision::Red(vec![
                Failed { name: "smoke".into(), conclusion: "FAILURE".into(), url: "https://check".into() },
                Failed { name: "unit".into(), conclusion: "CANCELLED".into(), url: "https://cancelled".into() },
                Failed { name: "legacy".into(), conclusion: "ERROR".into(), url: "https://legacy".into() },
            ]), Some("smoke: FAILURE https://check\nunit: CANCELLED https://cancelled\nlegacy: ERROR https://legacy".into())),
            ("no details link", 1, Some(Ok(rollup(vec![json!({"name":"lint","conclusion":"FAILURE"})]))),
                Decision::Red(vec![Failed { name: "lint".into(), conclusion: "FAILURE".into(), url: format!("{URL}/checks") }]),
                Some(format!("lint: FAILURE {URL}/checks"))),
            ("missing PR", 1, Some(Err("GraphQL: Could not resolve to a PullRequest")), Decision::UnknownPr, Some(unknown.into())),
            ("temporary read error", LIMIT_S - 1, Some(Err("connection reset")), Decision::Waiting, None),
            ("no read at the deadline", LIMIT_S, None, Decision::TooLong, Some("checks did not finish within 3 hours".into())),
        ];
        for (name, now, reading, expected, output) in cases {
            let mut wait = Wait::new("checks:answer".into(), URL.into(), target(), 0);
            let reading = reading.as_ref().map(|read| read.as_ref().map_err(|error| *error));
            assert_eq!(decide(&mut wait, now, reading), expected, "{name}");
            assert_eq!(wait.failures, u32::from(name == "temporary read error"), "{name}");
            assert_eq!(
                message(&wait, expected),
                output.map(|body: String| format!("[Output of your block]\n{RESULT_LINE}{URL}:\n{body}")),
                "{name}"
            );
        }
    }

    #[test]
    fn table_failed_reads_in_a_row_end_the_wait_with_the_error() {
        for failed in 0..UNREADABLE_READS - 1 {
            let mut wait = Wait::new("checks:answer".into(), URL.into(), target(), 0);
            wait.failures = failed;
            assert_eq!(decide(&mut wait, 1, Some(Err(REFUSED))), Decision::Waiting, "{failed} failed before");
            assert_eq!(wait.failures, failed + 1);
        }
        let mut wait = Wait::new("checks:answer".into(), URL.into(), target(), 0);
        wait.failures = UNREADABLE_READS - 1;
        let decision = decide(&mut wait, 1, Some(Err("gh pr view failed (exit 1): first line\nsecond line\n")));
        assert_eq!(decision, Decision::Unreadable("gh pr view failed (exit 1): first line".into()), "only the first line");
        assert_eq!(message(&wait, decision),
            Some(format!("[Output of your block]\n{RESULT_LINE}{URL}:\nherder cannot read the checks: gh pr view failed (exit 1): first line; read them yourself")));

        // A good read starts the count anew; a wait kept across a restart keeps it.
        let mut wait = Wait::new("checks:answer".into(), URL.into(), target(), 0);
        for _ in 0..UNREADABLE_READS - 1 {
            decide(&mut wait, 1, Some(Err("offline")));
        }
        assert_eq!(decide(&mut wait, 2, Some(Ok(&json!({"state":"OPEN","statusCheckRollup":[]})))), Decision::Waiting);
        assert_eq!(wait.failures, 0, "a good read clears the count");
        for _ in 0..UNREADABLE_READS - 1 {
            decide(&mut wait, 3, Some(Err("offline")));
        }
        let mut kept: Wait = serde_json::from_str(&serde_json::to_string(&wait).unwrap()).unwrap();
        assert_eq!(decide(&mut kept, 4, Some(Err(REFUSED))), Decision::Unreadable(REFUSED.into()), "the fifth read after a restart");

        // Past the limit a read that fails is still the error, never "did not finish".
        let mut wait = Wait::new("checks:answer".into(), URL.into(), target(), 0);
        wait.failures = UNREADABLE_READS - 1;
        assert_eq!(decide(&mut wait, LIMIT_S, Some(Err(REFUSED))), Decision::Unreadable(REFUSED.into()));
        assert_eq!(decide(&mut Wait::new("k".into(), URL.into(), target(), 0), 1,
            Some(Err("GraphQL: Could not resolve to a Repository with name 'x'."))), Decision::UnknownPr, "an unknown PR is told at once");
    }
}
