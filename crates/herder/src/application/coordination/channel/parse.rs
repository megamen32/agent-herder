use super::address::{fold_address, fold_post, fold_read, fold_wake, valid_line};
use super::goal::{Goal, check_goal_line};
use super::personal;
use super::task::{check_areas, check_task_line, next_task, task_key};
use super::session::split;
use super::model::{Channel, Entry, Kind, MAX_TEXT_BYTES, Member, Post, Question, Refusal};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// Outcome of one line: blank lines are not entries and not errors.
#[derive(Debug, PartialEq, Eq)]
pub enum Parsed {
    Blank,
    Entry(Entry),
    Invalid,
}

/// Parses one file line. A line without `type` that carries `text` is a post,
/// so a hand-written `{"from":"x","text":"hi"}` is a valid letter. The code that
/// a notice puts behind an id is no part of it; older files still have it.
pub fn parse_line(line: &str) -> Parsed {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Parsed::Blank;
    }
    let Ok(mut value) = serde_json::from_str::<Value>(trimmed) else {
        return Parsed::Invalid;
    };
    let Some(object) = value.as_object_mut() else {
        return Parsed::Invalid;
    };
    if !object.contains_key("type") && object.contains_key("text") {
        object.insert("type".into(), "post".into());
    }
    for key in ["from", "assignee"] {
        if let Some(Value::String(id)) = object.get_mut(key) {
            let (plain, code) = split(id);
            if code.is_some() {
                *id = plain.to_owned();
            }
        }
    }
    let Ok(mut entry) = serde_json::from_value::<Entry>(value) else {
        return Parsed::Invalid;
    };
    let valid = match &mut entry {
        Entry::Post(post) => {
            if post.id.is_empty() {
                post.id = line_id(trimmed);
            }
            !post.from.trim().is_empty()
                && !post.text.is_empty()
                && post.text.len() <= MAX_TEXT_BYTES
        }
        Entry::Join(member) => {
            !member.from.trim().is_empty()
                && check_areas(member.areas.as_deref().unwrap_or_default()).is_ok()
        }
        Entry::Handover { from, .. }
        | Entry::Read { from, .. }
        | Entry::Wake { from, .. }
        | Entry::WakeAttempt { from, .. }
        | Entry::Later { from, .. }
        | Entry::Edit(super::model::Edit { from, .. })
        | Entry::Delete(super::model::Target { from, .. })
        | Entry::Claim(super::model::Target { from, .. }) => !from.trim().is_empty(),
        Entry::Answer(answer) => {
            !answer.from.trim().is_empty() && answer.text.len() <= MAX_TEXT_BYTES
        }
        Entry::Goal(goal) => check_goal_line(goal).is_ok(),
        Entry::PersonalGoal(line) => personal::valid(line),
        Entry::Task(task) => check_task_line(task).is_ok(),
        Entry::Address(line) => valid_line(line),
        Entry::Share { .. } => true,
    };
    if valid {
        Parsed::Entry(entry)
    } else {
        Parsed::Invalid
    }
}

/// A stable id for a hand-written letter: the same line gives the same id on
/// every fold, so readers can deduplicate on it.
pub fn line_id(line: &str) -> String {
    let digest = Sha256::digest(line.as_bytes());
    let hex: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    format!("h-{hex}")
}

/// Rebuilds a channel from its file content. Order of lines is the order of
/// events; post numbers come from that order, never from the file. A line
/// that cannot apply (bad JSON, an edit by someone else, an unverified claim)
/// is listed in `skipped` and left in the file.
pub fn fold(content: &str) -> Channel {
    let mut channel = Channel::default();
    for (index, line) in content.split('\n').enumerate() {
        let applied = match parse_line(line) {
            Parsed::Blank => true,
            Parsed::Invalid => false,
            Parsed::Entry(entry) => apply(&mut channel, entry),
        };
        if !applied {
            channel.skipped.push(index + 1);
        }
    }
    channel
}

fn post_by<'a>(channel: &'a mut Channel, id: &str, author: Option<&str>) -> Option<&'a mut Post> {
    channel
        .posts
        .iter_mut()
        .find(|post| post.id == id && author.is_none_or(|a| a == post.from))
}

fn record_goal(channel: &mut Channel, key: String, goal: Goal) {
    channel.members.entry(goal.from.clone()).or_insert_with(|| Member {
        from: goal.from.clone(), at: goal.at.clone(), ..Member::default()
    });
    channel.goals.insert(key, goal);
}

fn apply(channel: &mut Channel, entry: Entry) -> bool {
    match entry {
        Entry::Handover { .. } => {}
        Entry::Post(mut post) => {
            channel.last_seq += 1;
            post.seq = channel.last_seq;
            fold_post(channel, &post);
            channel
                .members
                .entry(post.from.clone())
                .or_insert_with(|| Member {
                    from: post.from.clone(),
                    at: post.at.clone(),
                    ..Member::default()
                });
            if post.kind == Kind::Question {
                channel
                    .questions
                    .insert(post.id.clone(), Question::default());
            }
            channel.posts.push(post);
        }
        Entry::Edit(edit) => {
            let Some(post) = post_by(channel, &edit.id, Some(&edit.from)) else {
                return false;
            };
            let question = post.kind == Kind::Question;
            if edit
                .kind
                .is_some_and(|kind| question || kind == Kind::Question)
            {
                return false;
            }
            if let Some(text) = edit.text {
                post.text = text;
            }
            if let Some(kind) = edit.kind {
                post.kind = kind;
            }
            if let Some(paths) = edit.paths {
                post.paths = paths;
            }
            if edit.expires_at_ms.is_some() {
                post.expires_at_ms = edit.expires_at_ms;
            }
        }
        Entry::Delete(target) => {
            let before = channel.posts.len();
            channel
                .posts
                .retain(|post| !(post.id == target.id && post.from == target.from));
            if channel.posts.len() == before {
                return false;
            }
            channel.questions.remove(&target.id);
        }
        Entry::Claim(target) => {
            let Some(question) = channel.questions.get_mut(&target.id) else {
                return false;
            };
            if !target.verified || question.closed {
                return false;
            }
            match question.claimed_by.as_deref() {
                None => question.claimed_by = Some(target.from),
                Some(holder) if holder == target.from => {}
                Some(_) => return false,
            }
        }
        Entry::Answer(answer) => {
            let Some(question) = channel.questions.get_mut(&answer.id) else {
                return false;
            };
            if !answer.verified || question.closed {
                return false;
            }
            question.answer = Some(answer.text);
            question.answered_by = Some(answer.from);
            question.closed = answer.close;
        }
        Entry::Goal(line) => {
            let Some((key, goal)) = personal::by_hand(&channel.goals, line) else {
                return false;
            };
            record_goal(channel, key, goal);
        }
        Entry::PersonalGoal(line) => {
            let key = personal::key(&line.id);
            let current = channel.goals.get(&key);
            if current.is_some_and(|goal| goal.from != line.goal.from) {
                return false;
            }
            let Some(goal) = personal::next(current, line) else {
                return false;
            };
            record_goal(channel, key, goal);
        }
        Entry::Task(line) => {
            let key = task_key(&line.id);
            let Some(task) = next_task(channel.tasks.get(&key), line) else {
                return false;
            };
            super::tree::record(channel, key, task);
        }
        Entry::Join(member) => {
            let slot = channel
                .members
                .entry(member.from.clone())
                .or_insert_with(|| Member {
                    from: member.from.clone(),
                    ..Member::default()
                });
            slot.about = member.about.or(slot.about.take());
            if member.session.is_some() {
                if member.session != slot.session {
                    channel.refused.remove(&member.from);
                }
                slot.session = member.session;
                slot.session_at = member.session_at.or(member.at.clone());
            }
            slot.areas = member.areas.or(slot.areas.take());
            slot.at = slot.at.take().or(member.at);
            slot.via = slot.via.take().or(member.via);
        }
        Entry::Address(line) => fold_address(channel, line),
        Entry::Read { from, up_to, .. } => {
            fold_read(channel, &from, up_to.min(channel.last_seq));
            let seen = channel.read.entry(from).or_default();
            *seen = (*seen).max(up_to.min(channel.last_seq));
        }
        Entry::WakeAttempt { from, session, at_ms, .. } => {
            observe_wake(channel, &from, &session, at_ms, true);
        }
        Entry::Wake {
            from, up_to, at_ms, given, unconfirmed, failed, session,
        } => {
            // Forwarded receipts mark individual letters given without waking a session.
            let forwarded_receipt =
                session.is_none() && up_to == 0 && !given.is_empty() && failed.is_none() && !unconfirmed;
            if !forwarded_receipt {
                let session = session.or_else(|| channel.members.get(&from)?.session.clone());
                if let Some(session) = session {
                    observe_wake(channel, &from, &session, at_ms, failed.is_some());
                }
            }
            let up_to = up_to.min(channel.last_seq);
            let sure = failed.is_none() && !unconfirmed;
            fold_wake(channel, &from, up_to, at_ms, &given, sure);
            if sure {
                channel.told.insert(from.clone(), at_ms);
            }
            match failed {
                Some(why) => {
                    let before = channel.woken.get(&from).map_or(0, |(seq, _)| *seq);
                    let after = channel.refused.get(&from).map_or(before, |earlier| earlier.after);
                    channel.refused.insert(from.clone(), Refusal { why, after })
                }
                None => channel.refused.remove(&from),
            };
            let sure = given.into_iter().map(|seq| (seq, !unconfirmed));
            channel.given.entry(from.clone()).or_default().extend(sure);
            let woken = channel.woken.entry(from).or_default();
            *woken = (*woken).max((up_to, at_ms));
        }
        Entry::Later { from, seq, .. } => {
            channel.later.entry(from).or_default().insert(seq);
        }
        Entry::Share {
            key_hash, revoked, ..
        } => {
            channel.key_generation += u64::from(revoked);
            channel.key_hash = if revoked { None } else { key_hash };
        }
    }
    true
}

fn observe_wake(channel: &mut Channel, from: &str, session: &str, at: i64, failed: bool) {
    let last = channel.wake_attempts.entry(from.to_owned()).or_default()
        .entry(super::session::canonical(session)).or_default();
    if at >= last.0 {
        *last = (at, failed);
    }
}

/// One file line for an entry, without the trailing newline. `v` marks the
/// format so later versions can tell old lines apart.
pub fn render_entry(entry: &Entry) -> String {
    let mut value = serde_json::to_value(entry).expect("mailbox entry serializes");
    if let Some(object) = value.as_object_mut() {
        object.insert("v".into(), 1.into());
    }
    value.to_string()
}
