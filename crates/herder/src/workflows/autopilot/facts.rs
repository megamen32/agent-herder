//! What herder itself can see about the executor's claims: the session's git checkout, the pull requests and the
//! files its text names. The leader checks the claims against it. A fact that cannot be read is told as
//! unknown and stops nothing.
use super::{ChatRecord, tick::Effect};
use crate::application::text_commands::checks::{self, check_result};
use crate::adapters::chatgpt::{Role, autopilot_commands::command_prefix, passive::ConversationSnapshot};
use crate::application::coordination::channel::Goal;
use crate::workflows::git::git;
use serde_json::{Value, json};
use std::{path::Path, process::Stdio, time::Duration};

const MAX_PULLS: usize = 3;
const MAX_FILES: usize = 10;
const TIMEOUT: Duration = Duration::from_secs(10);
const GIT_LIMIT: usize = 1024 * 1024;

/// What a text names that can be checked.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Named {
    pub pulls: Vec<String>,
    pub files: Vec<String>,
}

/// Pure: `https://github.com/<owner>/<repo>/pull/<number>` without what follows the number.
pub(crate) fn pull_url(word: &str) -> Option<String> {
    let start = word.find("https://github.com/")?;
    let mut parts = word[start + "https://github.com/".len()..].split('/');
    let (owner, repo, kind, number) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    let number: String = number.chars().take_while(char::is_ascii_digit).collect();
    let name = |text: &str| !text.is_empty() && text.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    (kind == "pull" && !number.is_empty() && name(owner) && name(repo)).then(|| format!("https://github.com/{owner}/{repo}/pull/{number}"))
}

/// Pure: a word that reads as a path to a file: it has a folder and an extension. `:12` after it is a line.
fn file_path(word: &str) -> Option<String> {
    let word = word.trim_matches(|c: char| !c.is_alphanumeric() && !"/._-".contains(c)).trim_end_matches('.');
    let word = word.split(':').next()?;
    let (folder, name) = word.rsplit_once('/')?;
    let (stem, extension) = name.rsplit_once('.')?;
    let extension_ok = (1..=8).contains(&extension.len()) && extension.chars().all(|c| c.is_ascii_alphanumeric());
    let plain = !word.contains("//") && !folder.split('/').any(|part| part == "..");
    // `example.com/page.html` is an address, not a file.
    let address = !word.starts_with('/') && folder.split('/').next().is_some_and(|first| first.contains('.') && !first.starts_with('.'));
    (extension_ok && plain && !address && !stem.is_empty()).then(|| word.to_owned())
}

/// Pure: the pull requests and files a text names, each once, the last ones when there are many.
pub fn named(text: &str) -> Named {
    let last = |found: Vec<String>, limit: usize| {
        let mut kept: Vec<String> = Vec::new();
        for item in found.into_iter().rev() {
            if kept.len() < limit && !kept.contains(&item) {
                kept.push(item);
            }
        }
        kept.reverse();
        kept
    };
    let words = || text.split(|c: char| c.is_whitespace() || "()[]<>`\"'«»,;".contains(c)).filter(|word| !word.is_empty());
    Named {
        pulls: last(words().filter_map(pull_url).collect(), MAX_PULLS),
        files: last(words().filter_map(file_path).collect(), MAX_FILES),
    }
}

/// Pure: a check that has not finished yet: no conclusion and no final state.
fn not_finished(check: &Value) -> bool {
    matches!(check_result(check), None | Some("PENDING" | "EXPECTED"))
}

/// Pure: whether the run `new` is the one to keep over the run `old` of the same name: a run that has
/// not finished always wins over a finished one, and between two finished runs the later start wins.
fn newer(old: &Value, new: &Value) -> bool {
    match (not_finished(old), not_finished(new)) {
        (false, true) => true,
        (true, false) => false,
        _ => new["startedAt"].as_str() >= old["startedAt"].as_str(),
    }
}

/// Pure: the answer of `gh pr view` as the leader sees it.
fn pull_fact(url: &str, answer: &Value) -> Value {
    let mut newest = std::collections::BTreeMap::<&str, &Value>::new();
    if answer["state"] == "OPEN" {
        for check in answer["statusCheckRollup"].as_array().into_iter().flatten() {
            let name = check["name"].as_str().or(check["context"].as_str()).unwrap_or("check");
            if newest.get(name).is_none_or(|old| newer(old, check)) {
                newest.insert(name, check);
            }
        }
    }
    let (mut passed, mut failed, mut pending) = (0usize, Vec::new(), Vec::new());
    for (name, check) in newest {
        match check_result(check) {
            Some("SUCCESS") => passed += 1,
            Some("NEUTRAL" | "SKIPPED") => (),
            // Whoever cancelled the run (a batch, a newer push) decides about it; it says nothing about the code.
            None | Some("PENDING" | "EXPECTED" | "CANCELLED") => pending.push(name),
            Some(_) => failed.push(json!({"name": name, "detailsUrl": check["detailsUrl"].as_str().or(check["targetUrl"].as_str())})),
        }
    }
    json!({
        "url": url, "state": answer["state"], "draft": answer["isDraft"], "branch": answer["headRefName"],
        "mergeable": answer["mergeable"],
        "conflict": if answer["mergeable"] == "CONFLICTING" || answer["mergeStateStatus"] == "DIRTY" { json!(true) }
            else if answer["mergeable"] == "MERGEABLE" { json!(false) } else { Value::Null },
        "base": answer["baseRefName"], "mergeState": answer["mergeStateStatus"], "mergeCommit": answer["mergeCommit"]["oid"], "checks": {"passed": passed, "failed": failed, "pending": pending},
    })
}

/// Pure: whether this tick can ask the leader, so that facts are worth collecting: the last answer is
/// finished, and the chat has work or a new command and no review under way.
pub fn due(record: Option<&ChatRecord>, snapshot: &ConversationSnapshot) -> bool {
    let finished = snapshot.messages.last().is_some_and(|last| last.role == Role::Assistant && last.end_turn != Some(false));
    let cursor = record.and_then(|record| record.cursor.as_deref());
    let new = snapshot.messages.iter().rposition(|message| Some(message.id.as_str()) == cursor).map_or(0, |at| at + 1);
    let command = snapshot.messages[new..].iter().any(|message| message.role == Role::User && command_prefix(&message.text).is_some());
    let working = record.is_some_and(|record| record.active.is_some() || !record.queue.is_empty());
    let reviewing = record.is_some_and(|record| record.runtime.pending.iter().any(|intent| matches!(intent.effect, Effect::AskLeader { .. })));
    finished && !reviewing && (working || command)
}

/// Pure: the words whose claims are checked: the last answer and what the agent declared.
pub fn claimed_text(snapshot: &ConversationSnapshot, goal: Option<&Goal>) -> String {
    let answer = snapshot.messages.last().map(|message| message.text.as_str());
    let declared = goal.into_iter().flat_map(|goal| [Some(goal.text.as_str()), goal.check.as_deref(), goal.note.as_deref()]).flatten();
    declared.chain(answer).collect::<Vec<_>>().join("\n")
}

fn leader_fact(url: &str, result: Result<Value, String>) -> Value {
    let Ok(mut fact) = result else { return json!({"url": url, "state": "unknown"}) };
    if let Some(failed) = fact["checks"]["failed"].as_array_mut() {
        for check in failed {
            *check = check["name"].take();
        }
    }
    fact
}

pub(crate) async fn pull(url: &str, gh: &Path) -> Result<Value, String> {
    Ok(pull_fact(url, &read_pull_head(url, gh).await?))
}

/// The head check rollup for the hand-out follower, read with the `gh` of herder's own process. A text-command runner
/// has no login of its own and reads on the host of its chat instead (`chatgpt::text_run::read_checks`); both ask `gh`
/// for the same and read its answer the same way.
pub(crate) async fn read_pull_head(url: &str, gh: &Path) -> Result<Value, String> {
    if pull_url(url).as_deref() != Some(url) || url.contains("/pull/0")
        || url.split('/').nth(3).is_some_and(|owner| owner.contains(['.', '_']))
        || url.split('/').any(|part| matches!(part, "." | "..")) {
        return Err("invalid PR address: expected https://github.com/OWNER/REPO/pull/N".into());
    }
    let command = tokio::process::Command::new(gh)
        .args(["pr", "view", url, "--json", checks::GH_FIELDS])
        .env("GH_PROMPT_DISABLED", "1")
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(TIMEOUT, command).await
        .map_err(|_| "gh pr view timed out")?
        .map_err(|error| format!("could not run gh: {error}"))?;
    checks::read_of(output.status.code().map(i64::from), &String::from_utf8_lossy(&output.stdout), &String::from_utf8_lossy(&output.stderr))
}

/// The checkout the session was opened in. Agents may work in another one, so the folder is named.
async fn checkout(cwd: &str) -> Option<Value> {
    let read = async |args: &[&str]| tokio::time::timeout(TIMEOUT, git(Path::new(cwd), GIT_LIMIT, args)).await.ok()?.ok();
    let head = read(&["log", "-1", "--format=%h %cI %s"]).await?;
    let changed = read(&["status", "--porcelain"]).await.map(|text| text.lines().count());
    let unpushed = read(&["rev-list", "--count", "@{upstream}..HEAD"]).await.and_then(|text| text.parse::<u64>().ok());
    Some(json!({
        "folder": cwd, "branch": read(&["branch", "--show-current"]).await, "last_commit": head,
        "uncommitted_files": changed, "unpushed_commits": unpushed,
    }))
}

/// Effect: the facts about what `text` claims. None when it names nothing and there is no checkout.
pub async fn collect(cwd: Option<&str>, text: &str) -> Option<Value> {
    let named = named(text);
    let mut pulls = Vec::new();
    for url in &named.pulls {
        pulls.push(leader_fact(url, pull(url, Path::new("gh")).await));
    }
    let files: Vec<Value> = named.files.iter().filter_map(|file| {
        let path = Path::new(cwd.unwrap_or("/")).join(file);
        (cwd.is_some() || file.starts_with('/')).then(|| json!({"path": path, "exists": path.exists()}))
    }).collect();
    let checkout = match cwd {
        Some(cwd) => checkout(cwd).await,
        None => None,
    };
    let found = checkout.is_some() || !pulls.is_empty() || !files.is_empty();
    found.then(|| json!({"session_checkout": checkout, "pull_requests": pulls, "named_files": files}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_names_pulls_and_files() {
        let text = "Готово: [PR](https://github.com/a/b/pull/12/files), https://github.com/a/b/pull/12#x и https://github.com/a/b/issues/3.\n\
            Правил `src/main.rs:40`, /srv/app/config.toml. Страница example.com/x.html, и/или, ../up.rs, v1.2/3, https://x.y/z.js";
        let found = named(text);
        assert_eq!(found.pulls, ["https://github.com/a/b/pull/12"]);
        assert_eq!(found.files, ["src/main.rs", "/srv/app/config.toml"]);
        let many: String = (0..20).map(|n| format!("a/{n}.rs ")).collect();
        assert_eq!(named(&many).files.len(), MAX_FILES);
        assert_eq!(named(&many).files.last().unwrap(), "a/19.rs");
    }

    #[test]
    fn newest_run_and_terminal_states() {
        for (state, passed, failed) in [
            ("OPEN", 1, json!([{"name":"build", "detailsUrl":"new"}])),
            ("MERGED", 0, json!([])),
            ("CLOSED", 0, json!([])),
        ] {
            let answer = json!({"state":state, "statusCheckRollup":[
                {"name":"build","startedAt":"2026-02-01","conclusion":"FAILURE","detailsUrl":"new"},
                {"name":"build","startedAt":"2026-01-01","conclusion":"SUCCESS"},
                {"name":"test","startedAt":"2026-01-01","conclusion":"FAILURE"},
                {"name":"test","startedAt":"2026-02-01","conclusion":"SUCCESS"}
            ]});
            let fact = pull_fact("u", &answer);
            assert_eq!(fact["state"], state);
            assert_eq!(fact["checks"], json!({"passed":passed,"failed":failed,"pending":[]}));
        }

        // A queued rerun has no start time yet, so it must not hide behind the finished run of the same name.
        for started_at in [Value::Null, Value::from(""), Value::from("0001-01-01T00:00:00Z")] {
            for queued_first in [true, false] {
                let finished = json!({"name":"build","startedAt":"2026-02-01","conclusion":"SUCCESS"});
                let queued = json!({"name":"build","startedAt":started_at.clone(),"status":"IN_PROGRESS"});
                let rollup = if queued_first { vec![queued, finished] } else { vec![finished, queued] };
                let fact = pull_fact("u", &json!({"state":"OPEN","statusCheckRollup":rollup}));
                assert_eq!(fact["checks"], json!({"passed":0,"failed":[],"pending":["build"]}),
                    "queued first: {queued_first}, startedAt: {started_at}");
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn pull_operation_uses_gh_and_reports_errors() {
        let dir = tempfile::tempdir().unwrap();
        let gh = dir.path().join("gh");
        let url = "https://github.com/a/b/pull/12";
        assert!(pull(url, &gh).await.unwrap_err().contains("gh"));
        crate::local_owner::test_support::write_executable(&gh, r#"#!/bin/sh
if [ "$1 $2 $3 $4" = 'pr view https://github.com/a/b/pull/12 --json' ]; then
  echo '{"state":"OPEN","headRefName":"topic"}'
else
  echo 'not signed in' >&2; exit 1
fi
"#);
        assert_eq!(pull(url, &gh).await.unwrap()["branch"], "topic");
        assert!(pull("https://github.com/a/b/pull/1", &gh).await.unwrap_err().contains("not signed in"));
        for invalid in ["https://example.com/a/b/pull/1", "https://github.com/a/b/pull/0", "https://github.com/a/b/pull/1/files"] {
            assert!(pull(invalid, &gh).await.unwrap_err().contains("invalid"));
        }
    }

    #[test]
    fn checks_are_told_apart() {
        let answer = json!({"state": "OPEN", "isDraft": false, "headRefName": "f", "mergeable": "MERGEABLE", "statusCheckRollup": [
            {"name": "unit", "conclusion": "SUCCESS"}, {"name": "e2e", "conclusion": "FAILURE"},
            {"name": "lint", "conclusion": "", "status": "IN_PROGRESS"}, {"name": "parked", "conclusion": "CANCELLED"}, {"context": "legacy", "state": "ERROR"}, {"name": "skip", "conclusion": "SKIPPED"},
        ]});
        let fact = pull_fact("u", &answer);
        assert_eq!(leader_fact("u", Ok(fact))["checks"], json!({"passed": 1, "failed": ["e2e", "legacy"], "pending": ["lint", "parked"]}));
        assert_eq!(leader_fact("u", Err("offline".into())), json!({"url": "u", "state": "unknown"}));
    }

    #[test]
    fn the_pr_read_requests_and_exposes_the_merge_commit_for_rollout() {
        let oid = "a".repeat(40);
        let fact = pull_fact("u", &json!({"state":"MERGED","mergeCommit":{"oid":oid}}));
        assert!(checks::GH_FIELDS.split(',').any(|field| field == "mergeCommit"));
        assert_eq!(fact["mergeCommit"].as_str(), Some(oid.as_str()));
    }

    #[test]
    fn pull_fact_reports_conflict_base_and_unknown_mergeability() {
        let pull = |mergeable: Value, merge_state: Value| pull_fact("u", &json!({"state":"OPEN", "mergeable":mergeable,
            "mergeStateStatus":merge_state, "baseRefName":"main", "statusCheckRollup":[
                {"name":"CodeRabbit", "conclusion":"NEUTRAL"}
            ]}));
        let conflict = pull(json!("CONFLICTING"), json!("DIRTY"));
        assert_eq!((conflict["conflict"].clone(), conflict["base"].clone(), conflict["checks"].clone()),
            (json!(true), json!("main"), json!({"passed":0,"failed":[],"pending":[]})));
        assert_eq!(pull(json!("MERGEABLE"), json!("CLEAN"))["conflict"], json!(false));
        assert_eq!(pull(Value::Null, json!("UNKNOWN"))["conflict"], Value::Null);
        assert_eq!(pull(json!("MERGEABLE"), json!("DIRTY"))["conflict"], json!(true));
    }
    #[test]
    fn finished_neutral_and_skipped_checks_are_not_pending() {
        let fact = pull_fact("u", &json!({"state":"OPEN", "statusCheckRollup":[
            {"name":"build", "conclusion":"SUCCESS"},
            {"name":"macos", "conclusion":"SKIPPED"},
            {"name":"review", "conclusion":"NEUTRAL"}
        ]}));
        assert_eq!(fact["checks"], json!({"passed":1,"failed":[],"pending":[]}));
    }
    fn message(id: &str, role: Role, text: &str) -> crate::adapters::chatgpt::NormalizedMessage {
        crate::adapters::chatgpt::NormalizedMessage { question: None,
            id: id.into(), role, text: text.into(), attachments: vec![], create_time: None, model: None,
            phase: None, completion_status: None, end_turn: None, tools: None, effort: None,
        }
    }

    #[test]
    fn facts_are_collected_only_before_a_review() {
        let view = |messages: &[(&str, Role, &str)]| ConversationSnapshot {
            messages: messages.iter().map(|(id, role, text)| message(id, role.clone(), text)).collect(),
            omitted: None,
            contiguous_tail_start: None,
        };
        let command = ("c", Role::User, "/goal ship");
        let answer = ("a", Role::Assistant, "done");
        let at = |cursor: &str| {
            let mut record = ChatRecord::new("oc", "s");
            record.cursor = Some(cursor.into());
            record
        };
        let cases = [
            ("a new command with its answer", None, vec![command.clone(), answer.clone()], true),
            ("the answer is not there yet", None, vec![command.clone()], false),
            ("a plain talk", None, vec![("u", Role::User, "hi"), answer.clone()], false),
            ("the command was handled before", Some(at("c")), vec![command, answer], false),
        ];
        for (name, record, messages, expected) in cases {
            assert_eq!(due(record.as_ref(), &view(&messages)), expected, "{name}");
        }
        let goal = Goal { text: "ship".into(), check: Some("tests".into()), ..Goal::default() };
        assert_eq!(claimed_text(&view(&[("a", Role::Assistant, "done")]), Some(&goal)), "ship\ntests\ndone");
    }

    #[tokio::test]
    async fn the_checkout_and_named_files_are_read() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_str().unwrap();
        assert_eq!(collect(Some(cwd), "нет ничего").await, None, "not a checkout, nothing named");
        for args in [vec!["init", "-q", "-b", "work"], vec!["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "one"]] {
            assert!(std::process::Command::new("git").arg("-C").arg(cwd).args(args).status().unwrap().success());
        }
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/a.rs"), "").unwrap();
        let facts = collect(Some(cwd), "src/a.rs и src/b.rs").await.unwrap();
        assert_eq!((&facts["session_checkout"]["branch"], &facts["session_checkout"]["uncommitted_files"]), (&json!("work"), &json!(1)));
        assert_eq!((&facts["named_files"][0]["exists"], &facts["named_files"][1]["exists"]), (&json!(true), &json!(false)));
    }
}
