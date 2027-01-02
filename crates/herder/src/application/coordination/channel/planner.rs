//! One decision request shared by the lead's letter and the model.
use super::deferred::{standing, Standing, ANSWER_MS, HERDER};
use super::{address, parse_due, task_key, tree, Channel, Task};
use std::fmt::Write;

fn lead(c: &Channel, topic: &str, task: &Task, now: i64) -> Option<String> {
    let to = address::local_to(c, topic, task.lead.as_deref()?);
    if let Some(role) = address::role_of(c, &to) {
        let entry = c.addresses.get(role)?;
        return (address::standing(entry, now) == address::Standing::Live).then(|| role.to_owned());
    }
    (!task.lead.as_deref()?.contains('@')).then_some(to)
}

fn nonce(c: &Channel, task: &Task) -> String {
    let last = tree::below(c, task)
        .into_iter()
        .filter_map(|t| t.goal.at.as_deref().and_then(parse_due))
        .max();
    format!(
        "plan-{}",
        super::parse::line_id(&format!(
            "{}|{:?}|{last:?}",
            task_key(&task.id),
            task.goal.at
        ))
    )
}

fn sent(c: &Channel, nonce: &str) -> Option<i64> {
    c.posts
        .iter()
        .rev()
        .find(|p| p.from == HERDER && p.nonce.as_deref() == Some(nonce))?
        .at
        .as_deref()
        .and_then(parse_due)
}

pub fn ready(c: &Channel, topic: &str, task: &Task, now: i64) -> bool {
    lead(c, topic, task, now).is_none()
        || sent(c, &nonce(c, task)).is_some_and(|at| now - at >= ANSWER_MS)
}

pub(super) fn letter(
    c: &Channel,
    topic: &str,
    task: &Task,
    now: i64,
) -> Option<(Vec<String>, String, String)> {
    let to = lead(c, topic, task, now)?;
    if standing(c, task, now) != Standing::Decide {
        return None;
    }
    let key = nonce(c, task);
    if sent(c, &key).is_some() {
        return None;
    }
    Some((vec![to], prompt(c, topic, task, now), key))
}

pub fn prompt(c: &Channel, topic: &str, task: &Task, now: i64) -> String {
    let id = &task.id;
    let mut text = format!(
        "{id}: you decide the next step of this one branch of the shared list \"{topic}\"\n"
    );
    for t in tree::path(c, task).into_iter().chain([task]) {
        let _ = writeln!(
            text,
            "{}: {}\nCheck: {}. Measure: {}",
            t.id,
            t.goal.text,
            t.goal.check.as_deref().unwrap_or("unspecified"),
            serde_json::json!(t.measure)
        );
    }
    let _ = writeln!(
        text,
        "Previous decision: {}",
        task.goal.note.as_deref().unwrap_or("none")
    );
    if let Some(until) = task.until.as_deref().filter(|_| super::deferred::look_at(task).is_some()) {
        let _ = writeln!(
            text,
            "{id} was put off until: {until}. Reason given: {}. Check whether this holds now. It holds: start it with goal_set until \"\", state open and assignee \"\". It does not: put it off again with a fresh reason in note (and due if you know when). Only the owner can know: ask the owner with question.",
            task.goal.note.as_deref().unwrap_or("none")
        );
    }
    if c.unchanged.get(&task_key(id)).copied().unwrap_or(0) >= 3 {
        text.push_str("Three decisions left the measure unchanged. Take a different approach, drop this direction or ask the owner within the limits below.\n");
    }
    let example = serde_json::json!({"topic":topic,"me":"<me>","id":"next-step","parent":id,"text":"Verify the reading","size":"S","check":"Record the observed value","gain":"owner"});
    let duties = format!(
        r#"
Do not write code or open PRs. You may call goal_set on this branch and its descendants. Replace <me> with your member name (for a planner, the active branch assignee from goal_list). Example: goal_set {example}
1. Read the measure anew and update it.
   If a check depends on who last changed a file, look in the relevant checkout. For the last committed change, run `git --literal-pathspecs log -1 --follow --format='%H %an %aI' -- "$file"` with the exact file path. Cite the commit and its recorded author. Use `git --no-optional-locks --literal-pathspecs status --porcelain -- "$file"` to spot local changes: attribute those only if a real edit event identifies the session; otherwise say the local editor is unknown. A search hit or file timestamp alone is not proof of an edit.
2. When turning a plan or spec into items, set planPoints on the parent with every source point, item (a descendant ID) or notDoneBecause (a concrete reason). Keep uncovered points in the list. Close the branch with proof only if its own check holds. Closed children alone prove nothing.
3. Otherwise file one to five items with parent, size, check and gain. Drop obsolete work. If items closed without progress, change approach.
4. Decide reversible matters yourself. Ask the owner only before deleting data, spending money, changing keys or messaging real customers. Use question in plain Russian on the item that needs it.
5. Or defer with due, or until a condition in words (until), and explain why. As lead, record your decision in the branch note. As planner answer outcome done with the decision in result, or not_done with the reason. The decision (the note, or the result) begins with one plain Russian sentence for the owner, no ids or code names; details may follow after a line break, in English."#
    );
    let mut rows = tree::below(c, task);
    if task.level.as_deref() == Some("goal") {
        rows.extend(
            c.tasks
                .values()
                .filter(|t| t.id != *id && t.goal.state.open() && tree::parent_of(c, t).is_none()),
        );
    }
    for t in rows {
        let status = match standing(c, t, now) {
            Standing::Closed
                if t.goal
                    .at
                    .as_deref()
                    .and_then(parse_due)
                    .zip(task.goal.at.as_deref().and_then(parse_due))
                    .is_some_and(|(at, prev)| at < prev) =>
            {
                continue
            }
            Standing::Closed => "Closed",
            _ if super::deferred::look_at(t).is_some() => "Put off",
            Standing::Later => "Put off",
            Standing::Waits | Standing::After => "Stuck",
            _ => "Open",
        };
        let until = t.until.as_deref().filter(|_| super::deferred::look_at(t).is_some()).map_or(String::new(), |until| format!(" until: {until}"));
        let _ = writeln!(
            text,
            "{status} {}: {} — {} {} after {:?} due {}{until}",
            t.id,
            t.goal.text,
            t.goal.note.as_deref().unwrap_or_default(),
            t.question.as_ref().map_or("", |q| &q.text),
            t.after,
            t.due.as_deref().unwrap_or_default()
        );
    }
    let limit = super::model::MAX_TEXT_BYTES.saturating_sub(duties.len());
    if text.len() > limit {
        text.truncate(text.floor_char_boundary(limit.saturating_sub(32)));
        text.push_str("… see goal_list for more.\n");
    }
    text + &duties
}
