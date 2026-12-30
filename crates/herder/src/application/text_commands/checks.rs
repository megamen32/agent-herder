//! A check wait has no command and consumes no block round. Decisions use only the clock and the PR head rollup.
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const LIMIT_S: u64 = 3 * 60 * 60;
pub const POLL_S: u64 = 30;
pub const RESULT_LINE: &str = "GitHub checks for ";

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
    pub deadline_s: u64,
    pub poll_s: u64,
}

impl Wait {
    pub fn new(key: String, url: String, now_s: u64) -> Self {
        Self {
            key,
            url,
            deadline_s: now_s.saturating_add(LIMIT_S),
            poll_s: now_s,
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
}

/// The shared `gh pr view` rollup represents CheckRuns and legacy StatusContexts differently.
pub(crate) fn check_result(check: &Value) -> Option<&str> {
    check["conclusion"]
        .as_str()
        .filter(|text| !text.is_empty())
        .or(check["state"].as_str())
}

/// An empty rollup is not proof: GitHub may still be scheduling the first checks on a push.
pub fn decide(wait: &Wait, now_s: u64, reading: Result<&Value, &str>) -> Decision {
    if now_s >= wait.deadline_s {
        return Decision::TooLong;
    }
    let rollup = match reading {
        Ok(value) => value["statusCheckRollup"].as_array(),
        Err(error)
            if error.contains("Could not resolve to a PullRequest")
                || error.contains("Could not resolve to a Repository") =>
        {
            return Decision::UnknownPr;
        }
        Err(_) => None,
    };
    let Some(checks) = rollup.filter(|checks| !checks.is_empty()) else {
        return Decision::Waiting;
    };
    let mut failed = Vec::new();
    for check in checks {
        if check["status"].as_str().is_some_and(|s| s != "COMPLETED") {
            return Decision::Waiting;
        }
        let conclusion = match check_result(check) {
            None | Some("" | "PENDING" | "EXPECTED") => return Decision::Waiting,
            Some("SUCCESS" | "NEUTRAL" | "SKIPPED") => continue,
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
    if failed.is_empty() {
        Decision::Green
    } else {
        Decision::Red(failed)
    }
}

/// Use the usual output envelope, but mark it as coming from a wait, not a shell invocation.
pub fn message(wait: &Wait, decision: Decision) -> Option<String> {
    let body = match decision {
        Decision::Waiting => return None,
        Decision::Green => "all green".to_owned(),
        Decision::TooLong => "checks did not finish within 3 hours".to_owned(),
        Decision::UnknownPr => "unknown PR (not found or not visible to herder)".to_owned(),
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
        let mut wait = Wait::new("checks:answer".into(), URL.into(), 5);
        assert_eq!(wait.deadline_s, 5 + LIMIT_S);
        assert_eq!(wait.delay(5), 0);
        wait.poll_s = wait.deadline_s + POLL_S;
        assert_eq!(wait.delay(wait.deadline_s - 1), 1);
        assert_eq!(wait.delay(wait.deadline_s + 1), 0);
        let json = serde_json::to_string(&wait).unwrap();
        assert_eq!(serde_json::from_str::<Wait>(&json).unwrap(), wait);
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
    fn waits_for_all_checks_and_explains_every_terminal_outcome() {
        let wait = Wait::new("checks:answer".into(), URL.into(), 0);
        let pending = json!({"name":"lint","status":"QUEUED","conclusion":""});
        let green = json!({"name":"fast","status":"COMPLETED","conclusion":"SUCCESS"});
        let skipped = json!({"name":"skip","status":"COMPLETED","conclusion":"SKIPPED"});
        let red = json!({"name":"smoke","status":"COMPLETED","conclusion":"FAILURE","detailsUrl":"https://check"});
        let cancelled = json!({"name":"unit","status":"COMPLETED","conclusion":"CANCELLED","detailsUrl":"https://cancelled"});
        let legacy = json!({"context":"legacy","state":"ERROR","targetUrl":"https://legacy"});
        let rollup = |checks| json!({"statusCheckRollup":checks});
        let cases = [
            ("queued", 1, Ok(rollup(vec![red.clone(), pending])), Decision::Waiting, None),
            ("empty", 1, Ok(rollup(vec![])), Decision::Waiting, None),
            ("green with skipped", 1, Ok(rollup(vec![green.clone(), skipped.clone()])), Decision::Green, Some("all green".into())),
            ("all skipped", 1, Ok(rollup(vec![skipped])), Decision::Green, Some("all green".into())),
            ("three red", 1, Ok(rollup(vec![green, red, cancelled, legacy])), Decision::Red(vec![
                Failed { name: "smoke".into(), conclusion: "FAILURE".into(), url: "https://check".into() },
                Failed { name: "unit".into(), conclusion: "CANCELLED".into(), url: "https://cancelled".into() },
                Failed { name: "legacy".into(), conclusion: "ERROR".into(), url: "https://legacy".into() },
            ]), Some("smoke: FAILURE https://check\nunit: CANCELLED https://cancelled\nlegacy: ERROR https://legacy".into())),
            ("no details link", 1, Ok(rollup(vec![json!({"name":"lint","conclusion":"FAILURE"})])),
                Decision::Red(vec![Failed { name: "lint".into(), conclusion: "FAILURE".into(), url: format!("{URL}/checks") }]),
                Some(format!("lint: FAILURE {URL}/checks"))),
            ("missing PR", 1, Err("GraphQL: Could not resolve to a PullRequest"), Decision::UnknownPr,
                Some("unknown PR (not found or not visible to herder)".into())),
            ("temporary read error", LIMIT_S - 1, Err("connection reset"), Decision::Waiting, None),
            ("past deadline", LIMIT_S, Err("offline"), Decision::TooLong, Some("checks did not finish within 3 hours".into())),
        ];
        for (name, now, reading, expected, output) in cases {
            let decision = decide(&wait, now, reading.as_ref().map_err(|e| *e));
            assert_eq!(decision, expected, "{name}");
            assert_eq!(
                message(&wait, decision),
                output.map(|body: String| format!(
                    "[Output of your block]\nGitHub checks for {URL}:\n{body}"
                )),
                "{name}"
            );
        }
    }
}
