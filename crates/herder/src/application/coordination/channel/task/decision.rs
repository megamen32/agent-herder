use super::*;
use super::super::deferred::{ANSWER_MS, quiet_for};
use super::super::decide::{PostDecision, PostInput, decide_post};
use super::super::gather::{self, About};
use super::super::model::{Entry, Kind};
use super::super::parse::render_entry;
use super::super::plan::{released, results, starter, waited_for};
use super::super::tag::Tag;

/// Who works on it now; taking it away or freeing it needs an explicit `assignee`.
fn held_by<'a>(channel: &Channel, current: Option<&'a Task>, line: &TaskLine, now_ms: i64) -> Option<&'a str> {
    let task = current.filter(|task| standing(channel, task, now_ms) != Standing::Free)?;
    let working = matches!(task.goal.state, GoalState::Active | GoalState::Blocked);
    let moves = matches!(line.goal.state, Some(GoalState::Active | GoalState::Open));
    let taking = moves && line.assignee.is_none();
    // A worker of the hand-out holds it for its run: a late answer of the one
    // it was taken back from neither closes nor changes it.
    let says = line.goal.state.is_some() || line.goal.note.is_some();
    let hands = |holder: &str| super::super::super::hand_out::is_hands(holder) && says && line.assignee.is_none();
    let reserved = task.member_reservation && says && line.assignee.is_none();
    task.assignee
        .as_deref()
        .filter(|holder| (reserved || (working && (taking || hands(holder)))) && *holder != line.goal.from)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskDecision {
    pub task: Task,
    /// This change saved herder's default date for put-off work.
    pub defaulted_due: bool,
    /// Somebody else is on it, so nothing changed.
    pub held_by: Option<String>,
    /// Who gets a letter about it.
    pub asked: Option<String>,
    /// The items that waited only for this one and may start now.
    pub released: Vec<String>,
    /// Who gets the news, of those that follow it.
    pub told: Vec<String>,
    /// The lines to append.
    pub line: Option<String>,
}

pub struct Clock<'a> {
    pub now_ms: i64,
    pub at: &'a str,
    pub new_id: &'a str,
}

/// Closing needs the proof in the same call: an older note tells of the work
/// on the way, not of its end.
fn lacks_proof(current: Option<&Task>, line: &TaskLine) -> bool {
    let closed = current.is_some_and(|task| task.goal.state == GoalState::Done);
    line.goal.state == Some(GoalState::Done) && !closed && given(&line.goal.note).is_none()
}

fn letter(topic: &str, task: &Task, to: &str) -> String {
    let check = task
        .goal
        .check
        .as_ref()
        .map_or(String::new(), |check| format!("\nDone when: {}", start_of(check)));
    format!(
        "Shared list \"{topic}\", item {id} is for you:\n{text}{check}\n\nTake it: goal_set {{\"topic\":\"{topic}\",\"me\":\"{to}\",\"id\":\"{id}\",\"state\":\"active\"}}. Cannot take it: state open, and the reason in note.{how}",
        how = follow::how_to_tell(topic, task, to),
        id = task.id,
        text = start_of(&task.goal.text),
    )
}

/// Tells the author what closed, with the result and the way back.
fn check_letter(topic: &str, task: &Task, by: &str) -> String {
    let said = |name: &str, text: &Option<String>| {
        let text = text.as_ref().map(|text| start_of(text));
        text.map_or(String::new(), |text| format!("\n{name}: {text}"))
    };
    format!(
        "Shared list \"{topic}\": {by} closed the item {id} that you filed:\n{text}{proof}{check}\n\nThis is a claim: check it yourself. When the result does not hold: goal_set {{\"topic\":\"{topic}\",\"me\":\"{author}\",\"id\":\"{id}\",\"state\":\"open\",\"assignee\":\"{by}\",\"note\":\"what is wrong\"}}.",
        id = task.id,
        text = start_of(&task.goal.text),
        proof = said("Proof given", &task.goal.note),
        check = said("Done when", &task.goal.check),
        author = task.goal.from,
    )
}

/// Decides a change of a shared item. An item nobody holds is offered to the
/// member of its area by a letter, which is what wakes that member.
pub fn decide_task(
    channel: &Channel,
    topic: &str,
    mut line: TaskLine,
    clock: &Clock<'_>,
) -> Result<TaskDecision, Code> {
    let filed = line.id.trim().is_empty();
    if filed {
        line.id = task_id(line.goal.text.as_deref().ok_or("empty_text")?);
    }
    line.id = line.id.trim().into();
    check_task_line(&line)?;
    let current = channel.tasks.get(&task_key(&line.id));
    let line = super::super::owner_say::said(channel, current, line)?;
    let late = owner_ask::too_late(current, &line);
    // A follower's call changes nothing else, but one that asks or answers does.
    let line = if line.question.is_some() || line.choice.is_some() {
        owner_ask::settled(current, line, clock.now_ms)
    } else {
        follow::as_follower(current, line)
    };
    let (mut line, defaulted_due) = super::super::remind::dated(current, line, clock.now_ms);
    // An answer became the note, which has the limit of any other text.
    check_goal_line(&line.goal)?;
    let unchanged = |held_by: Option<&str>| {
        current.map(|task| TaskDecision {
            task: task.clone(),
            defaulted_due: false,
            held_by: held_by.map(Into::into),
            asked: None,
            released: vec![],
            told: vec![],
            line: None,
        })
    };
    let refiled = filed && line.follow.is_none() && current.is_some_and(|task| task.goal.state.open());
    // Two scans can pick different planners before either workflow takes the lock.
    // A free leaf can be reclaimed as ordinary work even if it still has \`until\`.
    if line.goal.state == Some(GoalState::Active) && super::super::super::hand_out::is_hands(&line.goal.from)
        && let Some(branch) = current.filter(|t| super::super::idle_plan::plannable(channel, t))
        && standing(channel, branch, clock.now_ms) != Standing::Free
        && branch.assignee.as_ref() != Some(&line.goal.from) {
        let other = channel.tasks.values().find(|t| t.goal.state == GoalState::Active
            && t.assignee.as_deref().is_some_and(super::super::super::hand_out::is_hands)
            && super::super::idle_plan::plannable(channel, t) && standing(channel, t, clock.now_ms) != Standing::Free);
        if let Some(holder) = other.and_then(|t| t.assignee.as_deref()) {
            return Ok(unchanged(Some(holder)).unwrap());
        }
        let due = standing(channel, branch, clock.now_ms) == Standing::Decide && super::super::planner::ready(channel, topic, branch, clock.now_ms);
        if !due && super::super::idle_plan::candidates(channel, branch, clock.now_ms).is_empty() {
            return Ok(unchanged(Some(&branch.goal.from)).unwrap());
        }
    }
    // A hand-out scan may have seen the item just before it was cancelled.
    if super::super::super::hand_out::is_hands(&line.goal.from) && line.goal.state == Some(GoalState::Active)
        && let Some(task) = current.filter(|task| !task.goal.state.open())
    {
        return Ok(unchanged(Some(&task.goal.from)).unwrap());
    }
    let holder = held_by(channel, current, &line, clock.now_ms);
    if (refiled || holder.is_some() || late || follow::missed(current, &line))
        && let Some(answer) = unchanged(holder)
    {
        return Ok(answer);
    }
    if current.is_some() && lacks_proof(current, &line) {
        return Err("proof_required_in_note");
    }
    let from = line.goal.from.clone();
    let mut next = next_task(current, line.clone()).ok_or("task_not_found")?;
    // A closed item that is filed again is as new.
    let known = current.filter(|task| task.goal.state.open());
    let ordinary = !super::super::tree::branch(channel, &next) && !super::super::tree::cancelled(channel, &next);
    if ordinary && known.is_none() && next.goal.state == GoalState::Open && next.assignee.is_none() && line.assignee.is_none() {
        // Offered, not taken: the state stays open and anyone may start it.
        line.assignee = member_for(channel, next.area.as_deref());
        next.assignee = line.assignee.clone();
    }
    let same = current.is_some_and(|task| {
        let goal = Goal {
            at: task.goal.at.clone(),
            ..next.goal.clone()
        };
        *task == Task { goal, ..next.clone() }
    });
    // Saying again that it is in work keeps the item from becoming free.
    let renews = line.goal.state == Some(GoalState::Active)
        && current.is_some_and(|task| quiet_for(task, clock.now_ms) >= ANSWER_MS);
    if same && !renews && let Some(answer) = unchanged(None) {
        return Ok(answer);
    }
    // An edit may free an item whose assignee was not told of it yet.
    let held = known.is_some_and(|task| standing(channel, task, clock.now_ms) == Standing::After);
    let blocked = next.goal.state == GoalState::Blocked;
    let asked = next
        .assignee
        .clone()
        .filter(|to| ordinary && !blocked && *to != from && next.goal.state.open())
        // Its letter comes when it is due, or when the items before it are closed.
        .filter(|_| !matches!(standing(channel, &next, clock.now_ms), Standing::Later | Standing::After))
        .filter(|to| held || known.and_then(|task| task.assignee.as_ref()) != Some(to));
    let closed = known.is_some() && next.goal.state == GoalState::Done && next.goal.from != from;
    // Whoever builds on it will see whether it holds; the author hears of the
    // end of the chain, not of every step.
    let closed = closed && !waited_for(channel, &next.id);
    let news = current.and_then(|task| follow::news(topic, task, &next, &from));
    let told = news.as_ref().map_or(vec![], |(to, _)| to.clone());
    // An author who follows gets the proof with the news.
    let closed = closed && !told.contains(&next.goal.from);
    // Somebody else said that it is being done; it was not handed over.
    let doing = next.goal.state == GoalState::Active && known.is_none_or(|task| task.assignee.is_none());
    let mail = match &asked {
        Some(to) if doing => Some((to.clone(), follow::worker_letter(topic, &next, &from, to))),
        Some(to) => Some((to.clone(), letter(topic, &next, to))),
        None => closed.then(|| (next.goal.from.clone(), check_letter(topic, &next, &from))),
    };
    let free = match known.filter(|_| !next.goal.state.open()) {
        Some(task) => released(channel, &task.id, clock.now_ms),
        None => vec![],
    };
    // Herder's news about an item waits for other such news (`gather`).
    let write_about = |to: Vec<String>, tag: Tag, text: &str, new_id: &str, about: Option<About>| {
        let input = PostInput {
            from: &from,
            text,
            kind: Kind::Message,
            tag: Some(tag),
            to,
            reply_to: None,
            paths: vec![],
            ttl_ms: None,
            nonce: None,
            via: line.goal.via.as_deref(),
            verified: false,
        };
        match (decide_post(channel, input, clock.now_ms, clock.at, new_id), about) {
            (Ok(decision), Some(about)) => gather::marked(decision, about),
            (Ok(PostDecision::Append { line, .. }), None) => Some(line),
            // The item matters more than the notice about it.
            _ => None,
        }
    };
    let write = |to: Vec<String>, tag: Tag, text: &str, new_id: &str| {
        write_about(to, tag, text, new_id, None)
    };
    let about = |task: &Task, open: bool| Some(About::of(&task.id, open));
    // An offer says that the item is open; who does it or who closed it, not.
    let offered = asked.is_some() && !doing;
    let post = mail.and_then(|(to, text)| write_about(vec![to], Tag::Important, &text, clock.new_id, about(&next, offered)));
    // Whoever closed the item reads in the answer what it released.
    let starts = free.iter().enumerate().filter_map(|(n, task)| {
        let to = starter(channel, task).filter(|to| *to != from)?;
        let text = format!("{}{}", letter(topic, task, &to), results(channel, task, &next));
        write_about(vec![to], Tag::Important, &text, &format!("{}-{n}", clock.new_id), about(task, true))
    });
    let starts: Vec<String> = starts.collect();
    let owner = owner_ask::mail(channel, topic, (current, &next), &from, &told, clock.now_ms)
        .or_else(|| super::super::owner_say::mail(topic, current, &next));
    let owner = owner.and_then(|(to, text)| write(to, Tag::Important, &text, &format!("{}-owner", clock.new_id)));
    let open = next.goal.state == GoalState::Open;
    let news = news.and_then(|(to, text)| write_about(to, Tag::Important, &text, &format!("{}-news", clock.new_id), about(&next, open)));
    // The worker is at it already; this can wait until its chat is awake.
    let first = follow::first_follower(topic, current, &next)
        .filter(|(to, _)| !blocked && post.is_none() && *to != from);
    let first = first.and_then(|(to, text)| write_about(vec![to], Tag::Report, &text, &format!("{}-first", clock.new_id), about(&next, false)));
    let asked = asked.filter(|_| post.is_some());
    let written = render_entry(&Entry::Task(line.clone()));
    let released = free.iter().map(|task| task.id.clone()).collect();
    Ok(TaskDecision {
        task: next,
        defaulted_due,
        held_by: None,
        asked,
        released,
        told: if news.is_some() { told } else { vec![] },
        // The change comes last: if the write breaks off, the call is repeated
        // and a letter comes twice, but none is lost.
        line: Some(post.into_iter().chain(starts).chain(news).chain(owner).chain(first).chain([written]).collect::<Vec<_>>().join("\n")),
    })
}
