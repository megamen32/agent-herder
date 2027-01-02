//! What a refused coordination call tells the caller: the code it had before,
//! and what exactly was wrong with the call, so that the next one succeeds.

use super::channel::Code;
use serde_json::{Value, json};

/// A refusal as the caller sees it.
#[derive(Debug)]
pub struct Refusal {
    pub code: Code,
    pub message: String,
}

impl Refusal {
    /// The answer of a refused call: nothing was changed, and `message` says why.
    pub fn json(&self) -> Value {
        json!({"code": self.code, "effect": "none", "message": self.message})
    }
}

impl From<Code> for Refusal {
    fn from(code: Code) -> Self {
        Self { code, message: explain(code).to_owned() }
    }
}

/// The arguments of a tool call, or what is wrong with them: serde names the
/// field by its path (`todos[2].text: invalid type: integer, expected a string`).
pub fn arguments<T: serde::de::DeserializeOwned>(args: Value) -> Result<T, Refusal> {
    serde_path_to_error::deserialize(args)
        .map_err(|error| Refusal { code: "invalid_arguments", message: error.to_string() })
}

/// What is wrong with a call that herder refused with `code`.
pub fn explain(code: &str) -> &'static str {
    match code {
        // The call itself.
        "invalid_arguments" => "The arguments do not fit this tool: check the field names, types and limits in its description.",
        "invalid_topic" => "topic is not a valid name: use 1 to 64 characters from a-z, 0-9, '-', '_' and '.', not starting with '.' (a project memory name may be up to 128).",
        "topic_or_cwd_required" => "This call needs a topic: give topic, or cwd so herder takes the topic from the folder name.",
        "invalid_member" => "A member id (me, to, assignee, parent, lead or after) is not valid: use 1 to 128 bytes without whitespace or control characters.",
        "unsupported" => "Herder does not serve this tool here.",
        "coordination_unavailable" => "Herder could not read or write its coordination store on this machine: try again when it is available.",
        "unauthorized" => "This connection is not a verified owner connection: herder answers these tools only to a verified principal.",
        "self_binding_required" => "This call needs a verified session: the connection must be bound to the session it names.",
        // Letters and members.
        "empty_text" => "text is empty: give the words of the letter, goal or record.",
        "text_too_long" => "text, check, note or source is longer than 16 KiB: shorten it or split it between several calls.",
        "invalid_nonce" => "nonce is longer than 128 bytes: give a shorter random string.",
        "idempotency_conflict" => "This nonce or request key was already used with different content: repeat it with the same content, or use a new one.",
        "reply_to_unknown" => "replyTo is not a letter number of this topic: use the seq of a letter from mailbox_read.",
        "about_too_long" => "about is longer than 1024 bytes: shorten it.",
        "invalid_session" => "session is longer than 256 bytes or has control characters: give the session id as the harness names it.",
        "invalid_areas" => "areas has more than 32 entries, or one that is empty, longer than 64 bytes or has control characters.",
        // Goals and shared items.
        "id_required" => "These fields belong to a shared item, not to your own goal: give id (goal_list shows the ids) or drop them.",
        "task_not_found" => "No item with this id in this topic: goal_list shows the ids; to file it as a new item, give text.",
        "goal_not_set" => "You have no goal in this topic yet and this call gives no text: give text to set one.",
        "proof_required_in_note" => "Closing an item as done needs the proof in note of the same call.",
        "live_delivery_proof_required" => "For an owner item report the observed check on the running revision. If no rollout is required, give No rollout: <reason> and Check passed on delivered path: <result>.",
        "too_many_todos" => "todos has more than 200 entries.",
        "invalid_todo" => "A todo is empty or longer than 2 KiB: give every todo a short text.",
        "invalid_title" => "title is empty, longer than 80 characters or has control characters.",
        "invalid_task_id" => "id is not a valid item id: use 1 to 128 bytes without whitespace or control characters.",
        "invalid_level" => "level must be \"goal\" or \"direction\".",
        "invalid_due" => "due is not a date herder reads: give an RFC 3339 moment (2026-12-31T09:00:00Z) or a day (2026-12-31).",
        "invalid_after" => "after has more than 32 ids or one that is not a valid id: give at most 32 item ids.",
        "invalid_until" => "until is not accepted: for an item it is a plain condition of up to 200 bytes, for a memory record an RFC 3339 time.",
        "invalid_measure" => "A part of measure (what, start, now, target) is longer than 256 bytes or has control characters: each part is a short reading.",
        "invalid_question" => "question needs a text of up to 2048 bytes and at most 6 options of up to 240 bytes each, none empty.",
        "invalid_say" => "say is empty or longer than 2048 bytes: give the owner's words.",
        "say_owner_only" => "say carries the owner's words, so only a call with me: \"owner\" may use it.",
        "say_branch_only" => "say goes to a branch of the plan only: this item has no level and no children.",
        // Notes and ownership questions.
        "note_not_found" => "No note with this id.",
        "not_note_author" => "Only the author of a note may edit or delete it.",
        "invalid_note_kind" => "A question stays a question: it cannot be edited or changed to another kind.",
        "invalid_text" => "text is empty or longer than 16 KiB.",
        "not_ownership_question" => "This note is not an ownership question: claim and answer only notes of kind question.",
        "question_already_claimed" => "Another session has claimed this question: it answers it.",
        // Project memory.
        "invalid_memory_id" => "id is not a valid record id: use 1 to 128 characters from a-z, 0-9, '-', '_' and '.', not starting with '.', and not memory or readme.",
        "too_many_anchors" => "anchors has more than 10 entries.",
        "invalid_fragment" => "An anchor's fragment is empty or longer than 4 KiB: give a short piece of the file's text.",
        "file_must_be_relative" => "An anchor's file must be a relative path inside the checkout, without '..'.",
        "decision_needs_new_source" => "This record is an owner's decision: changing it needs a source different from the one it was made with.",
        "code_needs_anchors" => "A record of kind code needs anchors: give file and fragment for each.",
        "decision_needs_source" => "A record of kind decision needs source: where the owner said it.",
        "lesson_needs_source" => "A record of kind lesson needs source: where it was learned.",
        "nothing_to_confirm" => "This call confirms anchors or an expiry, but gives neither anchors nor until.",
        "memory_not_found" => "No record with this id in this topic: project_memory_read shows the ids.",
        "memory_file_unparseable" => "The record file of this id cannot be read back: it is not in herder's format.",
        "lessons_need_lesson_kind" => "The shared lessons hold only records of kind lesson.",
        // The legacy store: notes, workers, reactions, digest, project integration.
        "caller_identity_mismatch" => "The session named in the arguments is not the session this connection is bound to.",
        "session_grant_required" => "The session named is not this connection's own verified session, so its human messages stay closed.",
        "citation_not_found" => "A cited human message is not in the store: cite an accepted message with its eventId.",
        "invalid_host" => "host has whitespace, a control character or a slash: give a host name.",
        "invalid_workspace" => "The workspace is wrong: scope workspace needs an absolute cwd, scope global takes no cwd or hostId, and every path must be absolute.",
        "invalid_ttl" => "ttlSeconds must be between 60 and 604800 (a week).",
        "invalid_quiet_window" => "quietMs is longer than 24 hours.",
        "invalid_worker_state" => "state must be one of working, blocked-on-human, review-ready, done, failed, stopped.",
        "invalid_worker_prs" => "prs has more than 16 links or one that is not an https URL.",
        "worker_not_found" => "No worker with this project, harness and sessionId is registered.",
        "notice_producer_not_connected" => "Flushing notices with send is not available here: no notice producer is connected.",
        "unsupported_action" => "action must be status or inventory.",
        "workspace_unavailable" => "cwd does not exist on this machine.",
        "workspace_grant_required" => "cwd is not a git checkout of the project root granted to this herder, or no project root is granted.",
        "git_unavailable" => "git could not answer for this checkout.",
        "worktree_inspection_failed" => "A worktree of this project could not be inspected: it is gone or git failed.",
        _ => "Herder refused this call; the code names the reason.",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(serde::Deserialize, Debug)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    // `reply_to` is required on purpose: serde accepts a missing `Option` field.
    struct Sample {
        topic: String,
        reply_to: u64,
    }

    #[test]
    fn wrong_arguments_name_the_field() {
        let missing = arguments::<Sample>(json!({"topic": "t"})).unwrap_err();
        assert_eq!(missing.code, "invalid_arguments");
        assert!(missing.message.contains("`replyTo`"), "{missing:?}");
        let mistyped = arguments::<Sample>(json!({"topic": 5})).unwrap_err();
        assert!(mistyped.message.starts_with("topic: "), "{mistyped:?}");
        let unknown = arguments::<Sample>(json!({"topic": "t", "txt": "x"})).unwrap_err();
        assert!(unknown.message.contains("`txt`"), "{unknown:?}");
    }

    #[test]
    fn a_refusal_keeps_its_code_and_says_what_is_wrong() {
        let value = Refusal::from("task_not_found").json();
        assert_eq!(value["code"], "task_not_found");
        assert_eq!(value["effect"], "none");
        assert!(value["message"].as_str().unwrap().contains("goal_list"), "{value}");
    }
}
