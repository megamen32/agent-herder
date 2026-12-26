//! Chat-run job: one dedicated workflow job per admitted start. Its body reads `args.start`
//! through the native `autopilot.run` call and stays alive while that start is still the active
//! run of its chat. The job does not observe or write the chat: the minute tick does that. The
//! job is the cancellable handle of the run, so `Stop` cancels it, and a finished job means the
//! run has left the chat. The decisions here are pure; `tick_edge::run_chat` reads the record.
use super::{ChatRecord, Start, production_edges::run_request_key};
use serde_json::{Value, json};

/// Name of the admitted run definition; its request key is `{CHAT_RUN}:manual:{digest(start key)}`.
pub const CHAT_RUN: &str = "autopilot-chat-run";
/// Guest body: rest until the tick that ends the run cancels this job (`StopRun`, kept until its receipt). It looks at the
/// chat once an hour, for a job that nobody cancelled. Every look stays in the journal of the job, and herder rewrites that
/// with the file of all jobs: at one look in 15 seconds six paused chats made most of its disk writes (live 26.12.2026).
pub const CHAT_RUN_SOURCE: &str = "export default async function main(args: unknown) {\n  for (;;) {\n    const state = await autopilotRun(args);\n    if (!state.active) return state;\n    await sleep(3600000);\n  }\n}\n";

/// Args of the admitted run: the chat identity and the claimed start itself.
pub fn args(profile: &str, chat: &str, start: &Start) -> Value {
    json!({"profile": profile, "chat": chat, "start": start})
}

/// The request key of the run admitted for `manual_key`; `Stop` finds the job by it.
pub fn request_key(manual_key: &str) -> String {
    run_request_key(CHAT_RUN, manual_key)
}

/// Pure: the answer of one poll. `active` only while the chat's active start is this run; a
/// missing record (no state yet) or another start means the run has left the chat.
pub fn poll(record: Option<&ChatRecord>, run_key: &str) -> Value {
    let active = record
        .and_then(|record| record.active.as_ref())
        .is_some_and(|active| active.start.manual_key == run_key);
    json!({"active": active})
}

/// Pure: the run key a poll reads from the job args, `None` when the args are malformed.
pub fn run_key_of(args: &Value) -> Option<&str> {
    args["start"]["manual_key"].as_str().filter(|key| !key.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflows::autopilot::{Active, Start};

    fn start(key: &str) -> Start {
        Start {
            command_id: format!("cmd-{key}"),
            manual_key: key.into(),
            hint: None,
            goal: None,
            preceding: vec![],
            previous_answer: None,
            blocked_reason: None,
            moves: 0,
        }
    }

    fn chat_with(active: Option<&str>) -> ChatRecord {
        let mut record = ChatRecord::new("maha", "chat-1");
        record.active = active.map(|key| Active { start: start(key), off_requested: false, run_id: None });
        record
    }

    #[test]
    fn autopilot_chat_run_poll_table() {
        let cases = [
            (None, "k1", false),
            (Some(chat_with(None)), "k1", false),
            (Some(chat_with(Some("k1"))), "k1", true),
            (Some(chat_with(Some("k2"))), "k1", false),
        ];
        for (record, run_key, expected) in cases {
            assert_eq!(poll(record.as_ref(), run_key), json!({"active": expected}), "{run_key}");
        }
    }

    #[test]
    fn autopilot_chat_run_args_carry_the_start_and_its_key() {
        let claimed = start("k1");
        let value = args("maha", "chat-1", &claimed);
        assert_eq!(run_key_of(&value), Some("k1"));
        assert_eq!(value["profile"], "maha");
        assert_eq!(value["chat"], "chat-1");
        assert_eq!(request_key("k1"), run_request_key(CHAT_RUN, "k1"));
        assert_eq!(run_key_of(&json!({"start": {"manual_key": ""}})), None);
        assert_eq!(run_key_of(&json!({})), None);
    }
}

#[cfg(test)]
mod compile_tests {
    use super::*;

    #[test]
    fn autopilot_chat_run_source_compiles_as_a_workflow() {
        let compiled = crate::workflows::compile_workflow(CHAT_RUN_SOURCE);
        assert!(compiled.is_ok(), "{:?}", compiled.err().map(|error| error.to_string()));
    }
}
