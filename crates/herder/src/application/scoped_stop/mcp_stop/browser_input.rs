use crate::{
    application::{
        reconcile::{ReceiptBinding, StoredReceipt, load_native_receipt},
        scoped_stop::{GateError, InterruptAttempt, InterruptDisposition, create_prompt},
    },
    auth::identity::PrincipalId,
    domain::address::SessionAddress,
};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::json;

/// An instance-bound browser port. The receipt codec belongs to the adapter.
pub trait BrowserInputInterrupt: Send + Sync {
    fn watchdog_supported(&self) -> bool {
        false
    }
    fn watchdog_observe(&self, _address: &SessionAddress) -> Option<serde_json::Value> {
        None
    }
    /// The pending GenUI handoff of the last assistant turn, read from a tab
    /// that already shows the chat: `{id, status, handoff}`.
    fn handoff_observe(&self, _address: &SessionAddress) -> Option<serde_json::Value> {
        None
    }
    /// Click one exact pending handoff button: `{id, key, clicked, confirmed}`.
    fn handoff_click(&self, _address: &SessionAddress, _key: &str) -> Option<serde_json::Value> {
        None
    }
    fn handoff_click_supported(&self) -> bool {
        false
    }
    fn input_message_id(&self, stored_native_id: &str) -> Option<String>;
    fn interrupt_input(&self, address: &SessionAddress, input_message_id: &str)
    -> InterruptAttempt;
}

pub(super) enum BrowserStop {
    Recorded(InterruptDisposition),
    Reserved { intent: String, input: String },
    Automatic { key: String, input: String },
}

/// Called inside the hold transaction under the pinned handoff gate.
pub(super) fn reserve(
    tx: &Transaction<'_>,
    control: &dyn BrowserInputInterrupt,
    session: &str,
    address: &SessionAddress,
    generation: &str,
    principal: &str,
    stop_key: &str,
    now: &str,
    expected_delivery_key: Option<&str>,
    manual: bool,
) -> Result<BrowserStop, GateError> {
    use BrowserStop::Recorded;
    use InterruptDisposition::*;

    let latest = latest_input(tx, session)?;
    // A workflow's automatic cleanup must not select a different input
    // even if the same session is now running another delivery.
    if let Some(expected) = expected_delivery_key
        && latest
            .as_ref()
            .is_some_and(|(_, key, _, _)| key != expected)
    {
        return Ok(Recorded(InterruptUnknown));
    }
    // Pin the stop key even if the first call only established a hold. A
    // delayed retry after release must not target a newly arrived input.
    let key_scope = json!(["browser-input-stop", principal, session]).to_string();
    let bound_intent = json!(latest.as_ref().map(|(intent, _, _, _)| intent)).to_string();
    tx.execute(
        "INSERT INTO settings(scope,setting_key,value_json,revision,updated_at) VALUES(?1,?2,?3,1,?4)
         ON CONFLICT(scope,setting_key) DO NOTHING",
        params![key_scope, stop_key, bound_intent, now],
    ).map_err(|_| GateError::Store)?;
    let (same, originally_empty): (bool, bool) = tx
        .query_row(
            "SELECT value_json=?3,value_json='null' FROM settings WHERE scope=?1 AND setting_key=?2",
            params![key_scope, stop_key, bound_intent],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(|_| GateError::Store)?;
    if !same {
        // An old stop may have reached the browser, even though this retry
        // cannot address the new input. Preserve that uncertainty.
        return Ok(Recorded(if originally_empty {
            InterruptNotSent
        } else {
            InterruptUnknown
        }));
    }
    let Some((intent, delivery_key, sender, scope)) = latest else {
        return Ok(Recorded(HeldBeforeHandoff));
    };
    if sender != principal || scope.as_deref().is_some_and(|scope| scope != generation) {
        return Ok(Recorded(InterruptUnknown));
    }
    // The public create key also identifies its separately admitted first prompt.
    let (prompt_key, _, _) = create_prompt::delivery_identifiers(
        &PrincipalId(principal.to_owned()),
        &address.instance,
        stop_key,
    )?;
    let stale: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM intents WHERE target=?1 AND principal=?2
                       AND request_key IN (?3,?4) AND intent_id<>?5)",
            params![session, principal, stop_key, prompt_key, intent],
            |row| row.get(0),
        )
        .map_err(|_| GateError::Store)?;
    if stale {
        return Ok(Recorded(InterruptNotSent));
    }
    let binding = ReceiptBinding {
        intent_id: &intent,
        principal,
        target_ref: session,
        request_key: &delivery_key,
        address,
    };
    let StoredReceipt::Found(receipt) =
        load_native_receipt(tx, &binding).map_err(|_| GateError::Store)?
    else {
        return Ok(Recorded(InterruptUnknown));
    };
    let Some(input) = control.input_message_id(&receipt.native_id) else {
        return Ok(Recorded(InterruptUnknown));
    };
    // Use the provider's input ID in the existing unique interrupt fence. Old
    // plain-message receipts and current typed receipts name the same effect.
    let previous: Option<(String, String, String)> = tx
        .query_row(
            "SELECT session_ref,native_turn_id,state FROM humanstop_interrupts
         WHERE intent_id=?1 OR (session_ref=?2 AND native_turn_id=?3)",
            params![intent, session, input],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(|_| GateError::Store)?;
    if let Some((previous_session, previous_input, state)) = previous {
        if !manual {
            return Ok(Recorded(InterruptUnknown));
        }
        return Ok(Recorded(match state.as_str() {
            "acknowledged" if previous_session == session && previous_input == input => {
                InterruptAcknowledged
            }
            "not_sent" if previous_session == session && previous_input == input => {
                InterruptNotSent
            }
            _ => InterruptUnknown,
        }));
    }
    // Manual evidence is immutable. Automatic attempts must leave a proven
    // no-effect input available to the human, but never replay an unknown ACK.
    let prior: Option<(String, String)> = tx
        .query_row(
            "SELECT setting_key,json_extract(value_json,'$.state') FROM settings
         WHERE scope='stall:interrupt' AND (json_extract(value_json,'$.intent')=?1 OR
         (json_extract(value_json,'$.session')=?2 AND json_extract(value_json,'$.input')=?3))
         ORDER BY revision ASC,rowid DESC LIMIT 1",
            params![intent, session, input],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|_| GateError::Store)?;
    if let Some((key, state)) = prior
        && let Some(result) = prior_interrupt(&state, manual, key == stop_key)
    {
        return Ok(Recorded(result));
    }
    if !manual {
        let record = json!({"intent":intent,"session":session,"input":input,"state":"dispatching"});
        tx.execute("INSERT INTO settings(scope,setting_key,value_json,revision,updated_at) VALUES('stall:interrupt',?1,?2,1,?3)",params![stop_key,record.to_string(),now]).map_err(|_|GateError::Store)?;
        return Ok(BrowserStop::Automatic {
            key: stop_key.into(),
            input,
        });
    }
    tx.execute(
        "INSERT INTO humanstop_interrupts(intent_id,session_ref,native_turn_id,state,updated_at)
         VALUES(?1,?2,?3,'dispatching',?4)",
        params![intent, session, input, now],
    )
    .map_err(|_| GateError::Store)?;
    Ok(BrowserStop::Reserved { intent, input })
}

fn prior_interrupt(state: &str, manual: bool, same_key: bool) -> Option<InterruptDisposition> {
    use InterruptDisposition::*;
    match state {
        "acknowledged" if manual || same_key => Some(InterruptAcknowledged),
        "not_sent" if manual || !same_key => None,
        "not_sent" => Some(InterruptNotSent),
        _ => Some(InterruptUnknown),
    }
}

#[test]
fn watchdog_prior_interrupt_table() {
    use InterruptDisposition::*;
    for (state, manual, same, expected) in [
        ("acknowledged", true, false, Some(InterruptAcknowledged)),
        ("acknowledged", false, true, Some(InterruptAcknowledged)),
        ("acknowledged", false, false, Some(InterruptUnknown)),
        ("not_sent", true, false, None),
        ("not_sent", false, true, Some(InterruptNotSent)),
        ("not_sent", false, false, None),
        ("unknown", true, false, Some(InterruptUnknown)),
        ("unknown", false, true, Some(InterruptUnknown)),
        ("dispatching", true, true, Some(InterruptUnknown)),
        ("dispatching", false, false, Some(InterruptUnknown)),
    ] {
        assert_eq!(prior_interrupt(state, manual, same), expected);
    }
}

impl BrowserStop {
    pub(super) fn finish(
        self,
        db: &Connection,
        control: &dyn BrowserInputInterrupt,
        address: &SessionAddress,
        now: &str,
    ) -> Result<InterruptDisposition, GateError> {
        let (intent, input, automatic) = match self {
            Self::Recorded(disposition) => return Ok(disposition),
            Self::Reserved { intent, input } => (intent, input, false),
            Self::Automatic { key, input } => (key, input, true),
        };
        let (state, disposition) = match control.interrupt_input(address, &input) {
            InterruptAttempt::Interrupted => {
                ("acknowledged", InterruptDisposition::InterruptAcknowledged)
            }
            InterruptAttempt::DefinitelyNotSent => {
                ("not_sent", InterruptDisposition::InterruptNotSent)
            }
            InterruptAttempt::OutcomeUnknown => ("unknown", InterruptDisposition::InterruptUnknown),
        };
        let updated = db.execute(if automatic {
            "UPDATE settings SET value_json=json_set(value_json,'$.state',?2),revision=revision+1,updated_at=?3
             WHERE scope='stall:interrupt' AND setting_key=?1 AND json_extract(value_json,'$.state')='dispatching'"
        } else {"UPDATE humanstop_interrupts SET state=?2,updated_at=?3 WHERE intent_id=?1 AND state='dispatching'"},
            params![intent, state, now],
        ).map_err(|_| GateError::Store)?;
        if updated != 1 {
            return Err(GateError::Store);
        }
        Ok(disposition)
    }
}

pub(crate) type Input = (String, String, String, Option<String>);
pub(crate) fn latest_input(tx: &Connection, session: &str) -> Result<Option<Input>, GateError> {
    // Dispatch claims for a session are serialized. Reconciliation can update an
    // older intent long after a later handoff. Only receipt-only legacy deliveries
    // need intent insertion order as a fallback. A newer possible handoff with no
    // usable receipt (including another principal's input) blocks older receipts.
    // The input may be another principal's, and the key of `intents` starts with
    // the principal: name each one (they are few) to seek instead of a full scan.
    tx.query_row(
        "WITH RECURSIVE principals(id) AS (
            SELECT min(principal) FROM intents
            UNION ALL
            SELECT (SELECT min(principal) FROM intents WHERE principal>id) FROM principals WHERE id IS NOT NULL
         ), candidates AS (
            SELECT i.intent_id,i.request_key,i.principal,i.rowid AS intent_order,
                   d.scope_generation,d.rowid AS dispatch_order
            FROM principals CROSS JOIN intents i ON i.principal=principals.id
            LEFT JOIN humanstop_dispatches d ON d.intent_id=i.intent_id
            WHERE i.target=?1 AND i.state IN ('dispatching','admitted','confirmed','unknown')
              AND (d.phase IN ('handing_off','finished')
                   OR (d.intent_id IS NULL AND i.payload_hash LIKE 'sha256-dispatch-v1:%'))
         )
         SELECT intent_id,request_key,principal,scope_generation FROM candidates
         WHERE dispatch_order IS NULL OR dispatch_order=(SELECT max(dispatch_order) FROM candidates)
         ORDER BY intent_order DESC LIMIT 1",
        [session],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )
    .optional()
    .map_err(|_| GateError::Store)
}

/// Asked by every stall check: the cost is the session's own sends.
#[test]
fn the_latest_input_is_found_without_reading_every_intent() {
    let db = crate::store::unfenced_schema();
    db.execute_batch(
        "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<20000),
         sent(id,principal,target,state,hash) AS (SELECT 'old'||x,'p','gone'||(x%500),'confirmed','sha256-dispatch-v1:' FROM n
           UNION ALL VALUES('a','p','s','confirmed',''),('b','q','s','confirmed',''),('c','p','s','rejected',''),
             ('d','p','t','confirmed',''),('e','r','t','confirmed','sha256-dispatch-v1:'),('f','p','t','confirmed',''))
         INSERT INTO intents SELECT id,id,principal,target,'k'||id,hash,state,NULL,'','','' FROM sent;
         INSERT INTO humanstop_dispatches VALUES('a','g','finished',''),('b','g','finished',''),('c','g','finished',''),('d','g','finished','');",
    )
    .unwrap();
    let steps = crate::store::count_steps(&db);
    let latest = |session| latest_input(&db, session).unwrap().map(|input| (input.0, input.2));
    // Another principal's later input is the latest one; a refused one is not.
    assert_eq!(latest("s"), Some(("b".into(), "q".into())));
    // A receipt-only legacy delivery counts by insertion order.
    assert_eq!(latest("t"), Some(("e".into(), "r".into())));
    assert_eq!(latest("none"), None);
    let steps = steps.load(std::sync::atomic::Ordering::Relaxed);
    assert!(steps < 2000, "three looks took {steps} steps over the whole store");
}
