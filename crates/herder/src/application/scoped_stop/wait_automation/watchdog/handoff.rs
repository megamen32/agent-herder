//! Effects of the handoff watcher: look at the chat, then do exactly what
//! `core::decide` says and record it. Every decision lives in `core`.
use super::*;
use crate::adapters::ahap_dispatch::manifest::caps;
use crate::application::human_request::{Scope, Store, escalation::warn};
mod core;
use core::{Action, State};

/// Only chats Herder touched recently can end in a handoff nobody handled yet.
const RECENT_HOURS: i64 = 48;

/// A busy canonical gate is not an error for a periodic look: the next tick looks again.
fn uncontended<T>(result: std::result::Result<T, GateError>) -> Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(GateError::Busy) => Ok(None),
        Err(_) => Err("scope_unavailable"),
    }
}

impl WaitAutomationApplication {
    async fn handoff_targets(
        &self,
        identity: &ConnectionIdentity,
        now: u64,
    ) -> Result<Vec<String>> {
        let principal = self.source.principal(identity)?;
        let instance = &self.source.instance;
        let Some(watcher) = &self.watchdog else {
            return Ok(Vec::new());
        };
        let writer = self
            .authority
            .read_snapshot()
            .map_err(|_| "scope_unavailable")?;
        let scope = json!(["handoff", principal, instance.instance_id]).to_string();
        let since = (Utc::now() - chrono::Duration::hours(RECENT_HOURS))
            .to_rfc3339_opts(SecondsFormat::Secs, true);
        let mut stmt = writer
            .connection()
            .prepare(
                "SELECT i.target FROM intents i
                 JOIN session_bindings b ON b.session_ref=i.target
                 JOIN humanstop_sessions h ON h.session_ref=b.session_ref
                 LEFT JOIN settings s ON s.scope=?5 AND s.setting_key=i.target
                 WHERE i.principal=?1 AND i.state IN ('dispatching','admitted','confirmed','unknown')
                   AND b.node_ref=?2 AND b.instance_id=?3 AND h.authority_generation=?4
                   AND i.updated_at>=?6 AND COALESCE(json_extract(s.value_json,'$.due'),0)<=?7
                 GROUP BY i.target ORDER BY i.target",
            )
            .map_err(|_| "store_unavailable")?;
        let mut rows = stmt
            .query_map(
                rusqlite::params![
                    principal,
                    instance.node.0,
                    instance.instance_id,
                    self.authority.generation,
                    scope,
                    since,
                    now
                ],
                |row| row.get::<_, String>(0),
            )
            .map_err(|_| "store_unavailable")?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|_| "store_unavailable")?;
        // Each look takes a few due chats, so one busy chat cannot starve the rest.
        watcher.idle_handoff.filter(&mut rows, now);
        let mut cursor = watcher.handoff.lock().map_err(|_| "scope_unavailable")?;
        let selected = batch(rows, &cursor);
        if let Some(last) = selected.last() {
            *cursor = last.clone();
        }
        Ok(selected)
    }

    pub(super) async fn tick_handoffs(&self, identity: &ConnectionIdentity) {
        // Only an adapter that declares GenUI handoffs is looked at; a stall watchdog alone is not enough.
        if !caps(self.source.harness()).gen_ui_handoff || self.watchdog.is_none() {
            return;
        }
        let now = Utc::now().timestamp() as u64;
        let owner = &self.source.instance.instance_id;
        match self.handoff_targets(identity, now).await {
            Ok(targets) => {
                for session in targets {
                    if let Err(code) = self.check_handoff(identity, &session).await {
                        crate::application::log_queue::line(format!("ChatGPT handoff watchdog: {code} owner={owner:?} stage=target"));
                    }
                }
            }
            Err(code) => {
                crate::application::log_queue::line(format!("ChatGPT handoff watchdog: {code} owner={owner:?} stage=discovery"))
            }
        }
    }

    /// The chat may have changed while its tab was read: a stop, a question or a
    /// wait rule that appeared since keeps the handoff to the human.
    fn handoff_still_allowed(
        &self,
        identity: &ConnectionIdentity,
        proof: &SessionProof,
        human: &Scope,
        questions: &Store,
    ) -> Result<bool> {
        let principal = self.source.principal(identity)?;
        let session = SessionRef(proof.session_ref.clone());
        let Some((_gate, writer)) = uncontended(self.authority.lock())? else {
            return Ok(false);
        };
        if self.source.validate_locked(proof, &writer).is_err() {
            return Ok(false);
        }
        Ok(!questions.has_outstanding(human)?
            && Self::blocking_rules_locked(&writer, principal, &session.0, &self.source.instance)?
                .is_empty())
    }

    /// A click that is not recorded would be repeated, so the gate is waited for briefly.
    async fn save_handoff_state(
        &self,
        scope: &str,
        session: &str,
        state: &State,
        now: u64,
        observation: Option<&SessionProof>,
    ) -> Result<()> {
        let (_gate, writer) = {
            let mut waits = 0..50;
            loop {
                if let Some(locked) = uncontended(self.authority.lock())? {
                    break locked;
                }
                if waits.next().is_none() {
                    return Err("state_not_saved");
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        };
        if let Some(proof) = observation {
            self.source.validate_locked(proof, &writer)?;
        }
        let raw = serde_json::to_string(state).map_err(|_| "invalid_handoff_state")?;
        writer
            .connection()
            .execute(
                "INSERT INTO settings(scope,setting_key,value_json,revision,updated_at)
                 VALUES(?1,?2,?3,1,?4) ON CONFLICT(scope,setting_key) DO UPDATE SET
                 value_json=excluded.value_json,revision=revision+1,updated_at=excluded.updated_at",
                rusqlite::params![scope, session, raw, now.to_string()],
            )
            .map_err(|_| "store_unavailable")?;
        Ok(())
    }

    async fn check_handoff(&self, identity: &ConnectionIdentity, session_ref: &str) -> Result<()> {
        let principal = self.source.principal(identity)?;
        let session = SessionRef(session_ref.to_owned());
        let now = Utc::now().timestamp() as u64;
        let scope = json!(["handoff", principal, self.source.instance.instance_id]).to_string();
        let lock = format!(
            "wait-rule:{}",
            hex(&Sha256::digest(json!(["handoff", session.0]).to_string()))
        );
        let Some(_lock) = wake_lock(&self.authority, &lock)? else {
            return Ok(());
        };
        let Some(watcher) = &self.watchdog else {
            return Ok(());
        };
        // A human stop on the chat is the human's decision: never click past it.
        let proof = match self.source.capture_watch(identity, &session) {
            Err("human_stop_active") => return Ok(()),
            result => result?,
        };
        let address = proof.owner.address();
        let human = Scope {
            principal: principal.into(),
            generation: proof.scope_generation.clone(),
            instance: address.instance.instance_id.clone(),
            session_ref: session.0.clone(),
            native_session_id: address.native_session_id.clone(),
        };
        let questions = Store::open(&self.authority.db.with_extension("human-requests.sqlite"))?;
        let state: State = {
            let writer = self
                .authority
                .read_snapshot()
                .map_err(|_| "scope_unavailable")?;
            writer
                .get_setting_versioned(&scope, &session.0)
                .map_err(|_| "store_unavailable")?
                .map(|(_, raw)| serde_json::from_str(&raw))
                .transpose()
                .map_err(|_| "invalid_handoff_state")?
                .unwrap_or_default()
        };
        if now < state.due {
            return Ok(());
        }
        let native = address.native_session_id.clone();
        let (status, handoff) = tokio::task::spawn_blocking({
            let (control, address) = (watcher.control.clone(), address.clone());
            move || control.handoff_observe(&address)
        })
        .await
        .map_err(|_| "observation_failed")?
        .and_then(|value| core::observation(&value, &native))
        .unwrap_or_default();
        let waiting = {
            let writer = self
                .authority
                .read_snapshot()
                .map_err(|_| "scope_unavailable")?;
            writer
                .connection()
                .execute_batch("BEGIN")
                .map_err(|_| "store_unavailable")?;
            !Self::blocking_rules_locked(&writer, principal, &session.0, &self.source.instance)?
                .is_empty()
        };
        // The owner's own switch for work that continues without a human.
        let automatic = handoff.is_none()
            || self
                .require_automatic_continuation(&session.0)
                .await
                .is_ok();
        let previous = state.clone();
        let (state, effects) = core::decide(
            state,
            core::HandoffView {
                status: status.as_deref(),
                handoff: handoff.as_ref(),
                click_supported: watcher.control.handoff_click_supported(),
                held: false,
                question: questions.has_outstanding(&human)?,
                waiting,
                automatic,
                ..Default::default()
            },
            &questions.open_keys(&human, core::NAMESPACE)?,
            &session.0,
            now,
        );
        if core::passive(previous, &state, &effects) {
            watcher.idle_handoff.defer(&session.0, state.due);
            return Ok(());
        }
        // The record comes first: after a crash the next look redoes every effect
        // it still sees a reason for, and never repeats the click it already reserved.
        self.save_handoff_state(&scope, &session.0, &state, now, Some(&proof))
            .await?;
        for asked in &effects.withdraw {
            questions.withdraw(&human, asked)?;
        }
        if let Some(Action::Ask { .. }) = &effects.act {
            warn("handoff_unavailable");
        }
        let Some(Action::Click { key }) = &effects.act else {
            return Ok(());
        };
        // The stop, the question or a wait rule may have changed while the tab was read.
        if !self.handoff_still_allowed(identity, &proof, &human, &questions)? {
            return self
                .save_handoff_state(&scope, &session.0, &core::release(state, now), now, None)
                .await;
        }
        let key = key.clone();
        let clicked = tokio::task::spawn_blocking({
            let (control, address) = (watcher.control.clone(), address.clone());
            move || control.handoff_click(&address, &key)
        })
        .await
        .map_err(|_| "click_failed")?;
        let (settled, late) =
            core::settle(state, handoff.as_ref(), clicked.as_ref(), &session.0, now);
        if let Some(Action::Ask { .. }) = late {
            warn("handoff_not_confirmed");
            self.save_handoff_state(&scope, &session.0, &settled, now, None)
                .await?;
        }
        Ok(())
    }
}
