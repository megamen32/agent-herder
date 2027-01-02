use super::*;

#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
pub(super) struct GoalSet {
    /// Project name, e.g. `agent-herder`. In a git worktree pass the project's
    /// name, not the worktree folder.
    topic: Option<String>,
    /// Project folder; its last path component is the topic.
    cwd: Option<String>,
    /// Your own id, the same as in the mailbox.
    me: String,
    /// The goal. Required the first time.
    text: Option<String>,
    /// How anyone can check that it is reached.
    check: Option<String>,
    state: Option<GoalStateArg>,
    /// For blocked: the reason and what you already tried. For done: the proof.
    /// A new note wakes everyone who follows the item.
    note: Option<String>,
    /// The whole list, not only the changes.
    todos: Option<Vec<GoalTodo>>,
    /// Your herder session_ref, if you know it.
    session: Option<String>,
    /// Changes the shared item with this id instead of your own goal. A new id
    /// with `text` files a new item; without an id, `state: open` files one.
    id: Option<String>,
    /// Personal goal id returned by goal_set/goal_list (not a shared item id).
    /// Omit for a new goal; include it to update or close that exact goal.
    goal_id: Option<String>,
    /// Shared item: the part of the project it belongs to, e.g. `UserIO`.
    area: Option<String>,
    /// When filing a shared item, always supply a plain Russian title, one line, up to 80 characters, for the owner.
    title: Option<String>,
    /// Shared item: hand it to this member. Empty string: to nobody.
    assignee: Option<String>,
    /// The owner's word, in quotes, that lets a held assignee through.
    owner_said: Option<String>,
    /// Shared item: it waits for the owner. Pass question instead, it says for
    /// what; without one only the project's coordinator hears of it.
    needs_owner: Option<bool>,
    /// Shared item: asks the owner and marks it as waiting. Only what your
    /// rules, the project's coordinator and you cannot settle.
    question: Option<OwnerQuestion>,
    /// Shared item: the owner's own answer to its question, never your guess.
    /// It becomes the note and wakes whoever asked.
    choice: Option<OwnerChoice>,
    /// Branch of the plan: the owner's own word to it from the progress board,
    /// with `me: "owner"` only. The branch then needs a decision at once and its
    /// lead is told. Agents never pass it: an owner's answer to a question is choice.
    say: Option<String>,
    /// Shared item to do later, e.g. `2026-12-25T09:00:00+03:00` or a date. At
    /// that time herder asks you first; without an answer within an hour any
    /// agent of the project may take it. Empty string: no time.
    due: Option<String>,
    /// Reserved for the hand-out: `due` is its own look-again time and is
    /// discarded when the item is explicitly opened for work again without a due.
    due_for_hand_out: Option<bool>,
    /// Shared item: ids to close first. Until then nobody is asked to do it;
    /// then its assignee gets a letter with their results. Name only items
    /// whose result it needs or that touch the same files.
    after: Option<Vec<String>>,
    /// Shared item put off until a condition in words that no clock can see,
    /// e.g. `when there are more limits`; give the reason in note. The planner
    /// of its branch looks at it again on due; without due that is a week
    /// later. Empty string: no condition.
    until: Option<String>,
    /// An external workflow will clear its own condition. Do not default a date for this update.
    condition_only: Option<bool>,
    /// With `until`: only its external signal clears the condition; do not send it to the planner on a calendar.
    until_external: Option<bool>,
    /// Shared item: true when the owner puts it off. On due (default: a week
    /// later) herder asks the owner: do it now, put it off again or drop it.
    remind: Option<bool>,
    /// Shared item: S routine, M clear but real work, L hard or unclear.
    /// Join jobs of a few minutes into one item: every worker pays for its start.
    size: Option<GoalSize>,
    /// Shared item: what it is good for; decides who goes first. owner: the
    /// owner notices the result. upkeep (the default): herder keeps working.
    /// tidy: only the code or its tests and texts look better, e.g. a file split.
    gain: Option<GoalGain>,
    /// Shared item: true only when the owner says so, e.g. «это форсированная задача».
    /// It begins at once, past the time mark of the limits; all else waits. false ends it.
    urgent: Option<bool>,
    /// Shared item: id of the item it serves, in this topic; any depth. Empty string: none.
    parent: Option<String>,
    /// Shared item: goal (what the owner wants) or direction (a way there).
    /// Such an item, or one with items under it, is planned, never handed out.
    level: Option<GoalLevel>,
    /// Shared item: who answers for the branch for good, a member or a role.
    lead: Option<String>,
    measure: Option<GoalMeasure>,
    /// Shared item as an event: true, and you are woken with the news of it;
    /// false ends that. No item yet: pass a clear id, text (what will be true),
    /// and in assignee whoever is doing it; that one is told how to tell you.
    follow: Option<bool>,
    /// The worker's answer to a `goal_list {start}` item: herder closes, escalates or returns it.
    answer: Option<GoalAnswer>,
    /// With `answer`: the item revision answered.
    answer_revision: Option<String>,
}
