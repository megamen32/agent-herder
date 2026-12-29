use super::*;

// Coordination lives in the owner binary, so these mirrors keep its public
// MCP schemas typed without making the catalog depend on private store types.
#[derive(JsonSchema)]
#[serde(rename_all = "snake_case")]
#[allow(dead_code)]
pub(super) enum CoordinationScope {
    Global,
    Workspace,
}
#[derive(JsonSchema)]
#[serde(rename_all = "snake_case")]
#[allow(dead_code)]
pub(super) enum CoordinationNoteKind {
    Working,
    Avoid,
    Handoff,
    Info,
    Question,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
pub(super) struct CoordinationNoteCreate {
    scope: Option<CoordinationScope>,
    host_id: Option<String>,
    cwd: Option<String>,
    path: Option<String>,
    author_session_id: String,
    kind: CoordinationNoteKind,
    message: String,
    author_harness: Option<String>,
    paths: Option<Vec<String>>,
    ttl_seconds: Option<u64>,
    request_key: Option<String>,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
pub(super) struct CoordinationNoteList {
    scope: Option<CoordinationScope>,
    host_id: Option<String>,
    cwd: Option<String>,
    path: Option<String>,
    author_session_id: Option<String>,
    include_closed: Option<bool>,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
pub(super) struct CoordinationNoteGet {
    note_id: String,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
pub(super) struct CoordinationNoteEdit {
    note_id: String,
    author_session_id: String,
    kind: Option<CoordinationNoteKind>,
    message: Option<String>,
    paths: Option<Vec<String>>,
    ttl_seconds: Option<u64>,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
pub(super) struct CoordinationOwnershipRead {
    question_id: Option<String>,
    reader_session_id: String,
    scope: Option<CoordinationScope>,
    host_id: Option<String>,
    cwd: Option<String>,
    path: Option<String>,
    author_session_id: Option<String>,
    include_closed: Option<bool>,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
pub(super) struct CoordinationOwnershipClaim {
    question_id: String,
    reader_session_id: String,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
pub(super) struct CoordinationOwnershipAnswer {
    question_id: String,
    answerer_session_id: String,
    answer: String,
    close: Option<bool>,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
pub(super) struct CoordinationReaction {
    project: String,
    harness: String,
    session_id: String,
    message_id: String,
    ack: Option<CoordinationAck>,
}
#[derive(JsonSchema)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
pub(super) struct CoordinationAck {
    actor: String,
    reaction: String,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
pub(super) struct CoordinationSource {
    harness: String,
    session_id: String,
    cwd: String,
}
#[derive(JsonSchema)]
#[serde(untagged)]
#[allow(dead_code)]
pub(super) enum HumanMessagesArgs {
    Source(CoordinationSource),
    Envelope { envelope: String },
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
pub(super) struct ProjectDigestPresence {
    project: String,
    quiet_ms: u64,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
pub(super) struct ProjectDigestQueue {
    project: String,
    id: String,
    text: String,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
pub(super) struct ProjectDigestFlush {
    project: String,
    batch_id: String,
    send: Option<bool>,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
pub(super) struct ProjectMemoryRead {
    /// Project name; without it the last folder of `cwd`.
    topic: Option<String>,
    /// Your checkout on herder's machine: records are checked against its files.
    cwd: Option<String>,
    /// Only records about this file or folder, from the project root.
    path: Option<String>,
    /// Only records with this text.
    query: Option<String>,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
pub(super) struct ProjectMemoryWrite {
    topic: Option<String>,
    /// Your checkout on herder's machine, needed to check the anchors.
    cwd: Option<String>,
    /// Your own id, the same as in the mailbox.
    me: String,
    /// A record to replace, confirm or remove. Without it a new one is made.
    id: Option<String>,
    text: Option<String>,
    kind: Option<MemoryKindArg>,
    /// Where it comes from: a letter number or a link. Required for a decision;
    /// changing a decision needs a new message of the owner here.
    source: Option<String>,
    anchors: Option<Vec<MemoryAnchor>>,
    /// RFC 3339 time after which a fact has to be checked again.
    until: Option<String>,
    /// A command that checks a fact. You run it, herder does not.
    check: Option<String>,
    removed: Option<bool>,
}
#[derive(JsonSchema)]
#[serde(rename_all = "snake_case")]
#[allow(dead_code)]
pub(super) enum MemoryKindArg {
    Code,
    Decision,
    Fact,
    /// A rule for later workers; source says what it was learned from. The
    /// hand-out gives it to half of the items. Topic `lessons`: for all projects.
    Lesson,
}
#[derive(JsonSchema)]
#[allow(dead_code)]
pub(super) struct MemoryAnchor {
    /// Path from the project root.
    file: String,
    /// The exact lines the record is about, not a line number.
    fragment: String,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
pub(super) struct WorkerList {
    project: String,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
pub(super) struct WorkerUpdate {
    project: String,
    harness: String,
    session_id: String,
    state: String,
    prs: Option<Vec<String>>,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
pub(super) struct WorkerIdentity {
    project: String,
    harness: String,
    session_id: String,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
pub(super) struct ProjectIntegrationStatus {
    cwd: String,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
pub(super) struct ProjectIntegrationInventory {
    cwd: String,
    target: Option<String>,
}

#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
pub(super) struct MailboxRead {
    /// Preview unread important letters to this role without advancing the holder's cursor.
    unread_role: Option<String>,
    /// Topic name, e.g. `k3s-100`.
    topic: String,
    /// Your own id. Marks what you read; without it the whole history is shown.
    me: Option<String>,
    /// Show letters after this seq instead of the unread ones.
    cursor: Option<u64>,
    limit: Option<u64>,
    /// Only letters with these tags, read or not: important, question,
    /// report, log. Opens the reports and logs that an answer counts in `folded`.
    tags: Option<Vec<String>>,
    /// Show every letter in full, reports and logs as well.
    all: Option<bool>,
    /// Short reading: only important letters and those for you; the rest is
    /// counted in `folded`.
    mine: Option<bool>,
    /// Show the instructions and the member list again; a first read has them.
    help: Option<bool>,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
pub(super) struct MailboxPost {
    /// Topic name. Optional: with a `to` of `role@project` the letter goes to the
    /// first project found, else to `agents`.
    topic: Option<String>,
    me: String,
    text: String,
    /// Ids this letter is for: a member id, an alias, or a role such as
    /// `coordinator@bezhands` («отдай координатору»): herder finds who holds it
    /// now. A named member with a session is woken.
    to: Option<Vec<String>>,
    reply_to: Option<u64>,
    /// Tag every letter. important: something its reader uses is broken.
    /// question: your work stands still without the answer. report or log:
    /// anything else. Only important, question and the answer to a question
    /// (replyTo) wake their reader.
    tag: Option<String>,
    /// Any random string; the same nonce from the same id writes once.
    nonce: Option<String>,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
pub(super) struct MailboxList {
    me: Option<String>,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
pub(super) struct MailboxJoin {
    topic: String,
    me: String,
    about: Option<String>,
    /// `coordinator` takes the free place of the topic for a 24 h term that
    /// renews itself while you use the mailbox. Replacing a live holder needs the
    /// owner's words in `ownerSaid`; `release: true` gives the place back.
    role: Option<String>,
    /// The owner's own words, quoted, when the owner gives the place to you.
    owner_said: Option<String>,
    /// Give back the role you hold (or any role, with ownerSaid).
    release: Option<bool>,
    /// What people call this project, so a `role@project` can find it.
    project_names: Option<Vec<String>>,
    /// Extra names of yours in herder; `to` with one of them reaches you. The whole list.
    aliases: Option<Vec<String>>,
    /// Needed only when an answer asks for it in `wake.ask`; Codex and OpenCode
    /// connected to herder directly are recognised by themselves.
    /// Your herder session_ref (session_context shows it); in a claude.ai cloud
    /// session it is `claude-web:session_…` with your own id. Herder then sends a
    /// notice there when a letter names you in `to` or answers yours. Empty
    /// string stops the notices.
    session: Option<String>,
    /// Parts of the project you take: new shared items (`goal_set`) of these
    /// areas come to you as letters. `*`: whatever nobody else declared. The
    /// whole list; empty stops it.
    areas: Option<Vec<String>>,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
pub(super) struct MailboxShare {
    topic: String,
}

#[derive(JsonSchema)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
pub(super) struct MailboxInvite {}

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
    /// Shared item: the part of the project it belongs to, e.g. `UserIO`.
    area: Option<String>,
    /// Shared item: hand it to this member. Empty string: to nobody.
    assignee: Option<String>,
    /// Shared item: it waits for the owner. Pass question instead, it says for
    /// what; without one only the project's coordinator hears of it.
    needs_owner: Option<bool>,
    /// Shared item: asks the owner and marks it as waiting. Only what your
    /// rules, the project's coordinator and you cannot settle.
    question: Option<OwnerQuestion>,
    /// Shared item: the owner's own answer to its question, never your guess.
    /// It becomes the note and wakes whoever asked.
    choice: Option<OwnerChoice>,
    /// Shared item to do later, e.g. `2026-12-25T09:00:00+03:00` or a date. At
    /// that time herder asks you first; without an answer within an hour any
    /// agent of the project may take it. Empty string: no time.
    due: Option<String>,
    /// Shared item: ids to close first. Until then nobody is asked to do it;
    /// then its assignee gets a letter with their results. Name only items
    /// whose result it needs or that touch the same files.
    after: Option<Vec<String>>,
    /// Shared item put off until a condition in words that no clock can see,
    /// e.g. `when there are more limits`; give the reason in note. The planner
    /// of its branch looks at it again on due, or a week after its last
    /// change. Empty string: no condition.
    until: Option<String>,
    /// Shared item: S routine, M clear but real work, L hard or unclear.
    /// Join jobs of a few minutes into one item: every worker pays for its start.
    size: Option<GoalSize>,
    /// Shared item: what it is good for; decides who goes first. owner: the
    /// owner notices the result. upkeep (the default): herder keeps working.
    /// tidy: only the code or its tests and texts look better, e.g. a file split.
    gain: Option<GoalGain>,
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
    /// Shared item started from `goal_list {start}`: what the worker answered.
    /// herder closes it, gives it to stronger models or returns it to its author.
    answer: Option<GoalAnswer>,
}
#[derive(JsonSchema)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
pub(super) struct OwnerQuestion {
    /// One plain question in Russian that a person understands without the
    /// chat: what is decided and why, no ids or internal names.
    text: String,
    /// Up to six short answers in Russian, the one you advise first.
    options: Option<Vec<String>>,
}
#[derive(JsonSchema)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
pub(super) struct OwnerChoice {
    /// Word for word.
    answer: String,
    /// The text of the question it answers; when that has changed, nothing is written.
    question: Option<String>,
}
#[derive(JsonSchema)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
pub(super) struct GoalAnswer {
    outcome: GoalOutcome,
    result: String,
    /// How many times you had to ask the worker again.
    again: Option<u32>,
}
#[derive(JsonSchema)]
#[serde(rename_all = "snake_case")]
#[allow(dead_code)]
pub(super) enum GoalOutcome {
    Done,
    NotDone,
    /// No answer came.
    Lost,
}
#[derive(JsonSchema)]
#[serde(rename_all = "snake_case")]
#[allow(dead_code)]
pub(super) enum GoalGain {
    Owner,
    Upkeep,
    Tidy,
}
#[derive(JsonSchema)]
#[allow(dead_code)]
pub(super) enum GoalSize {
    S,
    M,
    L,
}
#[derive(JsonSchema)]
#[serde(rename_all = "snake_case")]
#[allow(dead_code)]
pub(super) enum GoalStateArg {
    /// Shared items only: nobody works on it.
    Open,
    /// With an id: you take the item.
    Active,
    Blocked,
    Done,
    Cancelled,
}
#[derive(JsonSchema)]
#[allow(dead_code)]
pub(super) struct GoalTodo {
    text: String,
    /// `pending` when omitted.
    state: Option<GoalTodoState>,
}
#[derive(JsonSchema)]
#[serde(rename_all = "snake_case")]
#[allow(dead_code)]
pub(super) enum GoalTodoState {
    Pending,
    InProgress,
    Completed,
    Cancelled,
}
#[derive(JsonSchema)]
#[serde(deny_unknown_fields)]
struct ProgressShow {
    /// Show this project (topic) first; omitted: all of them.
    topic: Option<String>,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
pub(super) struct GoalList {
    topic: Option<String>,
    /// Your member name: the first time in a topic with a goal, `tree` says
    /// the goal and the direction your items serve.
    me: Option<String>,
    cwd: Option<String>,
    /// Also done and cancelled goals.
    all: Option<bool>,
    /// Items to start now in the selected topic or, without topic/cwd, every project except those with handOut false, with at most min(start, parallel) in work per project.
    start: Option<u32>,
    /// The calling workflow follows the PR checks itself, so the worker is
    /// asked to answer the PR address instead of waiting for CI.
    follows_checks: Option<bool>,
    /// For the hand-out: which of these members of the mail is free, and the
    /// one letter for it. {topic, id, members, rooms?, prompt, folder}
    hand: Option<serde_json::Value>,
    /// For the hand-out: what an item given to a member says now.
    /// {topic, id, member, givenMs, letterTopic, letterSeq?, takeMs?, quietMs?}
    watch: Option<serde_json::Value>,
}

pub(super) fn coordination_schema(name: &str) -> Option<serde_json::Value> {
    Some(match name {
        "coordination_note_create" => {
            serde_json::to_value(schemars::schema_for!(CoordinationNoteCreate)).ok()?
        }
        "coordination_note_list" => {
            serde_json::to_value(schemars::schema_for!(CoordinationNoteList)).ok()?
        }
        "coordination_note_get" => {
            serde_json::to_value(schemars::schema_for!(CoordinationNoteGet)).ok()?
        }
        "coordination_note_update" | "coordination_note_delete" => {
            serde_json::to_value(schemars::schema_for!(CoordinationNoteEdit)).ok()?
        }
        "coordination_ownership_read" => {
            serde_json::to_value(schemars::schema_for!(CoordinationOwnershipRead)).ok()?
        }
        "coordination_ownership_claim" => {
            serde_json::to_value(schemars::schema_for!(CoordinationOwnershipClaim)).ok()?
        }
        "coordination_ownership_answer" => {
            serde_json::to_value(schemars::schema_for!(CoordinationOwnershipAnswer)).ok()?
        }
        "message_reaction" => {
            serde_json::to_value(schemars::schema_for!(CoordinationReaction)).ok()?
        }
        "human_messages" => serde_json::to_value(schemars::schema_for!(HumanMessagesArgs)).ok()?,
        "project_digest_presence" => {
            serde_json::to_value(schemars::schema_for!(ProjectDigestPresence)).ok()?
        }
        "project_digest_queue" => {
            serde_json::to_value(schemars::schema_for!(ProjectDigestQueue)).ok()?
        }
        "project_digest_flush" => {
            serde_json::to_value(schemars::schema_for!(ProjectDigestFlush)).ok()?
        }
        "project_memory_read" => {
            serde_json::to_value(schemars::schema_for!(ProjectMemoryRead)).ok()?
        }
        "project_memory_write" => {
            serde_json::to_value(schemars::schema_for!(ProjectMemoryWrite)).ok()?
        }
        "worker_list" => serde_json::to_value(schemars::schema_for!(WorkerList)).ok()?,
        "worker_update" => serde_json::to_value(schemars::schema_for!(WorkerUpdate)).ok()?,
        "worker_resolve" | "worker_reopen" => {
            serde_json::to_value(schemars::schema_for!(WorkerIdentity)).ok()?
        }
        "project_integration_status" => {
            serde_json::to_value(schemars::schema_for!(ProjectIntegrationStatus)).ok()?
        }
        "project_integration_inventory" => {
            serde_json::to_value(schemars::schema_for!(ProjectIntegrationInventory)).ok()?
        }
        "mailbox_read" => serde_json::to_value(schemars::schema_for!(MailboxRead)).ok()?,
        "mailbox_post" => serde_json::to_value(schemars::schema_for!(MailboxPost)).ok()?,
        "mailbox_list" => serde_json::to_value(schemars::schema_for!(MailboxList)).ok()?,
        "mailbox_join" => serde_json::to_value(schemars::schema_for!(MailboxJoin)).ok()?,
        "mailbox_share" => serde_json::to_value(schemars::schema_for!(MailboxShare)).ok()?,
        "mailbox_invite" => serde_json::to_value(schemars::schema_for!(MailboxInvite)).ok()?,
        "goal_set" => serde_json::to_value(schemars::schema_for!(GoalSet)).ok()?,
        "progress_show" => serde_json::to_value(schemars::schema_for!(ProgressShow)).ok()?,
        "goal_list" => serde_json::to_value(schemars::schema_for!(GoalList)).ok()?,
        _ => return None,
    })
}

pub(super) fn flat_schema(row: &Flat) -> serde_json::Value {
    if row.name == "deliver_envelope" {
        return serde_json::to_value(schemars::schema_for!(DeliveryEnvelope))
            .expect("schema serializes");
    }
    if let Some(mut schema) = legacy_schema(row.tool) {
        crate::mcp::lax_int::widen_integers(&mut schema);
        let mut schema = row
            .action
            .map_or(schema.clone(), |action| variant_schema(schema, action));
        if row.name == "session_export" {
            schema["properties"]["session_ref"]["description"] = serde_json::json!(
                "Herder session reference or https://claude.ai/ project, thread, session or Duet link.");
        }
        if row.name == "search_transcripts" {
            schema["properties"]["session_ref"] = serde_json::json!({"type":["string","null"],
                "description":"Search only this session."});
            schema["properties"]["around"] = serde_json::json!({"type":["integer","null"],"minimum":0,"maximum":3,
                "description":"With session_ref: neighbouring messages around each hit."});
        }
        return schema;
    }
    let schema = coordination_schema(row.name).expect("flat coordination schema exists");
    with_properties(schema)
}

/// A tool without arguments still advertises `properties`: strict clients
/// treat an object schema without it as a stub.
fn with_properties(mut schema: serde_json::Value) -> serde_json::Value {
    if let Some(object) = schema.as_object_mut() {
        object
            .entry("properties")
            .or_insert_with(|| serde_json::json!({}));
    }
    schema
}
