//! Archive and restore one OpenCode session through its own API.
use super::{connection::OpenCodeConnection, create::valid_native_session_id};
use crate::domain::address::SessionAddress;
use reqwest::Method;
use serde_json::{Value, json};

/// Only a success reply confirms the change. OpenCode answers 204 also when the
/// session is in the wanted state already.
fn receipt(native_session_id: &str, success: bool) -> Result<Value, ()> {
    success
        .then(|| json!({"ok": true, "sessionId": native_session_id}))
        .ok_or(())
}

pub async fn set_archived(
    connection: &OpenCodeConnection,
    target: &SessionAddress,
    archived: bool,
) -> Result<Value, ()> {
    let id = &target.native_session_id;
    if target.instance != *connection.instance() || !valid_native_session_id(id) {
        return Err(());
    }
    let response = connection
        .request("herder-session-archive", Method::PATCH, &format!("/api/session/{id}"))
        .map_err(|_| ())?
        .json(&json!({"archived": archived}))
        .send()
        .await
        .map_err(|_| ())?;
    receipt(id, response.status().is_success())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_success_reply_confirms() {
        assert_eq!(receipt("ses_1", true), Ok(json!({"ok": true, "sessionId": "ses_1"})));
        assert_eq!(receipt("ses_1", false), Err(()));
    }
}
