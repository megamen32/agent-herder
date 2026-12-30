use super::*;

pub(super) struct Issuer(pub(super) String);
impl SessionRefIssuer for Issuer {
    fn issue(&self) -> Result<SessionRef, RegistryUnavailable> {
        Ok(SessionRef(self.0.clone()))
    }
}
impl ScopeGenerationIssuer for Issuer {
    fn issue(&self) -> Result<String, ()> {
        Ok(format!("scope-{}", self.0))
    }
}
pub(super) struct Creator(pub(super) SessionAddress);
impl BoundedFreshRootCreate for Creator {
    fn instance(&self) -> &InstanceRef {
        &self.0.instance
    }
    fn create_root_bounded(&self, _: &str, _: &str) -> Result<SessionAddress, SubmitError> {
        Ok(self.0.clone())
    }
}
pub(super) struct Policy {
    pub(super) instance: InstanceRef,
    pub(super) session: String,
    pub(super) revoked: AtomicBool,
}
impl FreshSessionGrantPolicy for Policy {
    fn session_read_grant(
        &self,
        p: &PrincipalId,
        i: &InstanceRef,
        s: &SessionRef,
    ) -> Result<Option<Grant>, ()> {
        Ok((p.0 == "alice"
            && i == &self.instance
            && s.0 == self.session
            && !self.revoked.load(Ordering::SeqCst))
        .then(|| Grant {
            principal: p.clone(),
            resource: PrivateResource::Session(s.clone()),
            action: Action::Read,
        }))
    }
    fn session_write_grant(
        &self,
        p: &PrincipalId,
        i: &InstanceRef,
        s: &SessionRef,
    ) -> Result<Option<Grant>, ()> {
        Ok(self.session_read_grant(p, i, s)?.map(|mut g| {
            g.action = Action::Write;
            g
        }))
    }
}
pub(super) struct Native {
    pub(super) address: SessionAddress,
    pub(super) turn: Mutex<Option<NativeTurn>>,
    pub(super) reads: AtomicUsize,
    pub(super) submits: AtomicUsize,
    pub(super) lost_ack: AtomicBool,
    pub(super) reject_submit: AtomicBool,
    pub(super) receipt_ready: AtomicBool,
    pub(super) last_key: Mutex<Option<String>>,
    pub(super) must_hold_gates: Mutex<Vec<PathBuf>>,
    /// Gates that must be free whenever native history is read.
    pub(super) must_not_hold_gates: Mutex<Vec<PathBuf>>,
    pub(super) history_reads: AtomicUsize,
}
impl Native {
    pub(super) fn set(&self, id: &str, status: NativeTurnStatus) {
        *self.turn.lock().unwrap() = Some(NativeTurn {
            turn_id: id.into(),
            completed_at_ms: None,
            status,
            failure: None,
            last_assistant: None,
        });
    }
}
impl NativeTurnReader for Native {
    fn observed_turn(
        &self,
        target: &SessionAddress,
        turn_id: &str,
    ) -> Result<Option<NativeTurn>, ReadError> {
        if self.must_not_hold_gates.lock().unwrap().is_empty() {
            return self
                .current_turn(target)
                .map(|turn| turn.filter(|t| t.turn_id == turn_id));
        }
        for gate in self.must_not_hold_gates.lock().unwrap().iter() {
            let m = fs::metadata(gate).unwrap();
            assert!(
                acquire_pinned(gate, m.dev(), m.ino()).is_ok(),
                "native history must be read outside the write gate"
            );
        }
        self.history_reads.fetch_add(1, Ordering::SeqCst);
        assert_eq!(target, &self.address);
        Ok(Some(NativeTurn {
            turn_id: turn_id.into(),
            completed_at_ms: None,
            status: NativeTurnStatus::Completed,
            failure: None,
            last_assistant: Some("done".into()),
        }))
    }
    fn current_turn(&self, target: &SessionAddress) -> Result<Option<NativeTurn>, ReadError> {
        assert_eq!(target, &self.address);
        self.reads.fetch_add(1, Ordering::SeqCst);
        Ok(self.turn.lock().unwrap().clone())
    }
}
impl NativeSessionReader for Native {
    async fn snapshot(&self, target: &SessionAddress) -> Result<SessionSnapshot, ReadError> {
        Ok(SessionSnapshot {
            address: target.clone(),
            human_stop: false,
            activity: SessionActivity::Idle,
            capabilities: vec![Capability {
                name: "deliver.start".into(),
                version: CapabilityVersion {
                    adapter_version: "fixture".into(),
                    capability_version: "1".into(),
                },
                supported: Support::Supported,
                available: Availability::Available,
                authorized: Authorization::Authorized,
            }],
        })
    }
    async fn reconcile(&self, receipt: &NativeReceipt) -> Result<Observation, ReadError> {
        Ok(if self.receipt_ready.load(Ordering::SeqCst) {
            Observation::Confirmed {
                receipt: receipt.clone(),
            }
        } else {
            Observation::Pending {
                receipt: receipt.clone(),
            }
        })
    }
    async fn recover_admission(
        &self,
        target: &SessionAddress,
        key: &RequestKey,
    ) -> Result<Option<NativeReceipt>, ReadError> {
        assert_eq!(target, &self.address);
        Ok((self.receipt_ready.load(Ordering::SeqCst)
            && self.last_key.lock().unwrap().as_deref() == Some(&key.0))
        .then(|| NativeReceipt {
            target: target.clone(),
            native_id: "exact-wake-receipt".into(),
        }))
    }
}
impl BoundedNativeHandoff for Native {
    fn submit_bounded(
        &self,
        plan: DispatchPlan,
        _: &str,
        key: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        for gate in self.must_hold_gates.lock().unwrap().iter() {
            let m = fs::metadata(gate).unwrap();
            assert!(
                matches!(acquire_pinned(gate,m.dev(),m.ino()),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock),
                "dependency gate must cover native handoff"
            );
        }
        assert_eq!(plan.target, self.address);
        self.submits.fetch_add(1, Ordering::SeqCst);
        *self.last_key.lock().unwrap() = Some(key.0.clone());
        if self.reject_submit.load(Ordering::SeqCst) {
            return Err(SubmitError::DefinitelyNotSent {
                reason: "fixture admission refused".into(),
            });
        }
        if self.lost_ack.load(Ordering::SeqCst) {
            return Err(SubmitError::OutcomeUnknown {
                receipt: None,
                reason: "lost fixture ACK".into(),
            });
        }
        Ok(Admission::from(NativeReceipt {
            target: plan.target,
            native_id: format!("fixture-{}", key.0),
        }))
    }
}
