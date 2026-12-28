//! Codex Cloud job persistence and parent delivery (effects).

use super::super::ScopedAuthority;
use super::types::*;
use super::util::*;
use crate::{
    application::{
        claude_web_parent::ClaudeWebParent,
        completion::{Admission, CompletionCore, ParentSink},
    },
    domain::{address::SessionRef, completion::ChildCompletion},
};
use serde_json::json;

pub(super) fn save(authority: &ScopedAuthority, id: &str, revision: u64, job: &Job) -> bool {
    let raw = serde_json::to_string(job).expect("serializable job");
    matches!(
        authority.callback_store(|mut writer| {
            writer.compare_and_set_setting(SCOPE, id, revision, &raw, &now().to_string())
        }),
        Ok(Ok(true))
    )
}

pub(super) fn deliver(authority: &ScopedAuthority, id: &str, job: &Job) -> bool {
    let event = ChildCompletion {
        event_id: "terminal".into(),
        child: SessionRef(format!("codex-cloud:{id}")),
        parent: Some(SessionRef(format!(
            "claude-web:{}",
            job.sender.native_session_id
        ))),
        confirmed: true,
        parent_stopped: false,
    };
    let Ok(Some(lease)) = authority.callback_store(|writer| {
        let mut core = CompletionCore::new(writer, now);
        match core.accept_payload(&event, json!({"message":job.message})) {
            Ok(Admission::Accepted | Admission::Duplicate) => {
                if core.is_finished(&event).unwrap_or(false) {
                    return Some(None);
                }
                core.acquire_lease(&event, 600_000).ok().map(Some)
            }
            _ => None,
        }
    }) else {
        return false;
    };
    let Some(lease) = lease else {
        return true;
    };
    let sender = crate::application::browser_chat_parent::CloudCallbackSender::default();
    let sink = ClaudeWebParent {
        session_id: &job.sender.native_session_id,
        sender: &sender,
    };
    let result = sink.send(&lease.item);
    authority
        .settle_callback(|writer| {
            let mut core = CompletionCore::new(writer, now);
            match result {
                Ok(receipt) => core.complete(&event, lease, receipt).unwrap_or(false),
                Err(error) => {
                    let _ = core.release(&event, lease, &error);
                    false
                }
            }
        })
        .unwrap_or(false)
}
