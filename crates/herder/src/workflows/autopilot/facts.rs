//! What herder itself can see about the executor's claims: the session's git checkout, the pull requests and the
//! files its text names. The leader checks the claims against it. A fact that cannot be read is told as
//! unknown and stops nothing.
use super::{ChatRecord, tick::Effect};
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
fn pull_url(word: &str) -> Option<String> {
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

/// Pure: the answer of `gh pr view` as the leader sees it.
fn pull_fact(url: &str, answer: Option<&Value>) -> Value {
    let Some(answer) = answer else {
        return json!({"url": url, "state": "unknown"});
    };
    let (mut passed, mut failed, mut pending) = (0usize, Vec::new(), Vec::new());
    for check in answer["statusCheckRollup"].as_array().into_iter().flatten() {
        let name = check["name"].as_str().or(check["context"].as_str()).unwrap_or("check").to_owned();
        // A check run has a conclusion once completed; a commit status has only a state.
        let result = check["conclusion"].as_str().filter(|text| !text.is_empty()).or(check["state"].as_str());
        match result {
            Some("SUCCESS" | "NEUTRAL" | "SKIPPED") => passed += 1,
            None | Some("PENDING" | "EXPECTED") => pending.push(name),
            Some(_) => failed.push(name),
        }
    }
    json!({
        "url": url, "state": answer["state"], "draft": answer["isDraft"], "branch": answer["headRefName"],
        "mergeable": answer["mergeable"], "checks": {"passed": passed, "failed": failed, "pending": pending},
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

async fn pull(url: &str) -> Value {
    let command = tokio::process::Command::new("gh")
        .args(["pr", "view", url, "--json", "state,isDraft,headRefName,mergeable,statusCheckRollup"])
        .env("GH_PROMPT_DISABLED", "1")
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(TIMEOUT, command).await.ok().and_then(Result::ok);
    let answer = output.filter(|output| output.status.success()).and_then(|output| serde_json::from_slice(&output.stdout).ok());
    pull_fact(url, answer.as_ref())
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
        pulls.push(pull(url).await);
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
    fn checks_are_told_apart() {
        let answer = json!({"state": "OPEN", "isDraft": false, "headRefName": "f", "mergeable": "MERGEABLE", "statusCheckRollup": [
            {"name": "unit", "conclusion": "SUCCESS"}, {"name": "e2e", "conclusion": "FAILURE"},
            {"name": "lint", "conclusion": "", "status": "IN_PROGRESS"}, {"context": "legacy", "state": "ERROR"}, {"name": "skip", "conclusion": "SKIPPED"},
        ]});
        assert_eq!(pull_fact("u", Some(&answer))["checks"], json!({"passed": 2, "failed": ["e2e", "legacy"], "pending": ["lint"]}));
        assert_eq!(pull_fact("u", None), json!({"url": "u", "state": "unknown"}));
    }
    fn message(id: &str, role: Role, text: &str) -> crate::adapters::chatgpt::NormalizedMessage {
        crate::adapters::chatgpt::NormalizedMessage {
            id: id.into(), role, text: text.into(), attachments: vec![], create_time: None, model: None,
            phase: None, completion_status: None, end_turn: None,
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
