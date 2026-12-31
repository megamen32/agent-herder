use super::*;

// SQLite takes the first duplicate key, serde_json::Value the last. Keep
// ambiguous and oversized rows for the original Rust checks under ''.
macro_rules! receipt_session {
    () => {
        "CASE WHEN length(CAST(native_receipt AS BLOB)) > 65536 THEN ''
              WHEN json_valid(native_receipt) THEN
                CASE WHEN json_type(json_remove(native_receipt,'$.session_ref'),'$.session_ref') IS NOT NULL THEN ''
                     ELSE json_extract(native_receipt,'$.session_ref') END END"
    };
}

// Older validators exclude names matching LIKE 'sqlite_%' (one wildcard
// character after sqlite). Keep this optional accelerator outside the fence.
pub(crate) fn index_receipts(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(concat!(
        "CREATE INDEX IF NOT EXISTS sqliteHerder_receipt_session ON intents(principal,target,",
        receipt_session!(), ") WHERE native_receipt IS NOT NULL;
        CREATE INDEX IF NOT EXISTS sqliteHerder_intent_target ON intents(target,updated_at);
        CREATE INDEX IF NOT EXISTS sqliteHerder_recent_unknown ON intents(principal,created_at DESC)
            WHERE state IN ('admitted','unknown')"
    ))
}

impl ScopedAuthority {
    pub(crate) fn start_receipt_index(self) {
        let _ = std::thread::Builder::new().name("receipt-index".into()).spawn(move || {
            if self.lock_bounded(REGISTRATION_WAIT).and_then(|(_guard, writer)| {
                index_receipts(writer.connection())
                    .and_then(|()| crate::application::completion::index_outbox(writer.connection()))
                    .map_err(|_| GateError::Store)
            }).is_err() {
                crate::application::log_queue::line("authority: receipt or outbox index unavailable");
            }
        });
    }
}

/// Exact owner membership is backed by one canonical proof under the current
/// authority. Re-registration request receipts never count as extra proofs.
/// The caller must validate the store and hold its existing pinned gate/read
/// transaction, just as the pre-registration owner membership implementation.
pub fn is_owned_session(
    db: &Connection,
    principal: &str,
    instance: &InstanceRef,
    generation: &str,
    session: &SessionRef,
) -> rusqlite::Result<bool> {
    Ok(membership_source(db, principal, instance, generation, session)?.is_some())
}

/// Live owner composition must also pin the provider. Reusing an instance ID
/// for another harness cannot adopt the first provider's registered sessions.
pub fn is_owned_session_for_harness(
    db: &Connection,
    principal: &str,
    instance: &InstanceRef,
    generation: &str,
    session: &SessionRef,
    harness: &str,
) -> rusqlite::Result<bool> {
    Ok(
        membership_source_for_harness(db, principal, instance, generation, session, harness)?
            .is_some(),
    )
}

/// `verified_native_registration` does not establish native parent ancestry.
/// This shares all membership validation with delivery grant issuance.
pub fn membership_source(
    db: &Connection,
    principal: &str,
    instance: &InstanceRef,
    generation: &str,
    session: &SessionRef,
) -> rusqlite::Result<Option<&'static str>> {
    membership_source_inner(db, principal, instance, generation, session, None)
}

pub fn extra_harness_kind(kind: &str) -> bool {
    crate::adapters::profiles::profile(kind).extra_registration
}

pub(super) fn registration_harness(kind: &str) -> bool {
    let profile = crate::adapters::profiles::profile(kind);
    profile.extra_registration || profile.registration
}

pub fn membership_source_for_harness(
    db: &Connection,
    principal: &str,
    instance: &InstanceRef,
    generation: &str,
    session: &SessionRef,
    harness: &str,
) -> rusqlite::Result<Option<&'static str>> {
    if !registration_harness(harness) {
        return Ok(None);
    }
    membership_source_inner(db, principal, instance, generation, session, Some(harness))
}

/// Enrollment is a separate protected-profile authorization path. Its marker
/// or retained receipt prevents public registration from adopting that binding,
/// including after allowlist revocation or partial provenance damage.
pub fn enrollment_provenance_present(
    db: &Connection,
    principal: &str,
    instance: &InstanceRef,
    session: &SessionRef,
) -> rusqlite::Result<bool> {
    let marked: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM lineage WHERE session_ref=?1 AND sender_ref='owner-explicit-existing-session')",
        params![session.0], |row| row.get(0),
    )?;
    Ok(marked || receipt_pointer_present(db, principal, instance, session, true)?)
}

/// A contradictory public proof pointer cannot be ignored when resolving an
/// enrolled session. Replay markers carry no native receipt and do not count.
pub fn public_provenance_present(
    db: &Connection,
    principal: &str,
    instance: &InstanceRef,
    session: &SessionRef,
) -> rusqlite::Result<bool> {
    receipt_pointer_present(db, principal, instance, session, false)
}

pub(super) fn receipt_pointer_present(
    db: &Connection,
    principal: &str,
    instance: &InstanceRef,
    session: &SessionRef,
    enrollment: bool,
) -> rusqlite::Result<bool> {
    let target = serde_json::to_string(instance).map_err(|_| rusqlite::Error::InvalidQuery)?;
    // Preserve error ordering without choosing the request-key index for sorting.
    let mut statement = db.prepare(
        concat!("SELECT native_receipt FROM intents WHERE principal=?1 AND target=?2 AND native_receipt IS NOT NULL AND ",
            receipt_session!(), " IN (?4,'') AND ((?3=1 AND payload_hash LIKE 'owner-enroll-v1:%') OR (?3=0 AND (payload_hash LIKE 'create-v1:%' OR payload_hash LIKE 'register-v1:%'))) ORDER BY +request_key"),
    )?;
    let rows = statement.query_map(params![principal, target, enrollment, session.0], |row| {
        row.get::<_, String>(0)
    })?;
    for row in rows {
        let raw = row?;
        if raw.len() > 65536 {
            return Err(rusqlite::Error::InvalidQuery);
        }
        if serde_json::from_str::<serde_json::Value>(&raw)
            .ok()
            .and_then(|value| {
                value
                    .get("session_ref")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            })
            .as_deref()
            == Some(session.0.as_str())
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn membership_source_inner(
    db: &Connection,
    principal: &str,
    instance: &InstanceRef,
    generation: &str,
    session: &SessionRef,
    expected_harness: Option<&str>,
) -> rusqlite::Result<Option<&'static str>> {
    if [
        principal,
        generation,
        &session.0,
        &instance.node.0,
        &instance.instance_id,
    ]
    .iter()
    .any(|s| !valid(s))
    {
        return Ok(None);
    }
    if enrollment_provenance_present(db, principal, instance, session)? {
        return Ok(None);
    }
    let target = serde_json::to_string(instance).map_err(|_| rusqlite::Error::InvalidQuery)?;
    let mut stmt=db.prepare(concat!("SELECT i.request_key,i.native_receipt,b.native_session_id,i.payload_hash FROM intents i JOIN session_bindings b ON b.session_ref=?4 JOIN humanstop_sessions h ON h.session_ref=b.session_ref JOIN lineage l ON l.session_ref=b.session_ref JOIN humanstop_authority a ON a.singleton=1 WHERE i.principal=?1 AND i.target=?2 AND i.state IN ('admitted','confirmed') AND (i.payload_hash LIKE 'create-v1:%' OR i.payload_hash LIKE 'register-v1:%') AND i.native_receipt IS NOT NULL AND ", receipt_session!(), " IN (?4,'') AND b.node_ref=?5 AND b.instance_id=?6 AND h.authority_generation=?3 AND a.generation=?3 AND l.creator_ref=?1 AND l.parent_ref IS NULL AND EXISTS(SELECT 1 FROM humanstop_scopes x WHERE x.session_ref=b.session_ref AND x.scope_ref='global') AND EXISTS(SELECT 1 FROM humanstop_scopes x WHERE x.session_ref=b.session_ref AND x.scope_ref='session:'||b.session_ref)"))?;
    let rows = stmt.query_map(
        params![
            principal,
            target,
            generation,
            session.0,
            instance.node.0,
            instance.instance_id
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
    verified_source(rows, instance, generation, session, expected_harness)
}

pub(super) fn verified_source(
    rows: impl IntoIterator<Item = rusqlite::Result<(String, String, String, String)>>,
    instance: &InstanceRef,
    generation: &str,
    session: &SessionRef,
    expected_harness: Option<&str>,
) -> rusqlite::Result<Option<&'static str>> {
    let mut source = None;
    for row in rows {
        let (key, raw, native, payload) = row?;
        if raw.len() > 65536
            || (!raw.contains(&session.0) && !raw.contains('\\'))
            || !valid(&key)
            || !valid(&native)
        {
            continue;
        }
        let matched = if payload.starts_with("create-v1:") {
            serde_json::from_str::<CreateProof>(&raw)
                .ok()
                .filter(|proof| {
                    proof.version == 1
                        && proof.request_key == key
                        && proof.instance == *instance
                        && proof.native_session_id == native
                        && proof.session_ref == session.0
                        && proof.parent_ref.is_none()
                })
                .map(|_| ("verified_fresh_root_receipt", None))
        } else {
            serde_json::from_str::<RegistrationProof>(&raw)
                .ok()
                .filter(|proof| {
                    proof.version == 1
                        && proof.request_key == key
                        && proof.instance == *instance
                        && proof.native_session_id == native
                        && proof.session_ref == session.0
                        && proof.authority_generation == generation
                        && registration_harness(&proof.harness)
                        && validate_workspace(proof.workspace.as_ref()).is_ok()
                        && registration_payload(
                            instance,
                            &proof.harness,
                            &native,
                            proof.workspace.as_ref(),
                        )
                        .is_ok_and(|hash| payload == format!("register-v1:{hash}"))
                })
                .map(|proof| ("verified_native_registration", Some(proof.harness)))
        };
        if let Some(matched) = matched {
            if source.is_some() {
                return Ok(None);
            }
            source = Some(matched);
        }
    }
    // Count conflicting proofs before applying the harness check.
    match source {
        Some((source, observed_harness))
            if expected_harness.is_none_or(|expected| {
                observed_harness.as_deref().map_or_else(
                    || !extra_harness_kind(expected),
                    |observed| observed == expected,
                )
            }) =>
        {
            Ok(Some(source))
        }
        _ => Ok(None),
    }
}
