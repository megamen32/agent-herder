use super::*;

/// A canonical wait protects only the dependency it names and the session
/// that would be woken. Missing or unreadable state is not a closed wait.
pub(crate) fn callback_has_open_wait(
    connection: &rusqlite::Connection,
    parent: &str,
    child: &str,
    parent_peer: &Value,
) -> Result<bool> {
    let mut statement = connection
        .prepare(
            "SELECT s.value_json FROM settings r
         LEFT JOIN settings s ON s.scope=r.scope
          AND s.setting_key='state:' || substr(r.setting_key,6)
         WHERE r.scope GLOB 'automation:canonical-wait:*' AND r.setting_key GLOB 'rule:*'
           AND (json_extract(r.value_json,'$.session_ref')=?1
                OR (json_extract(r.value_json,'$.target.owner.native_session_id')=?3
                    AND json_extract(r.value_json,'$.target.owner.node_ref')=?4))
           AND EXISTS(SELECT 1 FROM json_each(r.value_json,'$.dependencies') d
                      WHERE json_extract(d.value,'$.session_ref')=?2)",
        )
        .map_err(|_| "store_unavailable")?;
    let mut rows = statement
        .query(rusqlite::params![
            parent,
            child,
            parent_peer["nativeSessionId"].as_str(),
            parent_peer["hostId"].as_str()
        ])
        .map_err(|_| "store_unavailable")?;
    while let Some(row) = rows.next().map_err(|_| "store_unavailable")? {
        let raw: Option<String> = row.get(0).map_err(|_| "store_unavailable")?;
        if state_may_be_open(raw.as_deref()) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn state_may_be_open(raw: Option<&str>) -> bool {
    raw.and_then(|raw| serde_json::from_str::<WaitState>(raw).ok())
        .is_none_or(|state| !state.settled())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_durably_settled_wait_stops_protecting_the_completion() {
        let mut state = json!({
            "phase":"armed","wake_cancelled":false,"cancel_generation":0,"completed_dependencies":{}
        });
        assert!(state_may_be_open(Some(&state.to_string())));
        state["phase"] = json!("confirmed");
        assert!(!state_may_be_open(Some(&state.to_string())));
        assert!(state_may_be_open(None));
        assert!(state_may_be_open(Some("corrupt")));
    }
}
