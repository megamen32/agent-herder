use super::*;

#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
pub(super) struct GoalSet {
    /// Project name (not the worktree name).
    topic: Option<String>,
    /// Project folder; basename is the topic.
    cwd: Option<String>,
    /// Your mailbox id.
    me: String,
    /// The goal. Required the first time.
    text: Option<String>,
    /// How to verify the result.
    check: Option<String>,
    state: Option<GoalStateArg>,
    /// Blocked: reason and attempts. Done: proof. A change wakes followers.
    note: Option<String>,
    /// Full list, not a patch.
    todos: Option<Vec<GoalTodo>>,
    /// Your Herder session_ref.
    session: Option<String>,
    /// Shared item id. File with a new id and text, or state open without an id.
    id: Option<String>,
    /// Personal goal id to update or close; omit to create.
    goal_id: Option<String>,
    /// Project area, e.g. UserIO.
    area: Option<String>,
    /// Required when filing: one plain Russian line, at most 80 characters.
    title: Option<String>,
    /// Assign to this member; empty unassigns.
    assignee: Option<String>,
    /// The owner's word, in quotes, that lets a held assignee through.
    owner_said: Option<String>,
    /// Shared item: it waits for the owner. Pass question instead, it says for
    /// what; without one only the project's coordinator hears of it.
    needs_owner: Option<bool>,
    /// Ask and wait for owner only if rules, the coordinator and you cannot settle it.
    question: Option<OwnerQuestion>,
    /// Owner's own answer, not your guess; becomes the note and wakes the asker.
    choice: Option<OwnerChoice>,
    /// Owner's progress board instruction to a branch (me: owner only); alerts its lead.
    say: Option<String>,
    /// Timestamp or date; empty clears. Normally asks you first, then releases after an hour.
    due: Option<String>,
    /// Owner's exact quote or message link setting this due. Without it an owner wish's date over a day away is advisory.
    owner_due: Option<String>,
    /// Full source plan/spec on its parent: each point with a descendant id or reason. Close names gaps. [] clears.
    plan_points: Option<Vec<crate::application::coordination::channel::PlanPoint>>,
    /// Hand-out only: clear its recheck date when explicitly reopened without a due.
    due_for_hand_out: Option<bool>,
    /// Item ids that must close first; their results go to the assignee. Use only real dependencies.
    after: Option<Vec<String>>,
    /// Condition in words; explain in note. Planner revisits on due (default one week); empty clears.
    until: Option<String>,
    /// Owner deferral: ask on due (default one week) to do, defer or drop.
    remind: Option<bool>,
    /// S routine, M clear, L hard or unclear. Bundle minute-sized jobs.
    size: Option<GoalSize>,
    /// Priority: owner notices; upkeep keeps Herder working (default); tidy improves internals.
    gain: Option<GoalGain>,
    /// Only at owner's request: start past limit gates; false ends it.
    urgent: Option<bool>,
    /// Parent item id in this topic; empty clears.
    parent: Option<String>,
    /// Goal or direction. Branches are planned, never handed out.
    level: Option<GoalLevel>,
    /// Member or role accountable for the branch.
    lead: Option<String>,
    measure: Option<GoalMeasure>,
    /// Wake me on item news; false stops. To create, provide id, text and assignee.
    follow: Option<bool>,
    /// Worker's result from goal_list start; closes, escalates or returns the item.
    answer: Option<GoalAnswer>,
    /// With `answer`: the item revision answered.
    answer_revision: Option<String>,
}
