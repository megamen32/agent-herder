//! Event admission and dispatch claims with durable idempotency.

use super::super::Writer;
use super::types::*;
use rusqlite::{OptionalExtension, Result, TransactionBehavior, params};

impl Writer {
    /// Persist a one-shot event admission in the existing fenced settings store.
    /// A duplicate with identical content is observational only; changed content
    /// under the same event key conflicts. Callers must not execute the effect
    /// again after AlreadyAdmitted, including after a crash or UNKNOWN outcome.
    pub fn admit_event_once(
        &mut self,
        scope: &str,
        event_key: &str,
        payload_hash: &str,
        now: &str,
    ) -> Result<EventAdmission> {
        if [scope, event_key, payload_hash, now]
            .iter()
            .any(|value| value.is_empty() || value.len() > 4096)
        {
            return Ok(EventAdmission::Conflict);
        }
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing: Option<String> = tx
            .query_row(
                "SELECT value_json FROM settings WHERE scope=?1 AND setting_key=?2",
                params![scope, format!("event:{event_key}")],
                |row| row.get(0),
            )
            .optional()?;
        let result = match existing {
            Some(value) if value == payload_hash => EventAdmission::AlreadyAdmitted,
            Some(_) => EventAdmission::Conflict,
            None => {
                tx.execute(
                    "INSERT INTO settings(scope,setting_key,value_json,revision,updated_at) VALUES (?1,?2,?3,1,?4)",
                    params![scope, format!("event:{event_key}"), payload_hash, now],
                )?;
                EventAdmission::Admitted
            }
        };
        tx.commit()?;
        Ok(result)
    }

    /// Claim the sole right to dispatch a prepared intent. False includes missing
    /// or already claimed intents; in particular, unknown outcomes are never retried.
    pub fn claim_dispatch(&self, intent_id: &str, now: &str) -> Result<bool> {
        Ok(self.connection.execute(
            "UPDATE intents SET state = 'dispatching', updated_at = ?2 WHERE intent_id = ?1 AND state = 'prepared'",
            params![intent_id, now],
        )? == 1)
    }
}
