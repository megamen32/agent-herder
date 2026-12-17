//! Current-turn receipts share the inbox transaction, never the sweep queue.
use super::{Inbox, available};
use sha2::{Digest, Sha256};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ActiveState {
    Pending,
    Offered,
    HookReturned,
    Expired,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ActiveInput {
    pub id: String,
    pub harness: String,
    pub session_id: String,
    pub identity: String,
    pub input_id: String,
    pub message: String,
    pub deferred_ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ActiveTurn {
    pub input: ActiveInput,
    pub created_at: u64,
    pub expires_at: u64,
    /// Storage maps this to lowercase hex in the version-one TS inbox.
    pub digest: [u8; 32],
    pub state: ActiveState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActiveError {
    Conflict,
    Budget,
}

impl ActiveTurn {
    fn matches(&self, harness: &str, session: &str, input_id: &str) -> bool {
        self.input.harness == harness
            && self.input.session_id == session
            && self.input.input_id == input_id
    }

    fn expire(&mut self) {
        self.state = ActiveState::Expired;
        self.input.message.clear();
    }
}

impl Inbox {
    pub fn expire_active(&mut self, now: u64) {
        self.active.retain_mut(|turn| {
            if turn.state == ActiveState::Pending && turn.expires_at <= now {
                turn.expire();
            }
            now.saturating_sub(turn.created_at) < 86_400_000
        });
    }

    pub fn active_receipt(
        &mut self,
        now: u64,
        harness: &str,
        session: &str,
        input_id: &str,
    ) -> Option<&ActiveTurn> {
        self.expire_active(now);
        self.active
            .iter()
            .find(|t| t.matches(harness, session, input_id))
    }

    pub fn add_active(&mut self, now: u64, input: ActiveInput) -> Result<&ActiveTurn, ActiveError> {
        self.expire_active(now);
        let digest: [u8; 32] = Sha256::digest(input.message.as_bytes()).into();
        if let Some(i) = self
            .active
            .iter()
            .position(|t| t.matches(&input.harness, &input.session_id, &input.input_id))
        {
            let old = &self.active[i];
            return if old.digest == digest {
                Ok(old)
            } else {
                Err(ActiveError::Conflict)
            };
        }
        if input.identity.is_empty()
            || input.input_id.is_empty()
            || input.message.len() > 32768
            || self.active.len() >= 512
            || self
                .active
                .iter()
                .filter(|t| {
                    t.input.session_id == input.session_id && t.state == ActiveState::Pending
                })
                .count()
                >= 64
        {
            return Err(ActiveError::Budget);
        }
        self.active.push(ActiveTurn {
            input,
            created_at: now,
            expires_at: now.saturating_add(300_000),
            digest,
            state: ActiveState::Pending,
        });
        Ok(self.active.last().unwrap())
    }

    /// `allowed` includes the final permission check against this revision.
    pub fn offer_active(
        &mut self,
        now: u64,
        harness: &str,
        session: &str,
        identity: &str,
        allowed: bool,
    ) -> Vec<ActiveInput> {
        self.expire_active(now);
        let mut offered = Vec::new();
        if !allowed || identity.is_empty() {
            return offered;
        }
        for turn in &mut self.active {
            let input = &turn.input;
            if turn.state != ActiveState::Pending
                || input.harness != harness
                || input.session_id != session
            {
                continue;
            }
            if input.identity != identity {
                turn.expire();
                continue;
            }
            // A sweep may already have claimed the regular text since this hook was staged.
            if input.deferred_ids.iter().any(|id| {
                !self
                    .messages
                    .iter()
                    .any(|m| m.session_id == session && m.id == *id && available(m.state, now))
            }) {
                turn.expire();
                continue;
            }
            turn.state = ActiveState::Offered;
            self.messages
                .retain(|m| m.session_id != session || !input.deferred_ids.contains(&m.id));
            offered.push(input.clone());
        }
        offered
    }

    pub fn discard_active(&mut self, now: u64, harness: &str, session: &str) {
        self.expire_active(now);
        for turn in &mut self.active {
            if turn.state == ActiveState::Pending
                && turn.input.session_id == session
                && turn.input.harness == harness
            {
                turn.expire();
            }
        }
    }

    pub fn acknowledge_active(&mut self, session: &str, ids: &[String]) {
        for turn in &mut self.active {
            if turn.state == ActiveState::Offered
                && turn.input.session_id == session
                && ids.contains(&turn.input.id)
            {
                turn.state = ActiveState::HookReturned;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{DeferredMessage, State};
    use super::*;

    fn input() -> ActiveInput {
        ActiveInput {
            id: "id".into(),
            harness: "codex".into(),
            session_id: "s".into(),
            identity: "turn".into(),
            input_id: "key".into(),
            message: "hi".into(),
            deferred_ids: vec![],
        }
    }

    #[test]
    fn receipt_lookup_applies_expiry_without_a_sweep() {
        let mut q = Inbox::default();
        q.add_active(123, input()).unwrap();
        let receipt = q.active_receipt(300_123, "codex", "s", "key").unwrap();
        assert_eq!(receipt.state, ActiveState::Expired);
        // Node createHash('sha256').update('hi').digest('hex'), retained after erasure.
        assert_eq!(
            receipt.digest,
            [
                0x8f, 0x43, 0x43, 0x46, 0x64, 0x8f, 0x6b, 0x96, 0xdf, 0x89, 0xdd, 0xa9, 0x01, 0xc5,
                0x17, 0x6b, 0x10, 0xa6, 0xd8, 0x39, 0x61, 0xdd, 0x3c, 0x1a, 0xc8, 0x8b, 0x59, 0xb2,
                0xdc, 0x32, 0x7a, 0xa4,
            ]
        );
        assert!(q.active_receipt(86_400_123, "codex", "s", "key").is_none());
    }

    #[test]
    fn receipts_are_scoped_and_pending_hooks_are_not_swept() {
        let mut q = Inbox::default();
        for (id, harness, session) in [
            ("one", "codex", "s"),
            ("two", "opencode", "s"),
            ("three", "codex", "other"),
        ] {
            let row = ActiveInput {
                id: id.into(),
                harness: harness.into(),
                session_id: session.into(),
                ..input()
            };
            q.add_active(0, row).unwrap();
            assert_eq!(
                q.active_receipt(0, harness, session, "key")
                    .unwrap()
                    .input
                    .id,
                id
            );
        }
        assert!(q.active_receipt(0, "codex", "s", "absent").is_none());
        assert!(q.groups(1, &["opencode", "codex"], 8).is_empty());
        assert!(q.take("s", 1).is_empty());
        q.discard_active(2, "codex", "s");
        assert_eq!(q.active[0].state, ActiveState::Expired);
        assert_eq!(q.active[1].state, ActiveState::Pending);
        assert_eq!(q.active[2].state, ActiveState::Pending);
    }

    #[test]
    fn empty_identity_or_key_cannot_create_or_offer_a_turn() {
        let mut q = Inbox::default();
        for invalid in [
            ActiveInput {
                identity: String::new(),
                ..input()
            },
            ActiveInput {
                input_id: String::new(),
                ..input()
            },
        ] {
            assert_eq!(q.add_active(0, invalid), Err(ActiveError::Budget));
        }
        q.add_active(0, input()).unwrap();
        assert!(q.offer_active(1, "codex", "s", "", true).is_empty());
        assert_eq!(q.active[0].state, ActiveState::Pending);
    }

    #[test]
    fn expiry_erases_payload_but_digest_fences_reuse_until_retention_boundary() {
        let mut q = Inbox::default();
        q.add_active(0, input()).unwrap();
        q.expire_active(299_999);
        assert_eq!(q.active[0].state, ActiveState::Pending);
        assert!(
            q.offer_active(300_000, "codex", "s", "turn", true)
                .is_empty()
        );
        let old = q.add_active(300_001, input()).unwrap();
        assert_eq!(old.state, ActiveState::Expired);
        assert!(old.input.message.is_empty());
        let other = ActiveInput {
            message: "changed".into(),
            ..input()
        };
        assert_eq!(
            q.add_active(86_399_999, other.clone()),
            Err(ActiveError::Conflict)
        );
        assert_eq!(
            q.add_active(86_400_000, other).unwrap().state,
            ActiveState::Pending
        );
    }

    #[test]
    fn denial_preserves_pending_and_new_identity_expires_it() {
        let mut q = Inbox::default();
        q.add_active(0, input()).unwrap();
        assert!(q.offer_active(1, "codex", "s", "turn", false).is_empty());
        assert_eq!(q.active[0].state, ActiveState::Pending);
        assert!(q.offer_active(2, "codex", "s", "new", true).is_empty());
        assert_eq!(q.active[0].state, ActiveState::Expired);
    }

    #[test]
    fn offer_and_consumption_are_one_change_and_cannot_race_a_claim() {
        for state in [
            State::Pending,
            State::RetryAt(1),
            State::RetryAt(2),
            State::Sending,
            State::Unknown,
            State::Admitted,
        ] {
            let mut q = Inbox::default();
            q.messages.push(DeferredMessage {
                id: "regular".into(),
                session_id: "s".into(),
                harness: None,
                message: "hi".into(),
                created_at: 0,
                task_options: None,
                state,
            });
            let linked = ActiveInput {
                deferred_ids: vec!["regular".into()],
                ..input()
            };
            q.add_active(0, linked.clone()).unwrap();
            let offered = q.offer_active(1, "codex", "s", "turn", true);
            if matches!(state, State::Pending | State::RetryAt(1)) {
                assert_eq!(offered, vec![linked]);
                assert!(q.messages.is_empty());
                assert!(q.offer_active(2, "codex", "s", "turn", true).is_empty());
                q.acknowledge_active("other", &["id".into()]);
                q.expire_active(300_000);
                assert_eq!(q.active[0].state, ActiveState::Offered);
                q.acknowledge_active("s", &["id".into()]);
                assert_eq!(q.active[0].state, ActiveState::HookReturned);
            } else {
                assert!(offered.is_empty());
                assert_eq!(q.messages[0].state, state);
            }
        }
    }

    #[test]
    fn budgets_count_bytes_pending_per_session_and_all_retained_receipts() {
        let mut q = Inbox::default();
        let large = ActiveInput {
            message: "я".repeat(16384),
            ..input()
        };
        assert_eq!(
            q.add_active(
                0,
                ActiveInput {
                    message: large.message.clone() + "x",
                    ..input()
                }
            ),
            Err(ActiveError::Budget)
        );
        q.add_active(0, large).unwrap();
        for i in 1..64 {
            q.add_active(
                0,
                ActiveInput {
                    id: i.to_string(),
                    input_id: i.to_string(),
                    ..input()
                },
            )
            .unwrap();
        }
        let next = ActiveInput {
            id: "next".into(),
            input_id: "next".into(),
            ..input()
        };
        assert_eq!(q.add_active(0, next.clone()), Err(ActiveError::Budget));
        q.discard_active(1, "codex", "s");
        assert!(q.active.iter().all(|t| t.state == ActiveState::Expired));
        q.add_active(1, next).unwrap();
        q.active.resize(512, q.active[0].clone());
        assert_eq!(
            q.add_active(
                2,
                ActiveInput {
                    session_id: "other".into(),
                    ..input()
                }
            ),
            Err(ActiveError::Budget)
        );
    }
}
