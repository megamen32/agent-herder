//! Claude Code 2.1.202 has no `--cloud` flag. This sink is unusable until
//! a supported API can deliver into an existing Claude Web session.
//! Claude Web consumers can pull results using `session_await` long polling.
//!
//! Cloud session delivery requires an owner-configured sender. The current
//! launcher has no authenticated cloud binding. This seam lets an installed
//! adapter confirm the exact remote session before acknowledging the callback.
use super::completion::{OutboxItem, ParentSink, ParentSinkError};
use serde_json::Value;
use std::process::Command;

pub trait CloudSessionSender {
    fn send_message(
        &self,
        session: &str,
        message: &str,
        input_id: &str,
    ) -> Result<Value, ParentSinkError>;
}

/// Sends a follow-up through the locally authenticated Claude Code client.
/// The CLI owns credentials and endpoint selection, so they never enter the
/// Herder process or its logs.
pub struct ClaudeCliCloudSessionSender {
    pub executable: String,
}

impl CloudSessionSender for ClaudeCliCloudSessionSender {
    fn send_message(
        &self,
        session: &str,
        message: &str,
        _input_id: &str,
    ) -> Result<Value, ParentSinkError> {
        let output = Command::new(&self.executable)
            .args(["-p", "--cloud", session, "--output-format", "json", message])
            .output()
            .map_err(|_| ParentSinkError::unknown("cloud_sender_unreachable"))?;
        if !output.status.success() {
            return Err(ParentSinkError::unknown("cloud_send_failed"));
        }
        serde_json::from_slice(&output.stdout)
            .map_err(|_| ParentSinkError::unknown("cloud_send_invalid_receipt"))
    }
}

pub struct ClaudeWebParent<'a, S> {
    pub session_id: &'a str,
    pub sender: &'a S,
}

impl<S: CloudSessionSender> ParentSink for ClaudeWebParent<'_, S> {
    fn send(&self, item: &OutboxItem) -> Result<Option<Value>, ParentSinkError> {
        let valid = self
            .session_id
            .strip_prefix("session_")
            .or_else(|| self.session_id.strip_prefix("cse_"))
            .is_some_and(|suffix| {
                !suffix.is_empty()
                    && suffix.len() < 128
                    && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
            });
        if !valid {
            return Err(ParentSinkError::unknown("invalid_cloud_session"));
        }
        let message = item.payload["message"]
            .as_str()
            .ok_or(ParentSinkError::unknown("invalid_callback"))?;
        let receipt = self
            .sender
            .send_message(self.session_id, message, &item.request_key)?;
        if receipt["ok"] == true && receipt["session_id"] == self.session_id {
            Ok(Some(receipt))
        } else {
            Err(ParentSinkError::unknown("cloud_send_unconfirmed"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::address::SessionRef;
    use serde_json::json;

    struct FakeSender;
    impl CloudSessionSender for FakeSender {
        fn send_message(
            &self,
            id: &str,
            message: &str,
            key: &str,
        ) -> Result<Value, ParentSinkError> {
            assert_eq!((id, message, key), ("session_01fake", "done", "stable"));
            Ok(json!({"ok":true,"session_id":id}))
        }
    }

    #[test]
    fn cloud_adapter_verifies_session_and_uses_stable_delivery_key() {
        let item = OutboxItem {
            parent: SessionRef("parent".into()),
            child: SessionRef("child".into()),
            event_id: "turn".into(),
            request_key: "stable".into(),
            payload: json!({"message":"done"}),
        };
        let send = |id| {
            ClaudeWebParent {
                session_id: id,
                sender: &FakeSender,
            }
            .send(&item)
        };
        assert_eq!(send("session_01fake").unwrap().unwrap()["ok"], true);
        assert_eq!(
            send("cmsg_01fake").unwrap_err().code,
            "invalid_cloud_session"
        );
    }

    #[test]
    fn cli_sender_keeps_the_cloud_command_receipt_as_json() {
        let script = std::env::temp_dir().join(format!(
            "herder-claude-sender-{}",
            std::process::id()
        ));
        std::fs::write(&script, "#!/bin/sh\nprintf '%s' '{\"ok\":true,\"session_id\":\"session_test\"}'\n")
            .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let receipt = ClaudeCliCloudSessionSender {
            executable: script.to_string_lossy().into_owned(),
        }
        .send_message("session_test", "done", "stable")
        .unwrap();
        assert_eq!(receipt["session_id"], "session_test");
        std::fs::remove_file(script).unwrap();
    }
}
