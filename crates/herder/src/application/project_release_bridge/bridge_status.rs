use super::acquire_decide::{self, Decision, Observation};
use super::*;

impl Bridge {
    pub(crate) fn status(&self, mapping: &ProjectMapping) -> Result<Value> {
        let dir = self.resource_dir(mapping)?;
        let path = dir.join("compat.lock");
        loop {
            let reader = existing_private_lock(&path).map_err(unavailable)?;
            if let Some(file) = &reader {
                file.lock_shared().map_err(unavailable)?;
            }
            let snapshot = self.read_status(mapping, &dir)?;
            // If the first writer appeared during an unlocked read, take its
            // lock and read again. A status probe never creates lock files.
            if reader.is_some() || !path.try_exists().map_err(unavailable)? {
                return Ok(snapshot);
            }
        }
    }

    pub(crate) fn read_status(&self, mapping: &ProjectMapping, dir: &Path) -> Result<Value> {
        let counter = self.counter(mapping, dir)?;
        let current = claim::read_current(&self.authority, &mapping.resource_ref, AUTH)
            .map_err(unavailable)?;
        let now = claim::now_seconds().map_err(unavailable)?;
        let binding = claim::read_execution_binding(&self.authority, &mapping.resource_ref, AUTH)
            .map_err(unavailable)?;
        let unresolved = binding
            .as_ref()
            .is_some_and(|b| b.resolved_receipt.is_none());
        let stale_unknown = unresolved && self.stale_binding_recoverable(mapping)?;
        let occupied = self.occupancy(mapping)?;
        let live = current
            .as_ref()
            .is_some_and(|c| claim::ensure_live_at(c, now).is_ok());
        let effective = if live || occupied {
            current.as_ref()
        } else {
            None
        };
        let lease = effective
            .and_then(|c| self.lease(mapping, c).ok())
            .unwrap_or(Value::Null);
        let remaining = effective
            .map(|c| remaining_seconds(c, now))
            .transpose()?
            .unwrap_or(0);
        let contact = lease
            .get("owner")
            .map(|owner| {
                json!({"tool":"SendMessage","hostId":owner["hostId"],
            "harness":owner["harness"],"sessionId":owner["nativeSessionId"]})
            })
            .unwrap_or(Value::Null);
        let canonical_busy = (effective.is_some() || occupied) && lease.is_null();
        let migration =
            crate::ownership::migration_hold::read(&self.authority, &mapping.resource_ref, AUTH)
                .map_err(unavailable)?;
        let current_claim = if canonical_busy {
            effective.map(public_claim).unwrap_or(Value::Null)
        } else {
            Value::Null
        };
        Ok(
            json!({"lease":lease,"remainingSeconds":remaining,"nextFence":counter.next_fence,
            "deploymentInProgress":occupied,"occupancyState":if stale_unknown {"stale_unknown"} else if unresolved {"unknown"} else if occupied {"active"} else {"free"},
            "reconcileRequired":unresolved,"contact":contact,"resourceRef":mapping.resource_ref,
            "revision":mapping.revision,"canonicalBusy":canonical_busy,"currentClaim":current_claim,"migrationQuarantine":migration}),
        )
    }
    // A request through a singleton alias of a shared resource must observe
    // the same reservations as a request through its multi-target project.
    pub(crate) fn peer_dirs(&self, mapping: &ProjectMapping) -> Result<Vec<PathBuf>> {
        if self.config.version == 1 {
            return Ok(Vec::new());
        }
        let projects: HashSet<_> = self
            .config
            .mappings
            .iter()
            .filter(|m| m.resource_ref == mapping.resource_ref)
            .map(|m| &m.project)
            .collect();
        let mut seen = HashSet::new();
        self.config
            .mappings
            .iter()
            .filter(|m| {
                m.resource_ref != mapping.resource_ref
                    && projects.contains(&m.project)
                    && seen.insert(&m.resource_ref)
            })
            .map(|m| self.resource_dir(m))
            .collect()
    }

    pub(crate) fn queue_action(
        &self,
        mapping: &ProjectMapping,
        op: super::super::lease_queue::Operation,
    ) -> Result<Value> {
        Ok(super::super::lease_queue::apply(
            &super::super::lease_queue::directory(),
            &mapping.resource_ref.0,
            op,
            claim::now_seconds().map_err(unavailable)?,
        ))
    }
    pub(crate) fn acquire_queued(
        &self,
        mapping: &ProjectMapping,
        request: &BridgeRequest,
    ) -> Result<Value> {
        use super::super::lease_queue::{self, Entry, Operation};
        let owner = request.owner.as_ref().ok_or_else(invalid)?;
        owner.validate()?;
        self.require_live_owner_process(owner)?;
        let duration = ttl(request.ttl_seconds)?;
        let token = match &request.token {
            Some(token) => checked_token(token)?,
            None => hex(&random_bytes::<32>().map_err(unavailable)?),
        };
        let mut request = request.clone();
        request.token = Some(token.clone());
        let id = token_claim_id(&token)?;
        let now = claim::now_seconds().map_err(unavailable)?;
        let entry = Entry::for_owner(owner, id, duration, now);
        let mut error = None;
        let response = lease_queue::apply_with(
            &lease_queue::directory(),
            &mapping.resource_ref.0,
            Operation::Acquire(entry),
            now,
            |position| {
                if release_decide::queue_callback(position["status"] == "queued", false)
                    == release_decide::QueueCallbackDecision::Wait
                {
                    position["acquired"] = json!(false);
                    position["lease"] = Value::Null;
                    position["remainingSeconds"] = json!(0);
                    return true;
                }
                match self.acquire(mapping, &request) {
                    Ok(mut native) => {
                        let decision =
                            release_decide::queue_callback(false, native["acquired"] == true);
                        if decision == release_decide::QueueCallbackDecision::Granted {
                            for key in ["status", "position", "ahead", "queue_id"] {
                                native[key] = position[key].clone();
                            }
                        }
                        *position = native;
                        decision == release_decide::QueueCallbackDecision::Granted
                    }
                    Err(e) => {
                        error = Some(e);
                        release_decide::queue_callback(false, false)
                            == release_decide::QueueCallbackDecision::Granted
                    }
                }
            },
        );
        match error {
            Some(e) => Err(e),
            None => Ok(response),
        }
    }
    pub(crate) fn acquire(
        &self,
        mapping: &ProjectMapping,
        request: &BridgeRequest,
    ) -> Result<Value> {
        let owner = request.owner.clone().ok_or_else(invalid)?;
        owner.validate()?;
        self.require_live_owner_process(&owner)?;
        let duration = ttl(request.ttl_seconds)?;
        let token = match &request.token {
            Some(v) => checked_token(v)?,
            None => hex(&random_bytes::<32>().map_err(unavailable)?),
        };
        let nonce = token_claim_id(&token)?;
        // A lost-ACK retry may still recover its owner after the repository
        // moved. A fresh acquisition needs the configured project to exist.
        if claim::read_by_claim_id(&self.authority, &mapping.resource_ref, AUTH, &nonce)
            .map_err(unavailable)?
            .is_none()
        {
            project_identity(&mapping.project, true)
                .map_err(|_| BridgeError("project_unavailable"))?;
        }

        let payload = AcquirePayload {
            project: mapping.project.clone(),
            resource_ref: mapping.resource_ref.clone(),
            revision: mapping.revision,
            owner,
            ttl_seconds: duration,
            deployment_target: mapping.deployment_target.clone(),
        };
        let dir = self.resource_dir(mapping)?;
        let peers = self.peer_dirs(mapping)?;
        let name = format!("{nonce}.json");
        // Serialize only the participating resources, in a consistent order.
        // Singleton projects retain their ordinary one-resource admission.
        let mut dirs: Vec<_> = std::iter::once(&dir).chain(&peers).collect();
        dirs.sort_unstable();
        let _locks = dirs
            .into_iter()
            .map(|d| compat_lock(d))
            .collect::<io::Result<Vec<_>>>()
            .map_err(unavailable)?;
        // Negative reservations keep a secondary nonce off its former siblings
        // after config rollback. They cannot grant ownership or consume a fence.
        if entry_exists(&dir.join("compat-excluded-nonces").join(&name))?
            || peer_intent_exists(&peers, &name)?
        {
            return Err(BridgeError("idempotency_conflict"));
        }
        let intent_dir = dir.join("compat-intents");
        let path = intent_dir.join(&name);
        let intent = match read_private::<AcquireIntent>(&path, false) {
            Ok(intent) => {
                acquire_decide::decide(Observation::Recorded(&intent), &nonce, &payload)?;
                intent
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let now = claim::now_seconds().map_err(unavailable)?;
                // A busy owner is authoritative. Do not reserve tokens/fences for
                // requests that have no chance to acquire the resource.
                let current = claim::read_current(&self.authority, &mapping.resource_ref, AUTH)
                    .map_err(unavailable)?;
                let live = current
                    .as_ref()
                    .is_some_and(|claim| claim::ensure_live_at(claim, now).is_ok());
                let occupied = !live && self.occupancy(mapping)?;
                match acquire_decide::decide(
                    Observation::Admission {
                        live,
                        occupied,
                        has_claim: current.is_some(),
                    },
                    &nonce,
                    &payload,
                )? {
                    Decision::Busy => return self.busy(mapping, current.as_ref(), now),
                    Decision::Quarantine => {
                        self.quarantine_stale_binding(mapping)?;
                    }
                    Decision::ReadFence => {}
                    _ => unreachable!("admission decision"),
                }
                let mut counter = self.counter(mapping, &dir)?;
                let Decision::Issue(fence) = acquire_decide::decide(
                    Observation::Fence(counter.next_fence),
                    &nonce,
                    &payload,
                )?
                else {
                    unreachable!("fence decision");
                };
                // Write the exclusions before the issuing intent. After a crash
                // its own issuer can retry, while siblings still fail closed.
                for peer in &peers {
                    let excluded = peer.join("compat-excluded-nonces");
                    create_private_directory(&excluded).map_err(unavailable)?;
                    atomic_json(&excluded.join(&name), &true).map_err(unavailable)?;
                    File::open(peer)
                        .and_then(|dir| dir.sync_all())
                        .map_err(unavailable)?;
                }
                create_private_directory(&intent_dir).map_err(unavailable)?;
                counter.next_fence += 1;
                // A crash can consume a fence, but cannot reuse one.
                atomic_json(&dir.join("compat-fence.json"), &counter).map_err(unavailable)?;
                let intent = acquire_decide::new_intent(&nonce, &payload, fence, now, duration)?;
                atomic_json(&path, &intent).map_err(unavailable)?;
                intent
            }
            Err(e) => return Err(unavailable(e)),
        };
        acquire_decide::validate_intent(&intent)?;
        let purpose = CompatPurpose {
            schema: "herder.project-release.v1".into(),
            seal_id: self.config.seal_id.clone(),
            project: intent.payload.project.clone(),
            owner: intent.payload.owner.clone(),
            fence: intent.fence,
            revision: mapping.revision,
            ttl_seconds: intent.payload.ttl_seconds,
            deployment_target: intent.payload.deployment_target.clone(),
        };
        let requested = ResourceClaim {
            resource_ref: mapping.resource_ref.clone(),
            principal_ref: self.config.principal_ref.clone(),
            session_ref: Some(SessionRef(format!(
                "{}:{}:{}",
                purpose.owner.host_id, purpose.owner.harness, purpose.owner.native_session_id
            ))),
            claim_id: nonce.clone(),
            purpose: serde_json::to_string(&purpose).map_err(|_| config_error())?,
            acquired_at: format!("unix-seconds:{}", intent.acquired_at_seconds),
            expires_at: Some(format!("unix-seconds:{}", intent.expires_at_seconds)),
        };
        match claim::claim_recovering_intent(
            &self.authority,
            &mapping.resource_ref,
            AUTH,
            requested,
        )
        .map_err(claim_error)?
        {
            ClaimOutcome::Acquired | ClaimOutcome::AlreadyOwned => {
                let current = claim::read_live_by_claim_id(
                    &self.authority,
                    &mapping.resource_ref,
                    AUTH,
                    &nonce,
                )
                .map_err(claim_error)?
                .ok_or_else(proof_error)?;
                Ok(json!({"acquired":true,"lease":self.lease(mapping,&current)?,"token":token}))
            }
            ClaimOutcome::Busy => {
                let current = claim::read_current(&self.authority, &mapping.resource_ref, AUTH)
                    .map_err(unavailable)?;
                self.busy(
                    mapping,
                    current.as_ref(),
                    claim::now_seconds().map_err(unavailable)?,
                )
            }
        }
    }
}
