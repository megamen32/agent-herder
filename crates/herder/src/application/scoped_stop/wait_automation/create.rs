use super::*;

impl WaitAutomationApplication {
    pub async fn webhook_evidence(
        &self,
        identity: &ConnectionIdentity,
        rule_ref: &str,
        token: &str,
        event: &Value,
    ) -> Result<Option<Value>> {
        let principal = self.principal(identity)?.to_owned();
        let rule = self
            .read_rule(&principal, rule_ref)?
            .ok_or("rule_not_found")?;
        let catalog::AutomationRule::WebhookEvent {
            source,
            event: expected_event,
            token: expected_token,
            ..
        } = &rule.rule
        else {
            return Err("unsupported");
        };
        if token != expected_token {
            return Err("unauthorized");
        }
        let actual_source = event.get("source").and_then(Value::as_str).unwrap_or("");
        let actual_event = event.get("event").and_then(Value::as_str);
        if source != actual_source || expected_event.as_deref() != actual_event {
            return Err("webhook_not_applicable");
        }
        let (revision, mut state) = self.read_state(&rule)?;
        state.webhook_token = Some(token.to_owned());
        if !self.state_cas(&rule, revision, &state)? {
            return Ok(None);
        }
        Ok(Some(
            serde_json::json!({"kind":"webhook","event":event,"rule_ref":rule_ref}),
        ))
    }
    pub async fn create(
        &self,
        identity: &ConnectionIdentity,
        session_ref: String,
        original: catalog::AutomationRule,
        key: String,
    ) -> Result<Value> {
        Self::validate_request(&original, &key)?;
        Self::validate_external(&original)?;
        let principal = self.principal(identity)?.to_owned();
        let rule_ref = Self::rule_ref(&principal, &session_ref, &key);
        if let Some(existing) = self.read_rule(&principal, &rule_ref)? {
            check_retry(
                (&existing.session_ref, &existing.request_key, &existing.rule),
                (&session_ref, &key, &original),
            )?;
            self.authorized_rule(identity, &rule_ref, false)?;
            self.ensure_state(&existing)?;
            if self.read_state(&existing)?.1.phase != "confirmed" {
                self.require_automatic_continuation(&session_ref).await?;
            }
            return self.snapshot(&existing);
        }
        self.require_automatic_continuation(&session_ref).await?;
        let session = SessionRef(session_ref.clone());
        let target = match cloud_wait_session(&session_ref) {
            Some(native) => self.source.capture_cloud(identity, &session, native)?,
            None => self.source.capture(identity, &session, true)?,
        };
        let mut dependencies = Vec::new();
        let mut next_dependencies = BTreeSet::new();
        if let catalog::AutomationRule::SessionCompletion {
            dependencies: refs, ..
        } = &original
        {
            for reference in refs {
                let source = self
                    .registry
                    .by_session(identity, &SessionRef(reference.clone()))?;
                let mut proof = source.capture(identity, &SessionRef(reference.clone()), false)?;
                proof.native_turn = Some(
                    source
                        .turn(&proof)
                        .await?
                        .ok_or("completion_identity_unavailable")?,
                );
                resume_after::check_turn(&original, &proof)?;
                if resume_after::wait_for_next(&original, &proof) {
                    next_dependencies.insert(proof.session_ref.clone());
                }
                dependencies.push(proof);
            }
        }
        let mut sources = vec![self.registry.for_proof(identity, &target, true)?];
        for proof in &dependencies {
            sources.push(self.registry.for_proof(identity, proof, false)?);
        }
        // The complete configured graph is fenced for cycle admission. Native
        // reads above never hold these authority locks.
        let mut locked = wait_sources::lock_sources(if dependencies.is_empty() {
            sources.clone()
        } else {
            self.registry.all_sources()?
        })?;
        for (source, proof) in sources
            .iter()
            .zip(std::iter::once(&target).chain(&dependencies))
        {
            source.validate_locked(proof, &wait_sources::locked_for(&mut locked, proof)?.writer)?;
        }
        if let catalog::AutomationRule::SessionCompletion {
            dependencies: refs, ..
        } = &original
        {
            reject_cycle(&locked, &principal, &session_ref, refs)?;
        }
        let parent = wait_sources::locked_for(&mut locked, &target)?;
        // Concurrent duplicate admission returns the original due time and turn
        // identities; newly captured data is never substituted on retry.
        let saved = parent
            .writer
            .get_setting(&Self::scope(&principal), &Self::rule_key(&rule_ref))
            .map_err(|_| "store_unavailable")?;
        let admitted = if let Some(raw) = saved {
            let saved = Self::decode_rule(&raw, &principal, Some(&rule_ref))?;
            check_retry(
                (&saved.session_ref, &saved.request_key, &saved.rule),
                (&session_ref, &key, &original),
            )?;
            saved
        } else {
            let migration = self
                .authority
                .migration_for_address(parent.writer.connection(), &target.owner.address(), &key)
                .map_err(|_| "legacy_migration_unavailable")?;
            if migration.blocked {
                return Err("legacy_migration_quarantined");
            }
            let now = now_ms()?;
            let mut baseline = None;
            let due = match &original {
                catalog::AutomationRule::Timer { trigger, .. } => Some(deadline(now, trigger)?),
                _ => None,
            };
            if let Some(observation) = self.initial_observation(&original).await? {
                baseline = Some(observation);
            }
            let due = match due {
                Some(due) => Some(due),
                None => match &original {
                    catalog::AutomationRule::CronSchedule {
                        expression,
                        timezone,
                        ..
                    } => Some(next_cron_fire(now, expression, timezone)?),
                    _ => None,
                },
            };
            if let Some(due) = due {
                utc_millis(due)?;
            }
            let rule = WaitRule {
                version: 1,
                rule_ref,
                principal,
                session_ref,
                request_key: key,
                rule: original,
                created_at: utc_millis(now)?,
                due_unix_ms: due,
                baseline,
                target,
                dependencies,
                next_dependencies,
            };
            let admission = parent
                .writer
                .put_setting_once(
                    &Self::scope(&rule.principal),
                    &Self::rule_key(&rule.rule_ref),
                    &serde_json::to_string(&rule).map_err(|_| "invalid_request")?,
                    &rule.created_at,
                )
                .map_err(|_| "store_unavailable")?;
            if admission == SettingAdmission::Conflict {
                return Err("idempotency_conflict");
            }
            rule
        };
        Self::ensure_state_locked(&mut parent.writer, &admitted)?;
        drop(locked);
        self.snapshot(&admitted)
    }
    pub(super) fn proof_sources(
        &self,
        identity: &ConnectionIdentity,
        rule: &WaitRule,
    ) -> Result<Vec<Arc<DependencySource>>> {
        rule.all_proofs()
            .enumerate()
            .map(|(i, p)| self.registry.for_proof(identity, p, i == 0))
            .collect()
    }
    pub(super) fn validate_proofs(
        &self,
        identity: &ConnectionIdentity,
        rule: &WaitRule,
    ) -> Result<Vec<wait_sources::LockedSource>> {
        let sources = self.proof_sources(identity, rule)?;
        let mut locked = wait_sources::lock_sources(sources.clone())?;
        for (source, proof) in sources.iter().zip(rule.all_proofs()) {
            source.validate_locked(proof, &wait_sources::locked_for(&mut locked, proof)?.writer)?;
        }
        Ok(locked)
    }
}
