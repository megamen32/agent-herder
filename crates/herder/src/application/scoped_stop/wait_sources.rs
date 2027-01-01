//! Exact, read-only native turn proofs routed through configured canonical owners.
mod capture;
mod registry;
pub use registry::DependencyRegistry;
use super::{ScopedAuthority, create_prompt::FreshSessionGrantPolicy};
use crate::{
    application::{claude_web_parent::cloud_wait_session, target_gate::PinnedTargetGateGuard},
    auth::identity::{Action, Caller, ConnectionIdentity, Grant, PrincipalId, PrivateResource},
    domain::{
        adapter::ReadError,
        address::{InstanceRef, SessionAddress, SessionRef},
    },
    store::Writer,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    future::Future,
    os::unix::fs::MetadataExt,
    pin::Pin,
    sync::Arc,
};

pub(super) type Result<T> = std::result::Result<T, &'static str>;
pub type ContinuationCheck<'a> = Pin<Box<dyn Future<Output = Result<bool>> + Send + 'a>>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NativeTurnStatus {
    Running,
    Completed,
    Failed,
    Interrupted,
    Cancelled,
}
impl NativeTurnStatus {
    pub fn terminal(&self) -> bool {
        !matches!(self, Self::Running)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeTurn {
    pub turn_id: String,
    pub status: NativeTurnStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_assistant: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
}

/// A missing turn or idle state is never a completion receipt.
pub trait NativeTurnReader: Send + Sync + 'static {
    fn check_automatic_continuation(&self) -> Option<ContinuationCheck<'_>> {
        None
    }

    fn current_turn(
        &self,
        target: &SessionAddress,
    ) -> std::result::Result<Option<NativeTurn>, ReadError>;
    /// First observed successor of a completed baseline. Readers with ordered
    /// history override this to recover the exact successor across polling gaps.
    fn next_turn(
        &self,
        target: &SessionAddress,
        baseline: &str,
    ) -> std::result::Result<Option<NativeTurn>, ReadError> {
        self.current_turn(target)
            .map(|turn| turn.filter(|t| t.turn_id != baseline))
    }
    fn observed_turn(
        &self,
        target: &SessionAddress,
        turn_id: &str,
    ) -> std::result::Result<Option<NativeTurn>, ReadError> {
        self.current_turn(target)
            .map(|turn| turn.filter(|t| t.turn_id == turn_id))
    }
    /// Every turn a parent may still wait for, oldest first: the newest turn
    /// (also while it runs) and earlier turns that ended at `since_ms` or later.
    /// Readers with ordered history override this, so that a turn that ended
    /// just before the next one started is not lost behind it.
    fn recent_turns(
        &self,
        target: &SessionAddress,
        _since_ms: u64,
    ) -> std::result::Result<Vec<NativeTurn>, ReadError> {
        self.current_turn(target).map(|turn| turn.into_iter().collect())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeOwner {
    pub harness: String,
    pub native_session_id: String,
    pub node_ref: String,
    pub instance_ref: String,
}
impl NativeOwner {
    pub(super) fn address(&self) -> SessionAddress {
        SessionAddress {
            instance: InstanceRef {
                node: crate::domain::address::NodeRef(self.node_ref.clone()),
                instance_id: self.instance_ref.clone(),
            },
            native_session_id: self.native_session_id.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SessionProof {
    pub session_ref: String,
    pub owner: NativeOwner,
    pub authority_ref: String,
    pub authority_generation: String,
    pub scope_generation: String,
    pub stop_epochs: BTreeMap<String, u64>,
    pub native_turn: Option<NativeTurn>,
}

pub struct DependencySource {
    lists_local_projects: bool,
    pub(super) authority: Arc<ScopedAuthority>,
    pub(super) instance: InstanceRef,
    harness: String,
    principal: PrincipalId,
    grants: Vec<Grant>,
    policy: Arc<dyn FreshSessionGrantPolicy + Send + Sync>,
    pub(super) reader: Arc<dyn NativeTurnReader>,
}
impl DependencySource {
    pub fn with_local_projects(mut self, enabled: bool) -> Self {
        self.lists_local_projects = enabled;
        self
    }
    pub(super) fn check_automatic_continuation(&self) -> Option<ContinuationCheck<'_>> {
        self.reader.check_automatic_continuation()
    }

    pub(super) fn harness(&self) -> &str {
        &self.harness
    }
    pub fn new(
        authority: Arc<ScopedAuthority>,
        instance: InstanceRef,
        harness: String,
        principal: PrincipalId,
        grants: Vec<Grant>,
        policy: Arc<dyn FreshSessionGrantPolicy + Send + Sync>,
        reader: Arc<dyn NativeTurnReader>,
    ) -> Self {
        Self {
            lists_local_projects: false,
            authority,
            instance,
            harness,
            principal,
            grants,
            policy,
            reader,
        }
    }
    pub(super) fn principal<'a>(&self, identity: &'a ConnectionIdentity) -> Result<&'a str> {
        let Caller::Principal(p) = identity.caller() else {
            return Err("unauthorized");
        };
        if p.id != self.principal {
            return Err("unauthorized");
        }
        Ok(&p.id.0)
    }
    pub(super) fn resolve_native(
        &self,
        identity: &ConnectionIdentity,
        native: &str,
        node: Option<&str>,
    ) -> Result<Option<Value>> {
        self.principal(identity)?;
        if !valid_id(native) || node.is_some_and(|n| !valid_id(n)) {
            return Err("invalid_native_session");
        }
        if node.is_some_and(|n| n != self.instance.node.0) {
            return Ok(None);
        }
        let rows = {
            let writer = self
                .authority
                .read_snapshot()
                .map_err(|_| "scope_unavailable")?;
            let mut stmt=writer.connection().prepare("SELECT session_ref FROM session_bindings WHERE node_ref=?1 AND instance_id=?2 AND native_session_id=?3")
                .map_err(|_|"store_unavailable")?;

            stmt.query_map(
                rusqlite::params![self.instance.node.0, self.instance.instance_id, native],
                |r| r.get::<_, String>(0),
            )
            .map_err(|_| "store_unavailable")?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|_| "store_unavailable")?
        };
        match rows.as_slice() {
            [] => Ok(None),
            [session] => {
                let session = SessionRef(session.clone());
                let grants = self.grants(identity, &session, false)?;
                let (address, _) = self
                    .authority
                    .resolve_session_read(identity, &grants, &session, &self.instance)
                    .map_err(|_| "session_unavailable")?;
                Ok(Some(
                    json!({"session_ref":session.0,"owner":self.owner(&address),"complete":true}),
                ))
            }
            _ => Err("ambiguous_native_session"),
        }
    }
    fn owner(&self, address: &SessionAddress) -> NativeOwner {
        NativeOwner {
            harness: self.harness.clone(),
            native_session_id: address.native_session_id.clone(),
            node_ref: self.instance.node.0.clone(),
            instance_ref: self.instance.instance_id.clone(),
        }
    }
    fn gate_identity(&self) -> Result<(u64, u64)> {
        gate_identity(&self.authority)
    }
    fn authority_ref(&self) -> Result<String> {
        authority_reference(&self.authority)
    }
    pub(super) fn grants(
        &self,
        identity: &ConnectionIdentity,
        session: &SessionRef,
        write: bool,
    ) -> Result<Vec<Grant>> {
        let Caller::Principal(p) = identity.caller() else {
            return Err("unauthorized");
        };
        if p.id != self.principal {
            return Err("unauthorized");
        }
        let mut grants = self.grants.clone();
        let read = self
            .policy
            .session_read_grant(&p.id, &self.instance, session)
            .map_err(|_| "policy_unavailable")?;
        if let Some(g) = read {
            if g.principal != p.id
                || g.action != Action::Read
                || g.resource != PrivateResource::Session(session.clone())
            {
                return Err("unauthorized");
            }
            grants.push(g);
        }
        identity
            .authorize(
                &grants,
                &PrivateResource::Session(session.clone()),
                Action::Read,
            )
            .map_err(|_| "session_grant_required")?;
        if write {
            if let Some(g) = self
                .policy
                .session_write_grant(&p.id, &self.instance, session)
                .map_err(|_| "policy_unavailable")?
            {
                if g.principal != p.id
                    || g.action != Action::Write
                    || g.resource != PrivateResource::Session(session.clone())
                {
                    return Err("unauthorized");
                }
                grants.push(g);
            }
            identity
                .authorize(
                    &grants,
                    &PrivateResource::Session(session.clone()),
                    Action::Write,
                )
                .map_err(|_| "session_grant_required")?;
        }
        Ok(grants)
    }
    fn maybe_address(
        &self,
        identity: &ConnectionIdentity,
        session: &SessionRef,
    ) -> Result<Option<(SessionAddress, String)>> {
        let grants = match self.grants(identity, session, false) {
            Ok(g) => g,
            Err("session_grant_required") => return Ok(None),
            Err(code) => return Err(code),
        };
        self.authority
            .resolve_session_read(identity, &grants, session, &self.instance)
            .map(Some)
            .map_err(|_| "session_unavailable")
    }
    /// Observe a terminal native turn through the same protected session
    /// binding as session waits. Used by the background parent notifier.
    /// A person's stop does not hide the stopped turn from the parent: the read
    /// only reports, it never acts, so it does not need the stop to be clear.
    pub fn callback_turn(
        &self,
        identity: &ConnectionIdentity,
        session: &SessionRef,
        enrolled_turn: Option<&str>,
        since_ms: u64,
    ) -> Result<Vec<NativeTurn>> {
        let proof = self.capture_observation(identity, session)?;
        let target = proof.owner.address();
        crate::application::read_census::record_internal(crate::application::read_census::InternalOrigin::CallbackHistory);
        match enrolled_turn {
            Some(turn) => self.reader.observed_turn(&target, turn).map(|turn| turn.into_iter().collect()),
            None => self.reader.recent_turns(&target, since_ms),
        }
        .map_err(|_| "terminal_events_unavailable")
    }
    pub(super) fn capture_cloud(
        &self,
        identity: &ConnectionIdentity,
        session: &SessionRef,
        native: &str,
    ) -> Result<SessionProof> {
        self.principal(identity)?;
        let (_gate, writer) = self.authority.lock().map_err(|_| "scope_unavailable")?;
        let proof = SessionProof {
            session_ref: session.0.clone(),
            owner: self.owner(&SessionAddress {
                instance: self.instance.clone(),
                native_session_id: native.into(),
            }),
            authority_ref: self.authority_ref()?,
            authority_generation: self.authority.generation.clone(),
            scope_generation: self.authority.generation.clone(),
            stop_epochs: BTreeMap::new(),
            native_turn: None,
        };
        self.validate_locked(&proof, &writer)?;
        Ok(proof)
    }
    pub(super) fn validate_locked(&self, proof: &SessionProof, writer: &Writer) -> Result<()> {
        self.validate_with(proof, writer, true)
    }
    /// `stop_blocks`: a person's stop refuses the proof. Only an observation
    /// that reports and never acts passes `false` (see `stop_blocks_read`).
    pub(super) fn validate_with(&self, proof: &SessionProof, writer: &Writer, stop_blocks: bool) -> Result<()> {
        SnapshotProofScope::new(&self.authority, &self.principal.0, &self.instance, &self.harness)?
            .validate(writer.connection(), proof, stop_blocks)
    }
    pub(super) async fn turn(self: &Arc<Self>, proof: &SessionProof) -> Result<Option<NativeTurn>> {
        self.read_turn(proof, None).await
    }

    pub(super) async fn read_turn(
        self: &Arc<Self>, proof: &SessionProof, successor: Option<&str>,
    ) -> Result<Option<NativeTurn>> {
        let source = self.clone();
        let address = proof.owner.address();
        let captured = proof.native_turn.as_ref().map(|t| t.turn_id.clone());
        let successor = successor.map(str::to_owned);
        tokio::task::spawn_blocking(move || match (captured, successor) {
            (_, Some(baseline)) => source.reader.next_turn(&address, &baseline),
            (Some(turn), None) => source.reader.observed_turn(&address, &turn),
            (None, None) => source.reader.current_turn(&address),
        })
        .await
        .map_err(|_| "completion_source_unavailable")?
        .map_err(|_| "completion_source_unavailable")
        .and_then(|turn| {
            if turn.as_ref().is_some_and(|t| !valid_id(&t.turn_id)) {
                return Err("completion_identity_unavailable");
            }
            Ok(turn)
        })
    }
}

// The action path and read-only wait projection use the same local authority
// identity and proof validation, without opening new grants or taking a writer gate.
fn gate_identity(authority: &ScopedAuthority) -> Result<(u64, u64)> {
    let m = std::fs::symlink_metadata(&authority.gate).map_err(|_| "scope_unavailable")?;
    if !m.is_file() {
        return Err("scope_unavailable");
    }
    Ok((m.dev(), m.ino()))
}
fn authority_reference(authority: &ScopedAuthority) -> Result<String> {
    let bytes = serde_json::to_vec(&(
        &authority.db,
        &authority.gate,
        &authority.generation,
        gate_identity(authority)?,
    )).map_err(|_| "scope_unavailable")?;
    Ok(super::wait_automation::hex(&Sha256::digest(bytes)))
}

pub(super) struct SnapshotProofScope<'a> {
    authority_ref: String,
    authority_generation: &'a str,
    principal: &'a str,
    instance: &'a InstanceRef,
    harness: &'a str,
}
impl<'a> SnapshotProofScope<'a> {
    pub(super) fn new(authority: &'a ScopedAuthority, principal: &'a str, instance: &'a InstanceRef, harness: &'a str) -> Result<Self> {
        Ok(Self { authority_ref: authority_reference(authority)?, authority_generation: &authority.generation,
            principal, instance, harness })
    }
    pub(super) fn validate(&self, connection: &rusqlite::Connection, proof: &SessionProof, stop_blocks: bool) -> Result<()> {
        if proof.authority_ref != self.authority_ref
            || proof.authority_generation != self.authority_generation
            || proof.owner.harness != self.harness
            || &proof.owner.address().instance != self.instance
        {
            return Err("session_binding_changed");
        }
        if let Some(native) = cloud_wait_session(&proof.session_ref) {
            if native != proof.owner.native_session_id {
                return Err("session_binding_changed");
            }
            let held = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM humanstop_holds WHERE scope_ref='global' AND released_at IS NULL)
                 OR EXISTS(SELECT 1 FROM holds WHERE session_ref='global' AND released_at IS NULL)",
                [], |row| row.get::<_, bool>(0),
            ).map_err(|_| "store_unavailable")?;
            return if held && stop_blocks {
                Err("human_stop_active")
            } else {
                Ok(())
            };
        }
        let address = proof.owner.address();
        let binding = super::ReceiptBinding {
            intent_id: "wait-proof",
            principal: self.principal,
            target_ref: &proof.session_ref,
            request_key: "wait-proof",
            address: &address,
        };
        if !super::scope_identity_valid(
            connection,
            &binding,
            &proof.scope_generation,
            &proof.authority_generation,
        )
        .map_err(|_| "scope_unavailable")?
        {
            return Err("session_binding_changed");
        }
        if !stop_blocks {
            return Ok(());
        }
        if super::scope_held(connection, &binding).map_err(|_| "scope_unavailable")? {
            return Err("human_stop_active");
        }
        if stop_epochs(connection, &proof.session_ref)? != proof.stop_epochs {
            return Err("human_stop_generation_changed");
        }
        Ok(())
    }
}

pub(super) struct LockedSource {
    pub source: Arc<DependencySource>,
    pub guard: PinnedTargetGateGuard,
    pub writer: Writer,
}
/// Lock order is the OS gate identity, with identical inodes deduplicated.
pub(super) fn lock_sources(sources: Vec<Arc<DependencySource>>) -> Result<Vec<LockedSource>> {
    let mut unique = BTreeMap::new();
    for source in sources {
        unique.entry(source.gate_identity()?).or_insert(source);
    }
    let mut out = Vec::new();
    for (_, source) in unique {
        let (guard, writer) = source.authority.lock().map_err(|_| "scope_unavailable")?;
        out.push(LockedSource {
            source,
            guard,
            writer,
        });
    }
    Ok(out)
}
pub(super) fn locked_for<'a>(
    locked: &'a mut [LockedSource],
    proof: &SessionProof,
) -> Result<&'a mut LockedSource> {
    locked
        .iter_mut()
        .find(|s| s.source.authority_ref().ok().as_ref() == Some(&proof.authority_ref))
        .ok_or("scope_unavailable")
}
pub(super) fn stop_epochs(
    c: &rusqlite::Connection,
    session: &str,
) -> Result<BTreeMap<String, u64>> {
    let mut stmt=c.prepare("SELECT s.scope_ref,COALESCE(e.revision,0) FROM humanstop_scopes s LEFT JOIN settings e ON e.scope='automation:stop-epoch' AND e.setting_key=s.scope_ref WHERE s.session_ref=?1 ORDER BY s.scope_ref")
        .map_err(|_|"store_unavailable")?;
    let rows = stmt
        .query_map([session], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, u64>(1)?))
        })
        .map_err(|_| "store_unavailable")?
        .collect::<std::result::Result<BTreeMap<_, _>, _>>()
        .map_err(|_| "store_unavailable")?;
    if !rows.contains_key("global") || !rows.contains_key(&format!("session:{session}")) {
        return Err("session_unavailable");
    }
    Ok(rows)
}
pub(super) fn completion_turn_matches(
    baseline: Option<&NativeTurn>,
    observed: &NativeTurn,
) -> bool {
    match baseline {
        Some(previous) if previous.status.terminal() => {
            previous.turn_id != observed.turn_id && observed.status.terminal()
        }
        Some(previous) => previous.turn_id == observed.turn_id && observed.status.terminal(),
        None => observed.status.terminal(),
    }
}

#[cfg(test)]
mod completion_turn_tests {
    use super::*;

    #[test]
    fn a_finished_registration_turn_is_only_a_baseline_for_the_next_turn() {
        let old = native_turn("old", "completed").unwrap();
        let same = native_turn("old", "completed").unwrap();
        let next_running = native_turn("next", "running").unwrap();
        let next_done = native_turn("next", "completed").unwrap();
        assert!(!completion_turn_matches(Some(&old), &same));
        assert!(!completion_turn_matches(Some(&old), &next_running));
        assert!(completion_turn_matches(Some(&old), &next_done));
    }

    #[test]
    fn a_running_registration_turn_waits_for_its_own_completion() {
        let current = native_turn("current", "running").unwrap();
        let same_done = native_turn("current", "completed").unwrap();
        let next_done = native_turn("next", "completed").unwrap();
        assert!(completion_turn_matches(Some(&current), &same_done));
        assert!(!completion_turn_matches(Some(&current), &next_done));
    }
}

pub(super) fn valid_id(value: &str) -> bool {
    !value.is_empty() && value.len() <= 4096 && !value.chars().any(char::is_control)
}

/// Native status vocabularies are explicit; synthesized idle is deliberately absent.
pub fn native_turn(turn_id: &str, status: &str) -> Option<NativeTurn> {
    if !valid_id(turn_id) {
        return None;
    }
    let status = match status {
        "running" | "busy" | "inProgress" | "in_progress" => NativeTurnStatus::Running,
        "completed" => NativeTurnStatus::Completed,
        "failed" => NativeTurnStatus::Failed,
        "interrupted" => NativeTurnStatus::Interrupted,
        "cancelled" | "canceled" => NativeTurnStatus::Cancelled,
        _ => return None,
    };
    Some(NativeTurn {
        turn_id: turn_id.into(),
        status,
        last_assistant: None,
        failure: None,
    })
}
