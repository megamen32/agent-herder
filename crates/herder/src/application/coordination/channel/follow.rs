//! An event is a shared item that others follow. Whoever needs the outcome of
//! somebody's work follows its item, or files one for it; whoever does the
//! work changes the item once and need not know whom that concerns. News is
//! what changes for those who wait: the item closed, opened again, blocked, or
//! got another note. Todos stay silent.

use super::deferred::{HOLD_MS, parse_due, quiet_for};
use super::gather::About;
use super::goal::{GoalLine, GoalState};
use super::model::Channel;
use super::parse::line_id;
use super::task::{Clock, Task, TaskLine, start_of, task_key};

/// How many of those who wait a letter names.
const NAMED: usize = 10;

/// Whether the line asks for news without taking the work on.
fn listens(line: &TaskLine) -> bool {
    let hands_over = line.assignee.as_deref().is_some_and(|who| who.trim() != line.goal.from);
    line.follow == Some(true)
        && match line.goal.state {
            None | Some(GoalState::Open) => true,
            Some(GoalState::Active) => hands_over,
            Some(_) => false,
        }
}

/// Changes nothing but who follows, so it says nothing of how the work goes.
pub(super) fn only_follows(line: &TaskLine) -> bool {
    line.follow.is_some() && line.title.is_none() && no_news(line)
}

/// Only another name or follower: the item keeps the time of its last movement.
pub(super) fn no_news(line: &TaskLine) -> bool {
    let bare = TaskLine {
        title: line.title.clone(),
        cwd: line.cwd.clone(),
        id: line.id.clone(),
        follow: line.follow,
        goal: GoalLine {
            from: line.goal.from.clone(),
            session: line.goal.session.clone(),
            via: line.goal.via.clone(),
            at: line.goal.at.clone(),
            ..GoalLine::default()
        },
        ..TaskLine::default()
    };
    (line.follow.is_some() || line.title.is_some()) && *line == bare
}

/// What a follower's call means. An open item keeps its words, its state and
/// its worker, so that two agents may file the same event. A new item is about
/// work that somebody is doing already, unless the call says `open`.
pub(super) fn as_follower(current: Option<&Task>, line: TaskLine) -> TaskLine {
    if !listens(&line) {
        return line;
    }
    let nobody = || Some(String::new());
    match current {
        Some(task) if task.goal.state.open() || line.goal.state.is_none() => TaskLine {
            id: line.id,
            follow: line.follow,
            assignee: line.assignee.filter(|who| !who.trim().is_empty() && task.goal.state.open() && task.assignee.is_none()),
            goal: GoalLine {
                from: line.goal.from,
                session: line.goal.session,
                via: line.goal.via,
                at: line.goal.at,
                ..GoalLine::default()
            },
            ..TaskLine::default()
        },
        None if line.goal.state.is_none() => TaskLine {
            assignee: line.assignee.or_else(nobody),
            goal: GoalLine { state: Some(GoalState::Active), ..line.goal },
            ..line
        },
        _ => line,
    }
}

/// Too late to be woken: the item is closed, and its answer has the news.
pub(super) fn missed(current: Option<&Task>, line: &TaskLine) -> bool {
    current.is_some_and(|task| !task.goal.state.open()) && line.follow == Some(true) && only_follows(line)
}

/// Who follows after a line. Filed anew under the same id, it is another event.
pub(super) fn followers(current: Option<&Task>, line: &TaskLine) -> Vec<String> {
    let anew = |task: &&Task| !task.goal.state.open() && line.goal.text.is_some();
    let mut followers = current.filter(|task| !anew(task)).map_or(vec![], |task| task.followers.clone());
    if let Some(follow) = line.follow {
        let known = followers.iter().any(|id| *id == line.goal.from);
        if follow && !known {
            followers.push(line.goal.from.clone());
        } else if !follow {
            followers.retain(|id| *id != line.goal.from);
        }
    }
    followers
}

/// What happened, in the words of the letter; `None` when it is no news.
fn happened(before: &Task, after: &Task) -> Option<&'static str> {
    let (was, is) = (before.goal.state, after.goal.state);
    Some(match is {
        GoalState::Done if was != is => "it is over",
        GoalState::Cancelled if was != is => "it was cancelled, so what you wait for may not have happened",
        _ if is.open() && !was.open() => "it is open again, so the last news no longer holds",
        GoalState::Blocked => return None, // The blocked-item handoff replaces broadcast news.
        _ if before.goal.note == after.goal.note || after.goal.note.is_none() => return None,
        _ if is.open() => "news, it is not over yet",
        _ => "it stays closed, but the result is told anew",
    })
}

/// The letter to everyone who follows, but for whoever wrote the change.
pub(super) fn news(topic: &str, before: &Task, after: &Task, by: &str) -> Option<(Vec<String>, String)> {
    let to: Vec<String> = after.followers.iter().filter(|id| *id != by).cloned().collect();
    let what = happened(before, after).filter(|_| !to.is_empty())?;
    let note = after.goal.note.as_ref().map_or(String::new(), |note| format!("\n{by} says: {}", start_of(note)));
    let check = after.goal.check.as_ref().map_or(String::new(), |check| format!("\nDone when: {}", start_of(check)));
    let next = match after.goal.state {
        GoalState::Done => "This is a claim: check what you build on, then go on with what waited for it. When it does not hold, set state open with the reason in note, and everyone who follows is told.",
        GoalState::Cancelled => "Do not count on it. Nothing more will come: look for another way, or file it again if it is still needed.",
        _ => "The next news comes by itself, do not poll.",
    };
    let text = format!(
        "You follow \"{id}\" in the shared list \"{topic}\": {what}.\n{text}{note}{check}\n\n{next} No more news of it: goal_set {{\"topic\":\"{topic}\",\"me\":\"<your id>\",\"id\":\"{id}\",\"follow\":false}}.",
        id = after.id,
        text = start_of(&after.goal.text),
    );
    Some((to, text))
}

/// What a worker is told about those who wait; empty when nobody does.
pub(super) fn how_to_tell(topic: &str, task: &Task, to: &str) -> String {
    let others: Vec<&str> = task.followers.iter().map(String::as_str).filter(|id| *id != to).collect();
    if others.is_empty() {
        return String::new();
    }
    // Any number may follow, but a letter has a limit.
    let more = others.len().saturating_sub(NAMED);
    let more = if more > 0 { format!(" and {more} more") } else { String::new() };
    format!(
        "\n\nWaiting for it: {}{more}. Herder tells them, you need not write to anyone. It is over: goal_set {{\"topic\":\"{topic}\",\"me\":\"{to}\",\"id\":\"{id}\",\"state\":\"done\",\"note\":\"what is true now\"}} wakes them all, once. A part can be used already: the same call with only note, saying who may start what. Progress that changes nothing for them goes into todos and wakes nobody.",
        others[..others.len().min(NAMED)].join(", "),
        id = task.id,
    )
}

/// To the member that is said to do the work already.
pub(super) fn worker_letter(topic: &str, task: &Task, by: &str, to: &str) -> String {
    format!(
        "Shared list \"{topic}\", item {id}: {by} says that you are doing this now.\n{text}{how}\n\nNot you: goal_set {{\"topic\":\"{topic}\",\"me\":\"{to}\",\"id\":\"{id}\",\"assignee\":\"<who does it, or empty>\"}}.",
        id = task.id,
        text = start_of(&task.goal.text),
        how = how_to_tell(topic, task, to),
    )
}

/// To a worker whose item somebody began to follow.
pub(super) fn first_follower(topic: &str, before: Option<&Task>, after: &Task) -> Option<(String, String)> {
    let to = after.assignee.clone().filter(|_| after.goal.state.open())?;
    before.filter(|task| task.goal.state.open() && task.followers.iter().all(|id| *id == to))?;
    let how = Some(how_to_tell(topic, after, &to)).filter(|how| !how.is_empty())?;
    Some((to, format!("Your item {} in the shared list \"{topic}\" matters to others.{how}", after.id)))
}

/// What the answer to a follower adds.
pub fn follow_hint(task: &Task) -> Option<String> {
    if !task.goal.state.open() {
        return Some("This is already over: note says how it ended, nothing more will come. If it happens again, file it anew: the same call with text, state active and assignee (empty when you do not know who does it).".into());
    }
    let nobody = task.assignee.is_none();
    nobody.then(|| "Nobody is named as doing this, so nobody knows that you wait. Pass assignee, the mailbox id of whoever does it: it gets a letter that says how to tell you.".into())
}

/// A worker that said nothing for a day may be gone: those who wait are told
/// once, and so is the worker. Addressee, text, nonce and the item.
pub(super) fn silent(channel: &Channel, topic: &str, clock: &Clock<'_>) -> Vec<(Vec<String>, String, String, About)> {
    let quiet = |task: &&Task| {
        task.goal.state == GoalState::Active && !task.needs_owner && !task.followers.is_empty() && quiet_for(task, clock.now_ms) >= HOLD_MS
    };
    let letter = |task: &Task| {
        let at = task.goal.at.as_deref().and_then(parse_due)?;
        let worker = task.assignee.as_ref().filter(|who| !task.followers.contains(who));
        let to: Vec<String> = task.followers.iter().chain(worker).cloned().collect();
        let who = task.assignee.as_deref().unwrap_or("nobody named");
        let text = format!(
            "Shared list \"{topic}\", item {id}: no word for a day from {who}, who is doing it.\n{text}\n\nWhoever does it: goal_set {{\"topic\":\"{topic}\",\"me\":\"<your id>\",\"id\":\"{id}\",\"state\":\"active\"}} when it goes on, state done with the result in note when it is over. Whoever waits: look for yourself whether it is done; if so, close it for everyone. Any agent may take it now.",
            id = task.id,
            text = start_of(&task.goal.text),
        );
        let nonce = format!("silent-{}", line_id(&format!("{}|{at}", task_key(&task.id))));
        Some((to, text, nonce, About::of(&task.id, false)))
    };
    channel.tasks.values().filter(quiet).filter_map(letter).collect()
}

#[cfg(test)]
#[path = "follow_tests.rs"]
mod tests;
