use super::*;
use std::collections::{HashMap, HashSet};

#[test]
fn verified_source_requires_one_matching_proof() {
    let instance = InstanceRef {
        node: crate::domain::address::NodeRef("node".into()),
        instance_id: "profile".into(),
    };
    let session = SessionRef("session".into());
    let mut receipt = serde_json::json!({
        "version":1, "request_key":"key", "instance":instance,
        "native_session_id":"native", "session_ref":"session"
    });
    let row = |raw: &serde_json::Value, payload: &str| {
        (
            "key".to_owned(),
            raw.to_string(),
            "native".to_owned(),
            payload.to_owned(),
        )
    };
    let create = row(&receipt, "create-v1:hash");
    let mut pinned = receipt.clone();
    pinned["harness"] = "unlisted-fixture".into();
    let mut child = receipt.clone();
    child["native_parent"] = "session:room".into();
    child["native_input"] = "root-message".into();
    receipt["harness"] = "codex".into();
    receipt["authority_generation"] = "g".into();
    let hash = registration_payload(&instance, "codex", "native", None).unwrap();
    let register = row(&receipt, &format!("register-v1:{hash}"));
    for (rows, generation, harness, expected) in [
        (vec![row(&child, "create-v1:hash")], "g", "chatgpt", Some("verified_fresh_root_receipt")),
        (
            vec![create.clone()],
            "g",
            "codex",
            Some("verified_fresh_root_receipt"),
        ),
        (
            vec![register.clone()],
            "g",
            "codex",
            Some("verified_native_registration"),
        ),
        (vec![row(&pinned, "create-v1:hash")], "g", "unlisted-fixture", Some("verified_fresh_root_receipt")),
        (vec![row(&pinned, "create-v1:hash")], "g", "codex", None),
        (vec![create.clone()], "g", "unlisted-fixture", None),
        (vec![create, register.clone()], "g", "opencode", None),
        (vec![register.clone()], "g", "opencode", None),
        (vec![register], "other", "codex", None),
        (vec![row(&receipt, "register-v1:wrong")], "g", "codex", None),
    ] {
        assert_eq!(
            verified_source(
                rows.into_iter().map(Ok),
                &instance,
                generation,
                &session,
                Some(harness)
            )
            .unwrap(),
            expected
        );
    }
    assert!(matches!(
        verified_source(
            [Err(rusqlite::Error::InvalidQuery)],
            &instance,
            "g",
            &session,
            None
        ),
        Err(rusqlite::Error::InvalidQuery)
    ));
}

pub(super) use super::super::create_recovery::Receipt as CreateProof;

/// A request-local index, tied to the same pinned read transaction as the bindings.
pub(crate) struct ListingProofs<'a> {
    db: &'a Connection,
    principal: &'a str,
    instance: &'a InstanceRef,
    generation: &'a str,
    harness: &'a str,
    enrolled: HashSet<String>,
    receipts: HashMap<String, Vec<(String, String, String)>>,
}

impl<'a> ListingProofs<'a> {
    pub(crate) fn load(
        db: &'a Connection,
        principal: &'a str,
        instance: &'a InstanceRef,
        generation: &'a str,
        harness: &'a str,
    ) -> rusqlite::Result<Self> {
        let target = serde_json::to_string(instance).map_err(|_| rusqlite::Error::InvalidQuery)?;
        let mut stmt = db.prepare(
            "SELECT request_key,native_receipt,payload_hash,payload_hash LIKE 'owner-enroll-v1:%'
            FROM intents WHERE principal=?1 AND target=?2 AND native_receipt IS NOT NULL AND
            (payload_hash LIKE 'owner-enroll-v1:%' OR (state IN ('admitted','confirmed') AND
            (payload_hash LIKE 'create-v1:%' OR payload_hash LIKE 'register-v1:%')))",
        )?;
        let mut rows = stmt.query(params![principal, target])?;
        let mut index = Self {
            db,
            principal,
            instance,
            generation,
            harness,
            enrolled: HashSet::new(),
            receipts: HashMap::new(),
        };
        while let Some(row) = rows.next()? {
            let raw: String = row.get(1)?;
            let enrollment: bool = row.get(3)?;
            if raw.len() > 65536 {
                if enrollment {
                    return Err(rusqlite::Error::InvalidQuery);
                }
                continue;
            }
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) else {
                continue;
            };
            let Some(reference) = value["session_ref"].as_str() else {
                continue;
            };
            if enrollment {
                index.enrolled.insert(reference.to_owned());
            } else {
                index
                    .receipts
                    .entry(reference.to_owned())
                    .or_default()
                    .push((row.get(0)?, raw, row.get(2)?));
            }
        }
        Ok(index)
    }

    /// Named by a receipt of the separate enrollment path.
    pub(crate) fn is_enrolled(&self, session: &SessionRef) -> bool {
        self.enrolled.contains(&session.0)
    }

    pub(crate) fn member(&self, session: &SessionRef) -> rusqlite::Result<bool> {
        let Some(proofs) = self.receipts.get(&session.0) else {
            return Ok(false);
        };
        if self.enrolled.contains(&session.0)
            || !registration_harness(self.harness)
            || [
                self.principal,
                self.generation,
                &session.0,
                &self.instance.node.0,
                &self.instance.instance_id,
            ]
            .iter()
            .any(|s| !valid(s))
        {
            return Ok(false);
        }
        let native: Option<String> = self.db.prepare_cached("SELECT b.native_session_id FROM session_bindings b
            JOIN humanstop_sessions h ON h.session_ref=b.session_ref JOIN lineage l ON l.session_ref=b.session_ref
            JOIN humanstop_authority a ON a.singleton=1 WHERE b.session_ref=?1 AND b.node_ref=?2 AND b.instance_id=?3
            AND h.authority_generation=?4 AND a.generation=?4 AND l.creator_ref=?5 AND l.parent_ref IS NULL
            AND l.sender_ref IS NOT 'owner-explicit-existing-session'
            AND EXISTS(SELECT 1 FROM humanstop_scopes x WHERE x.session_ref=b.session_ref AND x.scope_ref='global')
            AND EXISTS(SELECT 1 FROM humanstop_scopes x WHERE x.session_ref=b.session_ref AND x.scope_ref='session:'||b.session_ref)")?
            .query_row(params![session.0,self.instance.node.0,self.instance.instance_id,self.generation,self.principal],|r|r.get(0)).optional()?;
        let Some(native) = native else {
            return Ok(false);
        };
        let rows = proofs.iter().map(|(key, raw, payload)| {
            Ok((key.clone(), raw.clone(), native.clone(), payload.clone()))
        });
        Ok(verified_source(
            rows,
            self.instance,
            self.generation,
            session,
            Some(self.harness),
        )?
        .is_some())
    }
}
