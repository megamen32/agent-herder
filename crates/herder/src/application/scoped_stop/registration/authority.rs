use super::*;

use crate::application::target_gate::PinnedTargetGateGuard;
use crate::store::{Writer, authority::Wait};

impl ScopedAuthority {
    /// The write gate for one registration: queues behind a short writer for `wait`,
    /// a zero wait refuses at once. Store faults keep their SQLite class.
    fn registration_lock(
        &self,
        wait: std::time::Duration,
    ) -> Result<(PinnedTargetGateGuard, Writer), RegistrationError> {
        if wait.is_zero() {
            return self.lock_inner(false, RegistrationError::from);
        }
        let deadline = std::time::Instant::now() + wait;
        loop {
            match self.lock_queued(Wait::Until(deadline), RegistrationError::from) {
                Err(RegistrationError::Gate(GateError::Busy))
                    if std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                other => return other,
            }
        }
    }
    /// Observe once through the configured adapter, then atomically retain one
    /// distinct registration proof with immutable route and sealed stop scopes.
    /// An existing valid create/registration route is reused verbatim.
    pub fn register_existing<P: BoundedSessionProbe + ?Sized>(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        probe: &P,
        request: RegistrationRequest<'_>,
    ) -> Result<RegistrationResult, RegistrationError> {
        let instance = probe.instance();
        let harness = probe.harness();
        if [
            instance.node.0.as_str(),
            instance.instance_id.as_str(),
            request.native_session_id,
            request.request_key,
            request.now,
        ]
        .into_iter()
        .any(|s| !valid(s))
            || !registration_harness(harness)
        {
            return Err(RegistrationError::InvalidInput);
        }
        validate_workspace(request.workspace)?;
        let target =
            serde_json::to_string(instance).map_err(|_| RegistrationError::InvalidInput)?;
        identity
            .authorize(
                grants,
                &PrivateResource::Resource(format!("instance:{target}")),
                Action::Write,
            )
            .map_err(|_| RegistrationError::Unauthorized)?;
        let Caller::Principal(principal) = identity.caller() else {
            return Err(RegistrationError::Unauthorized);
        };
        let hash = registration_payload(
            instance,
            harness,
            request.native_session_id,
            request.workspace,
        )?;
        let address = SessionAddress {
            instance: instance.clone(),
            native_session_id: request.native_session_id.into(),
        };
        let recorded = |writer: &Writer| {
            let Some((payload, raw)) = previous_result(
                writer.connection(),
                &principal.id.0,
                &target,
                request.request_key,
            )?
            else {
                return Ok(None);
            };
            if payload != format!("register-v1:{hash}")
                && payload != format!("register-replay-v1:{hash}")
            {
                return Err(RegistrationError::RequestKeyConflict);
            }
            let mut result: RegistrationResult =
                serde_json::from_str(&raw).map_err(|_| RegistrationError::Store)?;
            if result.address != address
                || result.harness != harness
                || !is_owned_session_for_harness(
                    writer.connection(),
                    &principal.id.0,
                    instance,
                    &self.generation,
                    &SessionRef(result.session_ref.clone()),
                    harness,
                )?
            {
                return Err(RegistrationError::UnverifiedExistingSession);
            }
            result.replayed = true;
            Ok(Some(result))
        };
        let (gate, writer) = self.registration_lock(request.wait)?;
        if let Some(result) = recorded(&writer)? {
            return Ok(result);
        }
        // The harness may take half a second to answer. Nobody else waits for that:
        // the gate is let go and the record is read again once it is held.
        drop((writer, gate));
        let observed = probe
            .probe_session(request.native_session_id)
            .map_err(|_| RegistrationError::ProbeUnavailable)?;
        if observed.address != address {
            return Err(RegistrationError::IdentityMismatch);
        }
        let (_gate, mut writer) = self.registration_lock(request.wait)?;
        if let Some(result) = recorded(&writer)? {
            return Ok(result);
        }
        let tx = writer
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing: Option<String> = tx.query_row(
            "SELECT session_ref FROM session_bindings WHERE node_ref=?1 AND instance_id=?2 AND native_session_id=?3",
            params![instance.node.0,instance.instance_id,request.native_session_id], |r| r.get(0),
        ).optional()?;
        let registered = existing.is_none();
        let session = match existing {
            Some(session) => {
                let session = SessionRef(session);
                if !is_owned_session_for_harness(
                    &tx,
                    &principal.id.0,
                    instance,
                    &self.generation,
                    &session,
                    harness,
                )? {
                    return Err(RegistrationError::UnverifiedExistingSession);
                }
                session
            }
            None => SessionRef(format!(
                "session:{}",
                &digest(&("native-registration-v1", &address))?[..32]
            )),
        };
        let mut proof = None;
        if registered {
            let scope_generation =
                format!("registration:{}", digest(&(&self.generation, &session))?);
            tx.execute("INSERT INTO session_bindings(session_ref,node_ref,instance_id,native_session_id) VALUES (?1,?2,?3,?4)",
                params![session.0,instance.node.0,instance.instance_id,address.native_session_id])?;
            // This is a local registry root, not evidence of native ancestry.
            tx.execute("INSERT INTO lineage(session_ref,creator_ref,parent_ref,created_at) VALUES (?1,?2,NULL,?3)",
                params![session.0,principal.id.0,request.now])?;
            tx.execute(
                "INSERT INTO humanstop_scopes(session_ref,scope_ref) VALUES (?1,'global'),(?1,?2)",
                params![session.0, format!("session:{}", session.0)],
            )?;
            tx.execute("INSERT INTO humanstop_sessions(session_ref,authority_generation,scope_generation,created_at) VALUES (?1,?2,?3,?4)",
                params![session.0,self.generation,scope_generation,request.now])?;
            if observed.human_stop {
                tx.execute("INSERT INTO humanstop_holds(scope_ref,reason,created_at,released_at) VALUES (?1,'native session stopped at registration',?2,NULL) ON CONFLICT(scope_ref) DO UPDATE SET released_at=NULL,reason=excluded.reason,created_at=excluded.created_at WHERE humanstop_holds.released_at IS NOT NULL",
                    params![format!("session:{}",session.0),request.now])?;
            }
            proof = Some(
                serde_json::to_string(&RegistrationProof {
                    version: 1,
                    request_key: request.request_key.into(),
                    instance: instance.clone(),
                    native_session_id: address.native_session_id.clone(),
                    session_ref: session.0.clone(),
                    harness: harness.into(),
                    authority_generation: self.generation.clone(),
                    workspace: request.workspace.cloned(),
                })
                .map_err(|_| RegistrationError::Store)?,
            );
        }
        let state = match request.workspace {
            Some(workspace) => write_workspace(&tx, &session, Some(workspace), request.now)?,
            None => read_workspace(&tx, &session)?,
        };
        let result = RegistrationResult {
            session_ref: session.0,
            address,
            harness: harness.into(),
            workspace: state.workspace,
            workspace_revision: state.revision,
            registered,
            replayed: false,
        };
        let prefix = if registered {
            "register-v1"
        } else {
            "register-replay-v1"
        };
        let payload = format!("{prefix}:{hash}");
        record_completed(
            &tx,
            &principal.id.0,
            &target,
            request.request_key,
            &payload,
            proof.as_deref(),
            &result,
            request.now,
        )?;
        let Err(error) = tx.execute_batch("COMMIT") else {
            return Ok(result);
        };
        // Check the rollback explicitly; normal Transaction drop discards its result.
        let nonblocking = tx.busy_timeout(std::time::Duration::ZERO).is_ok();
        let was_open = !tx.is_autocommit();
        let rolled_back = tx.finish().is_ok() && was_open;
        if rolled_back || error.sqlite_error_code() == Some(ErrorCode::DatabaseBusy) {
            return Err(error.into());
        }
        let db = writer.connection();
        if nonblocking && db.is_autocommit() {
            match previous_result(db, &principal.id.0, &target, request.request_key) {
                Ok(None) => return Err(error.into()),
                Ok(Some((stored_payload, raw)))
                    if stored_payload == payload
                        && serde_json::from_str::<RegistrationResult>(&raw)
                            .is_ok_and(|stored| stored == result) =>
                {
                    return Ok(result);
                }
                _ => {}
            }
        }
        Err(RegistrationError::sqlite(error, true))
    }

    /// Updating metadata requires an exact session-write grant. No stop or
    /// resource ownership row is modified, including during replay.
    pub fn update_session_workspace(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &InstanceRef,
        workspace: Option<&WorkspaceDeclaration>,
        request_key: &str,
        now: &str,
    ) -> Result<WorkspaceState, RegistrationError> {
        if [
            session.0.as_str(),
            instance.node.0.as_str(),
            instance.instance_id.as_str(),
            request_key,
            now,
        ]
        .into_iter()
        .any(|s| !valid(s))
        {
            return Err(RegistrationError::InvalidInput);
        }
        validate_workspace(workspace)?;
        identity
            .authorize(
                grants,
                &PrivateResource::Session(session.clone()),
                Action::Write,
            )
            .map_err(|_| RegistrationError::Unauthorized)?;
        let Caller::Principal(principal) = identity.caller() else {
            return Err(RegistrationError::Unauthorized);
        };
        let (_gate, mut writer) = self.registration_lock(REGISTRATION_WAIT)?;
        let tx = writer
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        scoped_address(&tx, session, instance, &self.generation)?;
        let target = format!("workspace:{}", session.0);
        let payload = format!(
            "workspace-v1:{}",
            digest(&(1u8, session, instance, workspace))?
        );
        if let Some((old, raw)) = previous_result(&tx, &principal.id.0, &target, request_key)? {
            if old != payload {
                return Err(RegistrationError::RequestKeyConflict);
            }
            return serde_json::from_str(&raw).map_err(|_| RegistrationError::Store);
        }
        let state = write_workspace(&tx, session, workspace, now)?;
        record_completed(
            &tx,
            &principal.id.0,
            &target,
            request_key,
            &payload,
            None,
            &state,
            now,
        )?;
        tx.commit()?;
        Ok(state)
    }

    pub fn session_workspace(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &InstanceRef,
    ) -> Result<WorkspaceState, RegistrationError> {
        identity
            .authorize(
                grants,
                &PrivateResource::Session(session.clone()),
                Action::Read,
            )
            .map_err(|_| RegistrationError::Unauthorized)?;
        let (_gate, writer) = self.lock()?;
        scoped_address(writer.connection(), session, instance, &self.generation)?;
        read_workspace(writer.connection(), session)
    }
}
