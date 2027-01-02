//! Pure discovery and admission state. No automation is registered here.
#![allow(dead_code)]
pub(super) use session_edge::{answer_of, list_request, read_archive_session};
pub(super) use session_source::{last_activity_ms, row_time_ms};
mod baseline; mod broken_turn; mod text_runs; mod finish; pub(super) mod followup; mod first_turn; mod effect_receipt; mod pace; mod working_reads; mod bezbrowser; mod edge; mod off; mod roles; mod discovery; mod backoff; mod ask_queue; mod tick; mod executor; mod cron; mod chat_level; mod live; mod live_run; mod live_admit; pub(crate) mod settings; mod cron_state; mod production_edges; pub(super) mod ask_run; mod ask_delivery; mod unknown_ask; mod production_ask; mod production_callback; mod tick_loop; mod chat_run; mod stop_receipt; mod role_guard; mod read_deadline; pub(crate) mod failure_text; pub(crate) mod role_chats; mod visibility; mod work_tabs; mod browser_tick; mod leader_silent; mod new_chat; mod stale_active; pub(super) mod tick_edge; mod session_source; mod chat_route; mod session_pages; mod prompts; mod declared; mod facts; mod session_edge; mod session_tick;
#[cfg(test)]
mod session_e2e_tests;
#[cfg(test)]
mod ask_session_tests;
#[cfg(test)]
mod chat_delivery_e2e_tests;
#[cfg(test)]
mod chat_level_tests;
#[cfg(test)]
mod restart_e2e_tests;
mod restart_clock;
#[cfg(test)]
mod new_chat_e2e_tests;
#[cfg(test)]
mod outage_e2e_tests;
#[cfg(test)]
mod tool_call_tests;

use crate::adapters::chatgpt::{
    NormalizedMessage, Role,
    autopilot_commands::{Command, DetectionError, InitialContext, detect_commands, first_result, initial_context, task_body},
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

pub const MISSING_ANSWER: &str = "не вижу предыдущего ответа в хвосте переписки; отправьте в чат любое сообщение и дождитесь ответа";
const TRUNCATED: &str = "Предыдущая история переписки усечена";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Start {
    pub command_id: String,
    pub manual_key: String,
    pub hint: Option<String>,
    /// The goal the command named itself (`/goal <text>`).
    #[serde(default)]
    pub goal: Option<String>,
    pub preceding: Vec<NormalizedMessage>,
    pub previous_answer: Option<NormalizedMessage>,
    pub blocked_reason: Option<String>,
    /// New chats this task has already moved through, from the message herder opened this one with.
    #[serde(default)]
    pub moves: u32,
}

impl Start {
    /// The hint of the command, else the last user message before it.
    pub fn task(&self) -> Option<String> {
        let named = self.goal.as_deref().or(self.hint.as_deref());
        let hint = named.filter(|hint| !hint.trim().is_empty());
        let asked = || {
            let mut messages = self.preceding.iter().rev();
            let asked = messages.find(|m| m.role == crate::adapters::chatgpt::Role::User)?;
            Some(text_runs::task(&asked.text))
        };
        let task = hint.or_else(asked)?;
        if self.moves > 0
            && let Some(original) = new_chat::original_task(text_runs::task(task))
        {
            return Some(original);
        }
        Some(task.to_owned())
    }

    /// A queued start whose task opened the chat and whose first answer has not finished yet: it has
    /// neither an answer nor a block, and it is not claimed until one of them is known.
    pub fn is_awaiting(&self) -> bool {
        self.previous_answer.is_none() && self.blocked_reason.is_none()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Active {
    pub start: Start,
    pub off_requested: bool,
    pub run_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChatRecord {
    pub version: u64,
    pub profile: String,
    pub chat: String,
    pub cursor: Option<String>,
    #[serde(default)]
    pub ask: Option<text_runs::KeptAsk>,
    pub last_answer: Option<NormalizedMessage>,
    pub active: Option<Active>,
    pub queue: Vec<Start>,
    #[serde(default)]
    pub roles: Option<roles::Reservation>,
    #[serde(default)]
    pub runtime: tick::Runtime,
    /// The reason and the second of the last run stop, kept on the record so that the sweep can name
    /// it after the run's job is gone (the job cancel does not carry the reason).
    #[serde(default)]
    pub last_stop: Option<LastStop>,
    /// Session transport: the last activity time of the session that was read and settled.
    #[serde(default)]
    pub read_activity_ms: Option<u64>,
    /// The start whose failed first turn was reported, by its manual key (`first_turn`).
    #[serde(default)]
    pub failed_start: Option<String>,
    /// When the sweep first saved the chat. None on records written before the field existed.
    #[serde(default)]
    pub seen_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastStop {
    pub reason: String,
    pub at: u64,
    /// What the stopped run worked on: `active` is gone by now.
    #[serde(default)]
    pub task: Option<String>,
}

/// Pure: the stop a tick ended its run with, stamped at `at` seconds. None when no run was stopped.
pub fn last_stop_of(effects: &[tick::Effect], at: u64) -> Option<LastStop> {
    effects.iter().find_map(|effect| match effect {
        tick::Effect::StopRun { reason, .. } => Some(LastStop { reason: reason.clone(), at, task: None }),
        _ => None,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CasToken {
    pub revision: u64,
    pub existed: bool,
    pub lifetime: Option<u64>,
}

fn retry_matches(metadata: &serde_json::Value, args: &serde_json::Value, lifetime: Option<u64>) -> bool {
    let same_lifetime = match lifetime {
        None => metadata["definition_lifetime"].is_null(),
        Some(deleted) => metadata["definition_lifetime"].as_u64() == Some(deleted)
            || metadata["definition_revision"].as_u64().is_some_and(|revision| revision > deleted),
    };
    same_lifetime && metadata["args"] == *args && metadata["requested_cpu_limit_ms"].is_null()
}

pub fn cas_decision(expected: CasToken, current: CasToken) -> Option<u64> {
    (expected == current).then(|| current.revision.checked_add(1)).flatten()
}

impl ChatRecord {
    pub fn new(profile: &str, chat: &str) -> Self {
        Self {
            version: 0,
            profile: profile.into(),
            chat: chat.into(),
            cursor: None,
            ask: None,
            last_answer: None,
            active: None,
            queue: Vec::new(),
            roles: None,
            runtime: Default::default(),
            last_stop: None,
            read_activity_ms: None,
            failed_start: None,
            seen_ms: None,
        }
    }
}

pub fn manual_key(profile: &str, chat: &str, command: &str) -> String {
    // Admission caps keys at 200 bytes; a digest also avoids ambiguous tuples.
    let bytes = serde_json::to_vec(&(profile, chat, command)).expect("strings serialize");
    format!("autopilot:{}", super::digest(&bytes))
}

pub fn previous_answer(
    messages: &[NormalizedMessage],
    saved: Option<&NormalizedMessage>,
) -> Result<NormalizedMessage, &'static str> {
    messages
        .iter()
        .rev()
        .find(|m| {
            m.role == Role::Assistant
                && m.end_turn == Some(true)
                && m.completion_status.as_deref() == Some("finished_successfully")
        })
        .cloned()
        .or_else(|| saved.cloned())
        .ok_or(MISSING_ANSWER)
}

/// Pure: the answer a new start waits for, and its block. A task that opens the chat takes the first
/// finished answer after its command (None while it runs); any other start takes the last finished
/// answer before its command, as before.
fn start_answer(
    context: &InitialContext,
    saved: Option<&NormalizedMessage>,
) -> (Option<NormalizedMessage>, Option<String>) {
    if context.opens_chat {
        return (context.result.clone(), None);
    }
    match previous_answer(&context.preceding, saved) {
        Ok(answer) => (Some(answer), None),
        Err(reason) => (None, Some(reason.to_owned())),
    }
}

/// Pure: fills the answer of each awaiting start from the messages, the first finished answer after its
/// command. A command that has left the messages can no longer find its answer, so it is blocked.
fn fill_awaiting(queue: &mut [Start], messages: &[NormalizedMessage]) {
    for start in queue.iter_mut().filter(|start| start.is_awaiting()) {
        match messages.iter().position(|m| m.id == start.command_id) {
            Some(end) => start.previous_answer = first_result(&messages[end + 1..]),
            None => start.blocked_reason = Some(TRUNCATED.into()),
        }
    }
}

fn apply_messages(
    record: &ChatRecord,
    messages: &[NormalizedMessage],
    own_ids: &HashSet<String>,
) -> Result<ChatRecord, DetectionError> {
    let (cursor, commands, _) = detect_commands(
        messages,
        record.cursor.as_deref(),
        own_ids,
        record.last_answer.as_ref(),
    )?;
    let mut next = record.clone();
    for command in commands {
        match command.command {
            Command::Off => {
                if let Some(active) = &mut next.active {
                    active.off_requested = true;
                }
                next.queue.clear();
            }
            Command::Start(hint) => {
                let opening = messages.iter().find(|message| message.id == command.id).and_then(|message| task_body(&message.text));
                let context = initial_context(
                    messages,
                    &command.id,
                    hint.as_deref(),
                    own_ids,
                    record.last_answer.as_ref(),
                )?;
                let (previous_answer, blocked_reason) =
                    start_answer(&context, record.last_answer.as_ref());
                next.queue.push(Start {
                    manual_key: manual_key(&record.profile, &record.chat, &command.id),
                    command_id: command.id,
                    // The text of a command that opens the chat is the task in `preceding`: not said twice.
                    hint: hint.filter(|_| !context.opens_chat),
                    goal: None,
                    preceding: context.preceding,
                    previous_answer,
                    blocked_reason,
                    moves: new_chat::moves(opening),
                });
            }
            // The command is itself the task: its result is the first finished answer after it, wherever in
            // the chat it stands (`fill_awaiting`), and the messages before it are another task. A new goal
            // replaces the one the chat works on.
            Command::Goal(goal) => {
                if let Some(active) = &mut next.active {
                    active.off_requested = true;
                }
                next.queue = vec![Start {
                    manual_key: manual_key(&record.profile, &record.chat, &command.id),
                    command_id: command.id,
                    hint: None,
                    goal: Some(goal),
                    preceding: vec![],
                    previous_answer: None,
                    blocked_reason: None,
                    moves: 0,
                }];
            }
        }
    }
    fill_awaiting(&mut next.queue, messages);
    next.cursor = cursor;
    next.last_answer = previous_answer(messages, record.last_answer.as_ref()).ok();
    next.version += 1;
    Ok(next)
}

/// A reader must positively establish that no visible message was omitted.
pub fn apply_complete_messages(
    record: &ChatRecord,
    messages: &[NormalizedMessage],
    own_ids: &HashSet<String>,
    complete: bool,
) -> Result<ChatRecord, DetectionError> {
    if record.cursor.is_some() && !complete {
        return Err(DetectionError::BoundaryLost);
    }
    apply_messages(record, messages, own_ids)
}

pub fn apply_complete_snapshot(
    record: &ChatRecord,
    snapshot: &crate::adapters::chatgpt::passive::ConversationSnapshot,
    fresh: bool,
    own_ids: &HashSet<String>,
) -> Result<ChatRecord, DetectionError> {
    let complete = baseline::complete_read(snapshot, record.cursor.as_deref(), fresh, own_ids);
    let mut next = apply_complete_messages(record, &snapshot.messages, own_ids, complete)?;
    if snapshot.omitted == Some(true) && record.cursor.as_deref().is_some_and(|cursor| !cursor.is_empty()) {
        for start in next.queue.iter_mut().filter(|start| start.goal.is_none()).filter(|start| !record.queue.iter().any(|old| old.manual_key == start.manual_key)) {
            start.blocked_reason = Some("Предыдущая история переписки усечена".into());
        }
    }
    Ok(next)
}

pub fn claim_next(record: &ChatRecord) -> Option<ChatRecord> {
    if record.active.is_some() || record.queue.first().is_none_or(|start| start.blocked_reason.is_some()) {
        return None;
    }
    let mut next = record.clone();
    next.active = Some(Active {
        start: next.queue.remove(0),
        off_requested: false,
        run_id: None,
    });
    next.version += 1;
    Some(next)
}

/// Boundary for a future cron integration; implementations must compare revisions
/// atomically and reuse the exact saved start arguments on admission retries.
pub trait DiscoveryEdge {
    type Error;
    fn load(&self, profile: &str, chat: &str) -> Result<(ChatRecord, CasToken), Self::Error>;
    /// Refresh the clock from the workflow scheduler's recovery receipt.
    /// False leaves the chat alone while its interrupted handle awaits replay.
    fn prepare_tick(&self, _record: &mut ChatRecord, _now_ms: u64) -> Result<bool, Self::Error> {
        Ok(true)
    }
    fn compare_and_set(
        &self,
        record: &ChatRecord,
        expected_version: CasToken,
    ) -> Result<bool, Self::Error>;
    fn admit(&self, start: &Start) -> Result<String, Self::Error>;
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod sequential_read_tests;
#[cfg(test)]
mod read_cause_tests;
#[cfg(test)]
mod last_stop_tests;
#[cfg(test)]
mod e2e_chain_tests;
#[cfg(test)]
mod chatgpt_e2e_tests;
#[cfg(test)]
mod chatgpt_chain_tests;
pub(crate) use facts::{pull, pull_url};
pub(crate) use facts::read_pull_head;

pub use bezbrowser::{InstanceSource, publish_running_source};
#[cfg(unix)]
pub(super) use bezbrowser::sources_from_process;
