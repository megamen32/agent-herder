//! A place of the hand-out may name members of the mail instead of an
//! instance: lasting chats (the ChatGPT Dots) that take work by letter. Here
//! only the decisions: which member is free, the one letter it gets, and what
//! the item says about its work. The workflow `hand-out` posts and waits.

use super::channel::{Channel, GoalState, HOLD_MS, Post, Standing, Task, quiet_for, standing};
use super::hand_out::{ANSWER_PART, LIST_PART, WORK_PART};
use super::take;
use serde::Serialize;
use serde_json::{Map, Value};

/// Thirty minutes to take an item, then 45 without
/// any movement. A run may pass shorter ones (tests).
pub const TAKE_MS: i64 = 30 * 60_000;
pub const QUIET_MS: i64 = 45 * 60_000;

/// What herder knows of one member of a place.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Seen {
    pub id: String,
    /// The topic where its session is bound: the letter goes there.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// Why it is not free; none means free.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why: Option<&'static str>,
    pub held: usize,
}

/// Pure: the free member with the fewest items, the first of the place on a tie.
pub fn pick(seen: &[Seen]) -> Option<&Seen> {
    seen.iter().filter(|seen| seen.why.is_none()).min_by_key(|seen| seen.held)
}

/// Pure: how many further items the free members take.
pub fn room(seen: &[Seen]) -> usize {
    seen.iter().filter(|seen| seen.why.is_none()).map(|seen| EACH.saturating_sub(seen.held)).sum()
}

/// Items a member holds at once: the Dots work several threads beside each other.
pub const EACH: usize = 6;

const ASLEEP: &str = "no session that letters can wake";
const BUSY: &str = "holds as many items as it takes";
const WAKE_FAILED: &str = "the last mailbox wake failed";
const THREADS_BUSY: &str = "its last room answer says all threads are busy";
const TAKEN: &str = "the owner took its room";
/// How `newcomers` marks a session it copied from another topic.
const COPIED: &str = "known-elsewhere";

/// The latest outcome for this binding, across topics. An unconfirmed wake
/// is not a failure; conflicting observations at the same time also fail open.
fn last_wake_failed(id: &str, session: &str, since: i64, channels: &[(String, Channel)], now_ms: i64) -> bool {
    let session = super::channel::session::canonical(session);
    channels.iter().filter_map(|(_, channel)| channel.wake_attempts.get(id)?.get(&session))
        .copied().filter(|(at, _)| *at > 0 && *at >= since && *at <= now_ms)
        .max_by_key(|&(at, failed)| (at, !failed))
        .is_some_and(|(_, failed)| failed)
}

/// Recognize an explicit leading status in the latest assistant turn, not
/// older answers, owner messages, quoted text, or a failed read.
fn last_answer_full(page: &Value) -> bool {
    static FULL: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(concat!(
            r"(?i)^(?:all (?:my )?(?:(?:[0-9]+|one|two|three|four|five|six) )?threads (?:are )?(?:currently )?busy",
            r"|все (?:(?:[0-9]+|пять|шесть) )?(?:потоки|потоков|треды|тредов|ветки|веток) заняты)",
            r"(?:\*\*)?(?:$|[.!;,—\n])",
        )).expect("valid thread status pattern")
    });
    let rows = page["page"]["messages"].as_array().or_else(|| page["messages"].as_array());
    rows.and_then(|rows| rows.iter().rev().find(|row| row["role"] == "assistant"))
        .and_then(|row| row["text"].as_str())
        .is_some_and(|text| {
            let text = text.trim();
            let occupied = text.lines().last()
                .and_then(|line| line.trim().strip_prefix("ТРЕДЫ:"))
                .and_then(|count| count.trim().parse::<usize>().ok());
            FULL.is_match(text.trim_start_matches("**"))
                || occupied.is_some_and(|count| count >= EACH)
        })
}

/// Pure: each member in the order of the place. `channels` are all topics;
/// `rooms` the answers of `session_messages` read for the members, where a
/// missing or unreadable one holds nothing back.
pub fn seen(members: &[String], channels: &[(String, Channel)], rooms: &Map<String, Value>, now_ms: i64) -> Vec<Seen> {
    members.iter().map(|id| {
        // Where it joined itself, before a topic that only copied its session.
        let bound_in = |copied: bool| channels.iter().find_map(|(topic, channel)| {
            let member = channel.members.get(id).filter(|m| (m.via.as_deref() == Some(COPIED)) == copied)?;
            let session = member.session.as_deref().filter(|s| !s.trim().is_empty())?;
            let since = member.session_at.as_deref().and_then(super::channel::parse_due).unwrap_or_default();
            Some((topic.clone(), session.to_owned(), since))
        });
        let bound = bound_in(false).or_else(|| bound_in(true));
        let held = channels.iter().map(|(_, channel)| channel.tasks.values().filter(|task| {
            // Its queue counts too: an unanswered ask is free for others after an
            // hour, but the member still has it to finish, for a day. Without a
            // readable time (0) it would never end, so that one does not count.
            task.assignee.as_deref() == Some(id.as_str()) && match standing(channel, task, now_ms) {
                Standing::Asked | Standing::Held => true,
                Standing::Free => (1..HOLD_MS).contains(&quiet_for(task, now_ms)),
                _ => false,
            }
        }).count()).sum::<usize>();
        let page = rooms.get(id);
        let why = match &bound {
            None => Some(ASLEEP),
            Some(_) if held >= EACH => Some(BUSY),
            Some(_) if page.is_some_and(|page| take::taken(page, now_ms.max(0) as u64)) => Some(TAKEN),
            Some((_, session, since)) if last_wake_failed(id, session, *since, channels, now_ms) => Some(WAKE_FAILED),
            Some(_) if page.is_some_and(last_answer_full) => Some(THREADS_BUSY),
            _ => None,
        };
        let (topic, session) = bound.map(|(topic, session, _)| (topic, session)).unzip();
        Seen { id: id.clone(), topic, session, why, held }
    }).collect()
}

const HOW: &str = "How to answer: when you start,";

/// The letter that hands a member its next piece of work. It never waits: the
/// model that judges letters read 19 of 42 as "nobody is blocked" on 31.12.
pub fn asks_for_work(post: &Post) -> bool {
    post.from.starts_with("herder-hands-") && post.text.contains(HOW)
}

/// The one letter: the request first, how to answer right after it, then
/// what every worker is told. What stands low in a letter gets lost.
pub fn letter(task: &Task, topic: &str, member: &str, prompt: &str, folder: &str) -> String {
    let at = |state: &str| format!(r#"goal_set {{"topic":"{topic}","me":"{member}","id":"{}","state":"{state}"}}"#, task.id);
    let how = format!(
        "{HOW} {}. When you end, the same with \"state\":\"done\", or \"blocked\" if you cannot, and in note the result and the PR address. On server-100 build and test with the ordinary command from PATH (`cargo test`): it takes its share of the machine by itself and waits when there is no room. Look at ALL check runs of the head.",
        at("active"),
    );
    let rest = prompt
        .replace(WORK_PART, &format!("Work in {folder} on server-100, through GPT Admin (shell:server-100), and follow its AGENTS.md. The own workspace of a coding thread is read-only: tell every thread you start to use GPT Admin as well."))
        .replace(LIST_PART, "")
        .replace(ANSWER_PART, "");
    format!("{}\n\n{how}\n\n{}", task.goal.text.trim(), rest.trim())
}

/// What the workflow does after a look at the item.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum Step {
    Wait,
    Remind { text: String },
    /// Take the item back and go on with the next place. `late` is the short
    /// letter that tells the member the item went on.
    Back { note: String, late: String },
    /// The member says it is done; the checks decide as for every worker.
    Done {
        note: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        pr: Option<String>,
    },
    /// Somebody else gave the item away; the run leaves it.
    Gone,
}

/// The item given to a member, and the letter that asked it.
pub struct Given<'a> {
    pub member: &'a str,
    pub given_ms: i64,
    pub letter_seq: Option<u64>,
    pub take_ms: i64,
    pub quiet_ms: i64,
    pub reminded: bool,
}

fn pr(text: &str) -> Option<String> {
    let start = text.find("https://github.com/")?;
    let url: String = text[start..].chars().take_while(|c| !c.is_whitespace() && !matches!(c, ')' | ',' | ';' | '"')).collect();
    let (_, number) = url.trim_end_matches('/').rsplit_once("/pull/")?;
    (!number.is_empty() && number.chars().all(|c| c.is_ascii_digit())).then_some(url)
}

/// Pure: what the item and the member's answers to the letter say now.
/// `active` or any answer to the letter counts as taken.
pub fn step(task: Option<&Task>, letters: &Channel, given: &Given<'_>, now_ms: i64) -> Step {
    let member = given.member;
    let Some(task) = task.filter(|task| task.assignee.as_deref() == Some(member)) else { return Step::Gone };
    let said = task.goal.note.clone().unwrap_or_default();
    let late = format!("The item {} went on to another worker; you need not answer it.", task.id);
    let back = |note: String| Step::Back { note, late: late.clone() };
    let replies = letters.posts.iter().filter(|post| post.from == member && given.letter_seq.is_some() && post.reply_to == given.letter_seq);
    let answered = replies.filter_map(|post| super::channel::parse_due(post.at.as_deref()?)).max();
    match task.goal.state {
        GoalState::Done => Step::Done { pr: pr(&said), note: said },
        GoalState::Blocked | GoalState::Cancelled => back(format!("{member} could not do it: {said}")),
        GoalState::Open if answered.is_none() => {
            let minutes = given.take_ms / 60_000;
            if now_ms - given.given_ms >= given.take_ms { back(format!("{member} did not take it within {minutes} minutes.")) } else { Step::Wait }
        }
        GoalState::Open | GoalState::Active => {
            let last = (now_ms - quiet_for(task, now_ms)).max(answered.unwrap_or(i64::MIN)).max(given.given_ms);
            if now_ms - last < given.quiet_ms {
                return if !given.reminded && now_ms - last >= given.quiet_ms / 2 {
                    Step::Remind { text: format!("Finish {}.\nAnswer done or blocked with what stops you.", task.id) }
                } else { Step::Wait };
            }
            let reported = if said.is_empty() { String::new() } else { format!(" It said: {said}") };
            back(format!("{member} took it, then nothing moved for {} minutes.{reported}", given.quiet_ms / 60_000))
        }
    }
}

#[cfg(test)]
#[path = "hand_out_member_tests.rs"]
mod tests;
