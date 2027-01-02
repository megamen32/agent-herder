//! Membership evidence for an explicitly enabled local-owner policy.
//! The caller must hold the pinned authority gate and validate the store before
//! using this read-only resolver. A receipt is evidence, never itself a grant.
#[path = "owner_models.rs"]
pub(super) mod models;
#[path = "owner_extensions.rs"]
pub(super) mod extensions;
#[path = "owner_policy_snapshot.rs"]
mod snapshot;

use herder::domain::address::{InstanceRef, SessionRef};
use rusqlite::{params, Connection};
use serde_json::{Map, Value, json};

/// A listing proof read failure remains fail-closed. Only fixed categories leave
/// this boundary; never log SQLite's error message, query or bound values.
fn listing_failure(error: &rusqlite::Error) -> &'static str {
    use rusqlite::ErrorCode;
    match error.sqlite_error_code() {
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => "policy_unavailable:sqlite_busy",
        Some(ErrorCode::OperationInterrupted) => "policy_unavailable:sqlite_interrupted",
        Some(ErrorCode::SystemIoFailure | ErrorCode::DiskFull | ErrorCode::CannotOpen |
            ErrorCode::DatabaseCorrupt) => "policy_unavailable:sqlite_storage",
        _ => "policy_unavailable:sqlite_query_or_schema",
    }
}

/// True only for one consistent native-create or native-registration proof.
/// Both paths retain the pinned authority, exact principal, immutable mapping
/// and sealed HumanStop checks; registration is not a native-create claim.
#[cfg(test)]
pub fn is_member(
    db: &Connection,
    principal: &str,
    instance: &InstanceRef,
    generation: &str,
    session: &SessionRef,
) -> rusqlite::Result<bool> {
    herder::application::scoped_stop::registration::is_owned_session(
        db, principal, instance, generation, session,
    )
}

/// This policy is constructed only by the explicit trusted-owner launcher.
/// It never acquires the authority gate: callers may already hold that gate.
pub struct OwnerPolicy {
    pub principal: herder::auth::identity::PrincipalId,
    pub instance: InstanceRef,
    /// Provider selected by the protected owner profile. A registration proof
    /// cannot follow an instance name that has been repointed to another harness.
    pub harness: String,
    pub generation: String,
    pub db: std::path::PathBuf,
    pub gate: std::path::PathBuf,
    /// Existing protected launcher profile; never taken from a request or guessed from the DB path.
    pub(crate) semantic_profile: Option<std::path::PathBuf>,
    pub existing_sessions: Vec<herder::application::scoped_stop::enroll::ExistingSessionApproval>,
}

/// Keep discovery compact without dropping the creation flag the panel needs.
fn summarize_capabilities(capabilities: &Value) -> (Option<usize>, Map<String, Value>) {
    let methods = capabilities.get("methods");
    let declared = methods.and_then(Value::as_array);
    let create = match methods {
        Some(_) => Some(declared.is_some_and(|methods| methods.iter().any(|v| v == "createSession"))),
        None => capabilities.get("create").and_then(Value::as_bool),
    };

    let mut projected = Map::new();
    if let Some(create) = create {
        projected.insert("create".into(), Value::Bool(create));
    }
    for key in ["browserFeatures", "controlCapabilities"] {
        if let Some(flags) = capabilities.get(key).filter(|flags| flags.is_object()) {
            projected.insert(key.into(), flags.clone());
        }
    }
    if let Some(protocol) = capabilities.get("nativeProtocol") {
        projected.insert("nativeProtocol".into(), protocol.clone());
    }
    (declared.map(Vec::len), projected)
}

impl OwnerPolicy {
    /// Inventory of this launch profile is visible only to its configured principal.
    pub(super) fn discover_instance(
        &self,
        identity: &herder::auth::identity::ConnectionIdentity,
        request: &herder::mcp::catalog::Request,
        capabilities: Option<&serde_json::Value>,
        runner: Option<&std::path::Path>,
    ) -> Option<rmcp::model::CallToolResult> {
        use herder::{
            auth::identity::Caller,
            mcp::catalog::{Discover, Request},
        };
        use rmcp::model::CallToolResult;

        let Request::Discover(discovery @ (Discover::Nodes {} | Discover::Instances { .. })) =
            request
        else {
            return None;
        };
        if !matches!(identity.caller(), Caller::Principal(p) if p.id == self.principal) {
            return Some(CallToolResult::structured_error(json!({
                "code":"unauthorized","effect":"none","message":"Use the configured owner identity to discover this instance."
            })));
        }
        let mut result = json!({"scope":"configured_owner_instance","complete":true});
        if let Discover::Instances { node_ref } = discovery {
            // Short rows only: the full capabilities blob stays behind; the
            // small control flags the panel needs remain (2026-12-27 owner wish).
            let rows = node_ref
                .as_ref()
                .is_none_or(|node| node == &self.instance.node.0)
                .then(|| {
                    let mut row = json!({"instance_ref":self.instance.instance_id,
                        "node_ref":self.instance.node.0,"harness":self.harness});
                    if let Some(capabilities) = capabilities {
                        let (methods_count, projected) = summarize_capabilities(capabilities);
                        if let Some(count) = methods_count {
                            row["methods_count"] = json!(count);
                        }
                        if !projected.is_empty() {
                            row["capabilities"] = Value::Object(projected);
                        }
                    }
                    if let Some(runner) = runner {
                        row["runner"] = json!({"executable": runner.display().to_string()});
                    }
                    row
                })
                .into_iter()
                .collect();
            result["instances"] = serde_json::Value::Array(rows);
        } else {
            result["nodes"] = json!([{"node_ref":self.instance.node.0}]);
        }
        Some(CallToolResult::structured(result))
    }

    /// The allowlist is loaded only from the protected launch profile. A
    /// retained enrollment receipt alone never grants access after removal.
    pub fn membership_source(
        &self,
        db: &Connection,
        session: &SessionRef,
    ) -> rusqlite::Result<Option<&'static str>> {
        use herder::application::scoped_stop::registration;
        // Enrollment provenance remains restricted even after allowlist removal,
        // an invalid receipt, or a contradictory public registration proof.
        if !registration::enrollment_provenance_present(
            db,
            &self.principal.0,
            &self.instance,
            session,
        )? {
            return registration::membership_source_for_harness(
                db,
                &self.principal.0,
                &self.instance,
                &self.generation,
                session,
                &self.harness,
            );
        }
        if !super::owner_enroll::profiles::profile(&self.harness).enroll
            || self.existing_sessions.is_empty()
            || registration::public_provenance_present(
                db,
                &self.principal.0,
                &self.instance,
                session,
            )?
        {
            return Ok(None);
        }
        let target =
            serde_json::to_string(&self.instance).map_err(|_| rusqlite::Error::InvalidQuery)?;
        let mut stmt = db.prepare("SELECT i.request_key,i.native_receipt,b.native_session_id,h.scope_generation FROM intents i JOIN session_bindings b ON b.session_ref=?4 JOIN humanstop_sessions h ON h.session_ref=b.session_ref JOIN lineage l ON l.session_ref=b.session_ref JOIN humanstop_authority a ON a.singleton=1 WHERE i.principal=?1 AND i.target=?2 AND i.state='confirmed' AND i.payload_hash LIKE 'owner-enroll-v1:%' AND i.native_receipt IS NOT NULL AND b.node_ref=?5 AND b.instance_id=?6 AND h.authority_generation=?3 AND a.generation=?3 AND l.creator_ref=?1 AND l.parent_ref IS NULL AND l.sender_ref='owner-explicit-existing-session' AND EXISTS(SELECT 1 FROM humanstop_scopes x WHERE x.session_ref=b.session_ref AND x.scope_ref='global') AND EXISTS(SELECT 1 FROM humanstop_scopes x WHERE x.session_ref=b.session_ref AND x.scope_ref='session:'||b.session_ref)")?;
        let rows = stmt.query_map(
            params![
                self.principal.0,
                target,
                self.generation,
                session.0,
                self.instance.node.0,
                self.instance.instance_id
            ],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            },
        )?;
        let mut count = 0;
        for row in rows {
            let (key, raw, native, scope_generation) = row?;
            if raw.len() > 65536 {
                continue;
            }
            let Ok(receipt) = serde_json::from_str::<
                herder::application::scoped_stop::enroll::EnrollmentReceipt,
            >(&raw) else {
                continue;
            };
            if receipt.request_key != key
                || receipt.session_ref != session.0
                || receipt.native_session_id != native
                || receipt.scope_generation != scope_generation
            {
                continue;
            }
            if self
                .existing_sessions
                .iter()
                .filter(|approval| receipt.matches(approval, &self.instance, &self.generation))
                .count()
                == 1
            {
                count += 1;
                if count > 1 {
                    return Ok(None);
                }
            }
        }
        Ok((count == 1).then_some("owner-explicit-existing-session"))
    }
    pub fn is_member(&self, db: &Connection, session: &SessionRef) -> rusqlite::Result<bool> {
        Ok(self.membership_source(db, session)?.is_some())
    }

    /// Only for a pinned list transaction. Rebuild after native observation.
    pub(super) fn list_grants<'a>(
        &'a self,
        db: &'a Connection,
        identity: &herder::auth::identity::ConnectionIdentity,
        instance: &InstanceRef,
    ) -> Result<
        impl Fn(&SessionRef) -> Result<Option<herder::auth::identity::Grant>, &'static str> + 'a,
        &'static str,
    > {
        use herder::auth::identity::{Action, Caller};
        if !matches!(identity.caller(), Caller::Principal(p) if p.id == self.principal)
            || instance != &self.instance
        {
            return Err("unauthorized");
        }
        // One read of the instance's receipts for the whole list. A single `is_member`
        // reads all of them, so asking it for each row costs the square of the list.
        let proofs = herder::application::scoped_stop::registration::ListingProofs::load(
            db,
            &self.principal.0,
            &self.instance,
            &self.generation,
            &self.harness,
        )
        .map_err(|error| {
            let code = listing_failure(&error);
            herder::application::log_queue::line(format!(
                "herder_owner_policy_read_failure {}",
                serde_json::json!({"owner": self.instance.instance_id, "stage": "listing_proofs", "category": code})
            ));
            code
        })?;
        Ok(move |session: &SessionRef| {
            // Enrolled sessions are few and also depend on the profile's allowlist.
            let member = if proofs.is_enrolled(session) { self.is_member(db, session) } else { proofs.member(session) }
                .map_err(|_| "scope_unavailable")?;
            Ok(member.then(|| self.member_grant(session, Action::Read)))
        })
    }

    fn member_grant(
        &self,
        session: &SessionRef,
        action: herder::auth::identity::Action,
    ) -> herder::auth::identity::Grant {
        use herder::auth::identity::{Grant, PrivateResource};
        Grant {
            principal: self.principal.clone(),
            resource: PrivateResource::Session(session.clone()),
            action,
        }
    }

    fn grant(
        &self,
        principal: &herder::auth::identity::PrincipalId,
        instance: &InstanceRef,
        session: &SessionRef,
        action: herder::auth::identity::Action,
    ) -> Result<Option<herder::auth::identity::Grant>, ()> {
        use std::os::unix::fs::MetadataExt;
        if principal != &self.principal || instance != &self.instance {
            return Ok(None);
        }
        let dbm = std::fs::symlink_metadata(&self.db).map_err(|_| ())?;
        let gm = std::fs::symlink_metadata(&self.gate).map_err(|_| ())?;
        if !dbm.is_file()
            || !gm.is_file()
            || dbm.uid() != gm.uid()
            || dbm.nlink() != 1
            || dbm.mode() & 0o077 != 0
            || gm.mode() & 0o077 != 0
        {
            return Err(());
        }
        let c = herder::store::Writer::open_read_only(&self.db).map_err(|_| ())?.into_lease();
        c.execute_batch("BEGIN").map_err(|_| ())?;
        let bound:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM humanstop_authority WHERE singleton=1 AND generation=?1 AND gate_device=?2 AND gate_inode=?3 AND database_device=?4 AND database_inode=?5)",params![self.generation,i64::try_from(gm.dev()).map_err(|_|())?,i64::try_from(gm.ino()).map_err(|_|())?,i64::try_from(dbm.dev()).map_err(|_|())?,i64::try_from(dbm.ino()).map_err(|_|())?],|r|r.get(0)).map_err(|_|())?;
        let matches = bound && self.is_member(&c, session).map_err(|_| ())?;
        let named = std::fs::symlink_metadata(&self.db).map_err(|_| ())?;
        let gate_now = std::fs::symlink_metadata(&self.gate).map_err(|_| ())?;
        if !named.is_file()
            || named.dev() != dbm.dev()
            || named.ino() != dbm.ino()
            || gate_now.dev() != gm.dev()
            || gate_now.ino() != gm.ino()
        {
            return Err(());
        }
        c.execute_batch("COMMIT").map_err(|_| ())?;
        Ok(matches.then(|| self.member_grant(session, action)))
    }


}
impl herder::application::scoped_stop::create_prompt::FreshSessionGrantPolicy for OwnerPolicy {
    fn session_write_grant(
        &self,
        p: &herder::auth::identity::PrincipalId,
        i: &InstanceRef,
        s: &SessionRef,
    ) -> Result<Option<herder::auth::identity::Grant>, ()> {
        self.grant(p, i, s, herder::auth::identity::Action::Write)
    }
    fn session_read_grant(
        &self,
        p: &herder::auth::identity::PrincipalId,
        i: &InstanceRef,
        s: &SessionRef,
    ) -> Result<Option<herder::auth::identity::Grant>, ()> {
        self.grant(p, i, s, herder::auth::identity::Action::Read)
    }

    fn session_read_grant_in_snapshot(
        &self,
        p: &herder::auth::identity::PrincipalId,
        i: &InstanceRef,
        s: &SessionRef,
        db: &Connection,
    ) -> Result<Option<herder::auth::identity::Grant>, ()> {
        self.grant_in_snapshot(p, i, s, herder::auth::identity::Action::Read, db)
    }

    fn session_write_grant_in_snapshot(
        &self,
        p: &herder::auth::identity::PrincipalId,
        i: &InstanceRef,
        s: &SessionRef,
        db: &Connection,
    ) -> Result<Option<herder::auth::identity::Grant>, ()> {
        self.grant_in_snapshot(p, i, s, herder::auth::identity::Action::Write, db)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use herder::domain::address::NodeRef;

    #[test]
    fn listing_interrupt_has_a_fixed_diagnostic() {
        let error = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_INTERRUPT),
            None,
        );
        assert_eq!(listing_failure(&error), "policy_unavailable:sqlite_interrupted");
    }

    #[test]
    fn compact_discovery_projects_create_from_the_handshake() {
        for (caps, count, expected) in [
            (
                json!({"methods":["getSession","createSession"],"deliveryModes":["queue"],
                    "nativeProtocol":"v2","controlCapabilities":{"imageInput":true},
                    "browserFeatures":{"tabs":true}}),
                Some(2),
                json!({"create":true,"nativeProtocol":"v2","controlCapabilities":{"imageInput":true},
                    "browserFeatures":{"tabs":true}}),
            ),
            (
                json!({"methods":["getSession"],"create":true}),
                Some(1),
                json!({"create":false}),
            ),
            (
                json!({"methods":null,"create":true}),
                None,
                json!({"create":false}),
            ),
            (json!({"create":true}), None, json!({"create":true})),
            (json!({}), None, json!({})),
        ] {
            let (actual_count, projected) = summarize_capabilities(&caps);
            assert_eq!(actual_count, count, "{caps}");
            assert_eq!(Value::Object(projected), expected, "{caps}");
        }
    }

    #[test]
    fn member_grants_keep_exact_principal_session_and_action() {
        use herder::auth::identity::{Action, Grant, PrincipalId, PrivateResource};
        let policy = OwnerPolicy {
            principal: PrincipalId("owner".into()),
            instance: InstanceRef {
                node: NodeRef("node".into()),
                instance_id: "instance".into(),
            },
            harness: "codex".into(),
            generation: "generation".into(),
            db: Default::default(),
            gate: Default::default(),
            semantic_profile: None,
            existing_sessions: vec![],
        };
        for (session, action) in [("first", Action::Read), ("second", Action::Write)] {
            assert_eq!(
                policy.member_grant(&SessionRef(session.into()), action),
                Grant {
                    principal: PrincipalId("owner".into()),
                    resource: PrivateResource::Session(SessionRef(session.into())),
                    action,
                }
            );
        }
    }
    pub(super) fn setup() -> (Connection, InstanceRef, SessionRef) {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE intents(principal TEXT,target TEXT,state TEXT,payload_hash TEXT,native_receipt TEXT,request_key TEXT); CREATE TABLE session_bindings(session_ref TEXT,node_ref TEXT,instance_id TEXT,native_session_id TEXT); CREATE TABLE humanstop_sessions(session_ref TEXT,authority_generation TEXT); CREATE TABLE lineage(session_ref TEXT,creator_ref TEXT,parent_ref TEXT,sender_ref TEXT); CREATE TABLE humanstop_authority(singleton INTEGER,generation TEXT); CREATE TABLE humanstop_scopes(session_ref TEXT,scope_ref TEXT); INSERT INTO humanstop_authority VALUES(1,'g'); INSERT INTO session_bindings VALUES('s','n','i','native'); INSERT INTO humanstop_sessions VALUES('s','g'); INSERT INTO lineage VALUES('s','owner',NULL,NULL); INSERT INTO humanstop_scopes VALUES('s','global'),('s','session:s');").unwrap();
        let i = InstanceRef {
            node: NodeRef("n".into()),
            instance_id: "i".into(),
        };
        let receipt = serde_json::json!({"version":1,"request_key":"k","instance":i,"native_session_id":"native","session_ref":"s","parent_ref":null});
        c.execute(
            "INSERT INTO intents VALUES(?1,?2,'admitted','create-v1:abc',?3,'k')",
            params![
                "owner",
                serde_json::to_string(&i).unwrap(),
                receipt.to_string()
            ],
        )
        .unwrap();
        (c, i, SessionRef("s".into()))
    }
    #[test]
    fn indexed_listing_matches_single_read_membership() {
        for change in [
            "SELECT 1",
            "UPDATE intents SET native_receipt=replace(native_receipt,'\"s\"','\"\\u0073\"')",
            "INSERT INTO intents SELECT * FROM intents",
            "UPDATE lineage SET sender_ref='owner-explicit-existing-session'",
            "UPDATE lineage SET creator_ref='other'",
            "DELETE FROM humanstop_scopes WHERE scope_ref='global'",
            "UPDATE humanstop_sessions SET authority_generation='other'",
            "UPDATE session_bindings SET native_session_id='changed'",
            "INSERT INTO intents SELECT principal,target,state,'owner-enroll-v1:x',native_receipt,request_key FROM intents",
        ] {
            let (db, instance, session) = setup();
            db.execute_batch(change).unwrap();
            let identity = owner();
            for harness in ["codex", "opencode", "chatgpt"] {
                let policy = policy(&instance, harness);
                let grants = policy.list_grants(&db, &identity, &instance).unwrap();
                assert_eq!(grants(&session).unwrap().is_some(), policy.is_member(&db, &session).unwrap(), "{harness}: {change}");
            }
        }
    }

    #[test]
    fn missing_listing_store_is_a_refusal_with_safe_diagnostic_not_an_empty_list() {
        let db = Connection::open_in_memory().unwrap();
        let (_, instance, _) = setup();
        let policy = policy(&instance, "opencode");
        let identity = owner();
        let code = policy.list_grants(&db, &identity, &instance).err()
            .expect("missing policy tables cannot grant reads");
        let reply = super::super::owner_reads::error(code);
        assert_eq!(reply.is_error, Some(true));
        let value = reply.structured_content.unwrap();
        assert_eq!(value["code"], serde_json::json!("policy_unavailable"));
        assert_eq!(value["effect"], serde_json::json!("none"));
        assert_eq!(value["error"], serde_json::json!("sqlite_query_or_schema"));
        assert!(value.get("sessions").is_none());
        assert!(value.get("hits").is_none());

        // An unrelated owner remains a request refusal, not a storage fault.
        let mut foreign = instance.clone();
        foreign.instance_id = "foreign-fixture".into();
        let denied = policy.list_grants(&db, &identity, &foreign).err().unwrap();
        let value = super::super::owner_reads::error(denied).structured_content.unwrap();
        assert_eq!(value["code"], serde_json::json!("unauthorized"));
        assert!(value.get("error").is_none());
    }

    #[test]
    fn busy_listing_store_refuses_read_with_distinct_safe_diagnostic() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("policy.sqlite");
        let writer = Connection::open(&path).unwrap();
        let reader = Connection::open(&path).unwrap();
        reader.busy_timeout(std::time::Duration::ZERO).unwrap();
        writer.execute_batch("CREATE TABLE intents(principal TEXT,target TEXT,state TEXT,payload_hash TEXT,native_receipt TEXT,request_key TEXT); BEGIN EXCLUSIVE;").unwrap();
        let (_, instance, _) = setup();
        let policy = policy(&instance, "opencode");
        let identity = owner();
        let code = policy.list_grants(&reader, &identity, &instance).err()
            .expect("locked policy store cannot grant reads");
        let reply = super::super::owner_reads::error(code);
        assert_eq!(reply.is_error, Some(true));
        let value = reply.structured_content.unwrap();
        assert_eq!(value["code"], serde_json::json!("policy_unavailable"));
        assert_eq!(value["effect"], serde_json::json!("none"));
        assert_eq!(value["error"], serde_json::json!("sqlite_busy"));
        writer.execute_batch("ROLLBACK").unwrap();
    }

    pub(super) fn policy(instance: &InstanceRef, harness: &str) -> OwnerPolicy {
        OwnerPolicy {
            principal: herder::auth::identity::PrincipalId("owner".into()),
            instance: instance.clone(),
            harness: harness.into(),
            generation: "g".into(),
            db: Default::default(),
            gate: Default::default(),
            semantic_profile: None,
            existing_sessions: Vec::new(),
        }
    }

    fn owner() -> herder::auth::identity::ConnectionIdentity {
        use herder::auth::identity::{Caller, ConnectionIdentity, PrincipalId, VerifiedPrincipal};
        ConnectionIdentity::new(Caller::Principal(VerifiedPrincipal { id: PrincipalId("owner".into()) }), None)
    }

    #[test]
    fn native_codex_autopilot_survives_short_discovery() {
        use herder::mcp::catalog::{Discover, Request};
        let instance = InstanceRef {
            node: herder::domain::address::NodeRef("node".into()),
            instance_id: "one".into(),
        };
        let declared = herder::adapters::codex::control::declared_capabilities();
        let reply = policy(&instance, "test-adapter")
            .discover_instance(
                &owner(),
                &Request::Discover(Discover::Instances { node_ref: None }),
                Some(&declared),
                None,
            )
            .unwrap()
            .structured_content
            .unwrap();
        let path = "/instances/0/capabilities";
        assert_eq!(
            reply
                .pointer(&format!("{path}/controlCapabilities/autopilot"))
                .and_then(serde_json::Value::as_bool),
            Some(true),
        );
        assert!(reply.pointer(&format!("{path}/stopHook")).is_none());
    }

    /// SQLite steps that granting a list of `count` sessions takes.
    fn list_steps(harness: &str, count: usize) -> usize {
        use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
        let (db, instance, _) = setup();
        db.execute_batch("CREATE INDEX b ON session_bindings(session_ref); CREATE INDEX h ON humanstop_sessions(session_ref); CREATE INDEX l ON lineage(session_ref); CREATE INDEX s ON humanstop_scopes(session_ref);").unwrap();
        for n in 1..count {
            db.execute_batch(&format!("INSERT INTO session_bindings VALUES('s{n}','n','i','native{n}'); INSERT INTO humanstop_sessions VALUES('s{n}','g'); INSERT INTO lineage VALUES('s{n}','owner',NULL,NULL); INSERT INTO humanstop_scopes VALUES('s{n}','global'),('s{n}','session:s{n}'); INSERT INTO intents SELECT principal,target,state,payload_hash,json_set(native_receipt,'$.session_ref','s{n}','$.native_session_id','native{n}','$.request_key','k{n}'),'k{n}' FROM intents WHERE request_key='k';")).unwrap();
        }
        let steps = Arc::new(AtomicUsize::new(0));
        let counter = steps.clone();
        db.progress_handler(1, Some(move || { counter.fetch_add(1, Ordering::Relaxed); false })).unwrap();
        let policy = policy(&instance, harness);
        let identity = owner();
        let grants = policy.list_grants(&db, &identity, &instance).unwrap();
        for n in 0..count {
            let session = SessionRef(if n == 0 { "s".into() } else { format!("s{n}") });
            assert!(grants(&session).unwrap().is_some(), "{harness} {session:?}");
        }
        steps.load(Ordering::Relaxed)
    }

    #[test]
    fn the_cost_of_a_list_grows_with_its_length_not_with_its_square() {
        for harness in ["codex", "opencode"] {
            let (short, long) = (list_steps(harness, 20), list_steps(harness, 80));
            assert!(long < short * 6, "{harness}: 20 sessions take {short} steps, 80 take {long}");
        }
    }

    #[test]
    fn exact_receipt_rejects_other_identity_generation_and_binding() {
        let (c, i, s) = setup();
        assert!(is_member(&c, "owner", &i, "g", &s).unwrap());
        assert!(!is_member(&c, "other", &i, "g", &s).unwrap());
        assert!(!is_member(&c, "owner", &i, "old", &s).unwrap());
        let mut other = i.clone();
        other.instance_id = "other".into();
        assert!(!is_member(&c, "owner", &other, "g", &s).unwrap());
        c.execute(
            "UPDATE session_bindings SET native_session_id='swapped'",
            [],
        )
        .unwrap();
        assert!(!is_member(&c, "owner", &i, "g", &s).unwrap());
    }

    #[test]
    fn escaped_session_reference_still_counts_as_an_exact_proof() {
        let (c, instance, _) = setup();
        let reference = SessionRef("canary-legacy".into());
        c.execute_batch(
            "UPDATE session_bindings SET session_ref='canary-legacy';
             UPDATE humanstop_sessions SET session_ref='canary-legacy';
             UPDATE lineage SET session_ref='canary-legacy';
             UPDATE humanstop_scopes SET session_ref='canary-legacy', scope_ref=CASE
                WHEN scope_ref='global' THEN scope_ref ELSE 'session:canary-legacy' END;",
        )
        .unwrap();
        let receipt = serde_json::json!({"version":1,"request_key":"k","instance":instance,
            "native_session_id":"native","session_ref":reference.0,"parent_ref":null})
        .to_string()
        .replace("canary-legacy", r"canary-\u006cegacy");
        assert!(!receipt.contains(&reference.0));
        c.execute("UPDATE intents SET native_receipt=?1", [&receipt])
            .unwrap();
        assert!(is_member(&c, "owner", &instance, "g", &reference).unwrap());
        c.execute("INSERT INTO intents SELECT * FROM intents", [])
            .unwrap();
        assert!(!is_member(&c, "owner", &instance, "g", &reference).unwrap());
    }
    #[test]
    fn imported_unscoped_and_ambiguous_receipts_are_denied() {
        let (c, i, s) = setup();
        c.execute("DELETE FROM intents", []).unwrap();
        assert!(!is_member(&c, "owner", &i, "g", &s).unwrap());
        let (c, i, s) = setup();
        c.execute("DELETE FROM humanstop_scopes WHERE scope_ref='global'", [])
            .unwrap();
        assert!(!is_member(&c, "owner", &i, "g", &s).unwrap());
        let (c, i, s) = setup();
        c.execute("INSERT INTO intents SELECT * FROM intents", [])
            .unwrap();
        assert!(!is_member(&c, "owner", &i, "g", &s).unwrap());
    }

    #[test]
    fn registration_membership_does_not_follow_a_reconfigured_harness() {
        use sha2::{Digest, Sha256};
        let (c, instance, session) = setup();
        let workspace: Option<herder::mcp::catalog::SessionWorkspace> = None;
        let payload =
            serde_json::to_vec(&(1u8, &instance, "chatgpt", "native", &workspace)).unwrap();
        let hash: String = Sha256::digest(payload)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let proof = serde_json::json!({
            "version":1,"request_key":"k","instance":instance,
            "native_session_id":"native","session_ref":session.0,
            "harness":"chatgpt","authority_generation":"g","workspace":null
        });
        c.execute(
            "UPDATE intents SET payload_hash=?1,native_receipt=?2",
            params![format!("register-v1:{hash}"), proof.to_string()],
        )
        .unwrap();
        for (harness, expected) in [("chatgpt", true), ("zai", false), ("codex", false)] {
            let policy = OwnerPolicy {
                principal: herder::auth::identity::PrincipalId("owner".into()),
                instance: instance.clone(),
                harness: harness.into(),
                generation: "g".into(),
                db: std::path::PathBuf::new(),
                gate: std::path::PathBuf::new(),
                semantic_profile: None,
                existing_sessions: Vec::new(),
            };
            assert_eq!(policy.is_member(&c, &session).unwrap(), expected);
        }
    }
    #[test]
    fn enrollment_needs_current_allowlist_and_its_distinct_receipt() {
        use herder::application::scoped_stop::enroll::{
            EnrollmentReceipt, ExistingSessionApproval,
        };
        let (c, i, s) = setup();
        let public_receipt: String = c
            .query_row("SELECT native_receipt FROM intents", [], |r| r.get(0))
            .unwrap();
        c.execute_batch("ALTER TABLE humanstop_sessions ADD COLUMN scope_generation TEXT; UPDATE lineage SET sender_ref='owner-explicit-existing-session'; UPDATE humanstop_sessions SET scope_generation='scope'; DELETE FROM intents;").unwrap();
        let approval = ExistingSessionApproval {
            request_key: "enrollment-key".into(),
            native_session_id: "native".into(),
            account_scope: "b".repeat(64),
        };
        let receipt = EnrollmentReceipt {
            version: 1,
            provenance: "owner-explicit-existing-session".into(),
            request_key: approval.request_key.clone(),
            instance: i.clone(),
            native_session_id: "native".into(),
            session_ref: s.0.clone(),
            account_scope: approval.account_scope.clone(),
            authority_generation: "g".into(),
            scope_generation: "scope".into(),
        };
        c.execute(
            "INSERT INTO intents VALUES(?1,?2,'confirmed','owner-enroll-v1:hash',?3,?4)",
            params![
                "owner",
                serde_json::to_string(&i).unwrap(),
                serde_json::to_string(&receipt).unwrap(),
                approval.request_key
            ],
        )
        .unwrap();
        let mut policy = OwnerPolicy {
            principal: herder::auth::identity::PrincipalId("owner".into()),
            instance: i.clone(),
            harness: "chatgpt".into(),
            generation: "g".into(),
            db: "/unused".into(),
            gate: "/unused".into(),
            semantic_profile: None,
            existing_sessions: vec![approval.clone()],
        };
        assert!(!is_member(&c, "owner", &i, "g", &s).unwrap());
        assert_eq!(
            policy.membership_source(&c, &s).unwrap(),
            Some("owner-explicit-existing-session")
        );
        let public_member = || {
            herder::application::scoped_stop::registration::is_owned_session_for_harness(
                &c, "owner", &i, "g", &s, "chatgpt",
            )
            .unwrap()
        };
        assert!(!public_member());
        c.execute(
            "INSERT INTO intents VALUES(?1,?2,'admitted','create-v1:hash',?3,'k')",
            params!["owner", serde_json::to_string(&i).unwrap(), public_receipt],
        )
        .unwrap();
        assert!(!policy.is_member(&c, &s).unwrap());
        policy.existing_sessions.clear();
        assert!(!public_member());
        assert!(!policy.is_member(&c, &s).unwrap());
        c.execute("UPDATE lineage SET sender_ref=NULL", []).unwrap();
        assert!(
            !public_member(),
            "retained enrollment pointer must prevent public fallback"
        );
        assert!(!policy.is_member(&c, &s).unwrap());
        c.execute(
            "UPDATE lineage SET sender_ref='owner-explicit-existing-session'",
            [],
        )
        .unwrap();
        c.execute(
            "DELETE FROM intents WHERE payload_hash LIKE 'owner-enroll-v1:%'",
            [],
        )
        .unwrap();
        assert!(
            !public_member(),
            "retained lineage marker must prevent public fallback"
        );
        policy.existing_sessions = vec![approval.clone()];
        assert!(!policy.is_member(&c, &s).unwrap());
        c.execute(
            "DELETE FROM intents WHERE payload_hash LIKE 'create-v1:%'",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO intents VALUES(?1,?2,'confirmed','owner-enroll-v1:hash',?3,?4)",
            params![
                "owner",
                serde_json::to_string(&i).unwrap(),
                serde_json::to_string(&receipt).unwrap(),
                approval.request_key
            ],
        )
        .unwrap();
        assert!(policy.is_member(&c, &s).unwrap());
        policy.harness = "zai".into();
        assert!(!policy.is_member(&c, &s).unwrap());
        policy.harness = "chatgpt".into();
        policy.existing_sessions.clear();
        assert!(!policy.is_member(&c, &s).unwrap());
        policy.existing_sessions = vec![approval.clone()];
        policy.existing_sessions[0].account_scope = "a".repeat(64);
        assert!(!policy.is_member(&c, &s).unwrap());
        policy.existing_sessions = vec![approval.clone()];
        c.execute("UPDATE intents SET state='unknown'", []).unwrap();
        assert!(!policy.is_member(&c, &s).unwrap());
        c.execute("UPDATE intents SET state='confirmed'", [])
            .unwrap();
        c.execute(
            "UPDATE humanstop_sessions SET scope_generation='swapped'",
            [],
        )
        .unwrap();
        assert!(!policy.is_member(&c, &s).unwrap());
        c.execute("UPDATE humanstop_sessions SET scope_generation='scope'", [])
            .unwrap();
        c.execute("INSERT INTO intents SELECT * FROM intents", [])
            .unwrap();
        assert!(!policy.is_member(&c, &s).unwrap());
    }
}
