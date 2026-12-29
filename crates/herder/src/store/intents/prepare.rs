//! Atomic task and intent preparation.

use super::super::Writer;
use super::types::*;
use rusqlite::{OptionalExtension, Result, Transaction, TransactionBehavior, params};

impl Writer {
    /// Atomically record the task and prepared intent, or resolve an existing key.
    pub fn prepare_intent(&mut self, intent: &NewIntent<'_>) -> Result<PrepareResult> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let result = prepare_in_transaction(&tx, intent)?;
        if matches!(&result, PrepareResult::Created { .. }) {
            tx.commit()?;
        }
        Ok(result)
    }
}

/// Shared transactional decision. The authority caller owns commit and the
/// native gate. Existing/Conflict never modifies the transaction.
pub(in crate::store) fn prepare_in_transaction(
    tx: &Transaction<'_>,
    intent: &NewIntent<'_>,
) -> Result<PrepareResult> {
    let existing: Option<(String, String, String)> = tx.query_row(
        "SELECT intent_id, task_id, payload_hash FROM intents WHERE principal = ?1 AND target = ?2 AND request_key = ?3",
        params![intent.principal, intent.target, intent.request_key],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    ).optional()?;
    if let Some((intent_id, task_id, payload_hash)) = existing {
        return Ok(if payload_hash == intent.payload_hash {
            PrepareResult::Existing { intent_id, task_id }
        } else {
            PrepareResult::Conflict { intent_id, task_id }
        });
    }
    tx.execute(
        "INSERT INTO tasks(task_id, principal, status, created_at, updated_at) VALUES (?1, ?2, 'prepared', ?3, ?3)",
        params![intent.task_id, intent.principal, intent.now],
    )?;
    tx.execute(
        "INSERT INTO intents(intent_id, task_id, principal, target, request_key, payload_hash, state, created_at, updated_at, retain_until) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'prepared', ?7, ?7, ?8)",
        params![intent.intent_id, intent.task_id, intent.principal, intent.target, intent.request_key, intent.payload_hash, intent.now, intent.retain_until],
    )?;
    Ok(PrepareResult::Created {
        intent_id: intent.intent_id.into(),
        task_id: intent.task_id.into(),
    })
}
