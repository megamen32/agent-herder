//! Cloud session delivery requires an owner-configured sender. The current
//! launcher has no authenticated cloud binding. This seam lets an installed
//! adapter confirm the exact remote session before acknowledging the callback.
use super::completion::{OutboxItem, ParentSink, ParentSinkError};
use serde_json::Value;

pub trait CloudSessionSender {
    fn send_message(
        &self,
        session: &str,
        message: &str,
        input_id: &str,
    ) -> Result<Value, ParentSinkError>;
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
}
