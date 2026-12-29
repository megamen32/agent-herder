use super::*;

impl ScopedAuthority {
    /// The notification state of the caller's own create, for the answer a
    /// client reads while the task itself is still working.
    pub fn create_callback(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        id: &str,
    ) -> Option<Value> {
        let Caller::Principal(principal) = identity.caller() else {
            return None;
        };
        let (_gate, writer) = self.lock().ok()?;
        let raw: Option<String> = writer
            .connection()
            .query_row(
                "SELECT result_json FROM tasks WHERE task_id=?1 AND principal=?2",
                params![id, principal.id.0],
                |row| row.get(0),
            )
            .optional()
            .ok()?;
        let record: Record = serde_json::from_str(&raw?).ok()?;
        if record.kind != "fresh_create_prompt_v1" {
            return None;
        }
        let target = serde_json::to_string(&record.instance).ok()?;
        identity
            .authorize(
                grants,
                &PrivateResource::Resource(format!("instance:{target}")),
                Action::Write,
            )
            .ok()?;
        let value = record.session_ref.as_deref().and_then(|child| {
            crate::application::completion::callback_descriptor(
                writer.connection(),
                child,
                record.delivery_task.as_deref(),
            )
        });
        drop((_gate, writer));
        value.map(crate::application::completion::owner_checked)
    }
}
impl ScopedAuthority {
    /// The child session of the caller's own create, once it exists. Its
    /// first turn may still be running.
    pub fn create_session_ref(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        id: &str,
    ) -> Option<String> {
        let Caller::Principal(principal) = identity.caller() else {
            return None;
        };
        let writer = self.read_snapshot().ok()?;
        writer.connection().execute_batch("BEGIN DEFERRED").ok()?;
        let raw: Option<String> = writer
            .connection()
            .query_row(
                "SELECT result_json FROM tasks WHERE task_id=?1 AND principal=?2",
                params![id, principal.id.0],
                |row| row.get(0),
            )
            .optional()
            .ok()?;
        let record: Record = serde_json::from_str(&raw?).ok()?;
        if record.kind != "fresh_create_prompt_v1" {
            return None;
        }
        let target = serde_json::to_string(&record.instance).ok()?;
        identity
            .authorize(
                grants,
                &PrivateResource::Resource(format!("instance:{target}")),
                Action::Write,
            )
            .ok()?;
        record.session_ref.clone().or_else(|| {
            recover_root_session(
                writer.connection(),
                &principal.id,
                &record,
                &self.generation,
            )
            .ok()
            .flatten()
        })
    }
}
impl ScopedAuthority {
    /// Resolve a working or terminal UNKNOWN aggregate to its exact delivery.
    /// The task grant resolver still independently authorizes session read.
    pub(in crate::application::scoped_stop) fn create_child_for_reconciliation(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        id: &str,
    ) -> Result<Option<String>, GateError> {
        let Caller::Principal(principal) = identity.caller() else {
            return Err(GateError::Invalid);
        };
        let writer = self.read_snapshot()?;
        let row: Option<(String, String)> = writer.connection().query_row(
            "SELECT status,result_json FROM tasks WHERE task_id=?1 AND principal=?2 AND status IN ('working','completed')",
            params![id, principal.id.0], |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional().map_err(|_| GateError::Store)?;
        let Some((status, raw)) = row else {
            return Ok(None);
        };
        let record: Record = match serde_json::from_str(&raw) {
            Ok(value) => value,
            Err(_) => return Ok(None),
        };
        if record.kind != "fresh_create_prompt_v1"
            || status == "completed" && !prompt_unknown(&record)
        {
            return Ok(None);
        }
        let target = serde_json::to_string(&record.instance).map_err(|_| GateError::Store)?;
        identity
            .authorize(
                grants,
                &PrivateResource::Resource(format!("instance:{target}")),
                Action::Write,
            )
            .map_err(|_| GateError::Invalid)?;
        linked_delivery(
            writer.connection(),
            &principal.id,
            &record,
            &self.generation,
        )
    }
}
