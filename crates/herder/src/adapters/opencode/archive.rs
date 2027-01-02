//! Archive and restore one OpenCode session through its own API.
use super::{connection::OpenCodeConnection, create::valid_native_session_id};
use crate::domain::address::SessionAddress;
use reqwest::Method;
use serde_json::{Value, json};

fn needs_restore(archived_at: Option<f64>) -> bool {
    archived_at.is_some()
}

pub async fn restore_before_message(connection: &OpenCodeConnection, target: &SessionAddress) {
    let reader = super::read::OpenCodeSessionReader::new(connection.clone());
    match reader.get_session(target, "herder-before-message").await {
        Ok(session) if needs_restore(session.time.archived) => {
            if set_archived(connection, target, false).await.is_err() {
                eprintln!("OpenCode session restore failed; delivering message anyway");
            }
        }
        Ok(_) => {}
        Err(_) => eprintln!("OpenCode archive state unavailable; delivering message anyway"),
    }
}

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
    let background_jobs = if archived {
        Some(super::background_jobs::quiet_stop(connection, target).await)
    } else {
        None
    };
    let response = connection
        .request("herder-session-archive", Method::PATCH, &format!("/api/session/{id}"))
        .map_err(|_| ())?
        .json(&json!({"archived": archived}))
        .send()
        .await
        .map_err(|_| ())?;
    let mut result = receipt(id, response.status().is_success())?;
    if let Some(background_jobs) = background_jobs {
        result["background_jobs"] = json!(background_jobs);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_archive_timestamp_requires_a_write() {
        for (at, expected) in [(None, false), (Some(0.0), true), (Some(1020.0), true)] {
            assert_eq!(needs_restore(at), expected);
        }
    }

    #[test]
    fn only_a_success_reply_confirms() {
        assert_eq!(receipt("ses_1", true), Ok(json!({"ok": true, "sessionId": "ses_1"})));
        assert_eq!(receipt("ses_1", false), Err(()));
    }
}
