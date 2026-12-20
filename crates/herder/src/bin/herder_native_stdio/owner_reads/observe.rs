use super::*;

/// Keep optional indexing separate from terminal events. A stale revision can
/// request another bounded native read without replaying a terminal delivery.
pub(in super::super) fn observe_codex_turns(
    identity: &ConnectionIdentity,
    policy: &OwnerPolicy,
    session: &SessionRef,
    thread: &Value,
    expected: Option<&herder::search::messages::ObservationRevision>,
) -> IndexEnrichment {
    let Some(expected) = expected else { return IndexEnrichment::Unavailable };
    let rows = herder::search::observation::codex_turns(thread);
    index_enrichment_outcome((|| {
        let Caller::Principal(principal) = identity.caller() else {
            return Err("unauthorized");
        };
        let grant = policy
            .session_read_grant(&principal.id, &policy.instance, session)
            .map_err(|_| "policy_unavailable")?
            .ok_or("unauthorized")?;
        let authority = ScopedAuthority::new(
            policy.db.clone(),
            policy.gate.clone(),
            policy.generation.clone(),
        )
        .map_err(|_| "scope_unavailable")?;
        authority
            .enrich_session_messages_at(identity, &[grant], session, &policy.instance, &rows, expected)
    })())
}

pub(in super::super) fn observe_transcript_at(
    identity: &ConnectionIdentity,
    policy: &OwnerPolicy,
    session: &SessionRef,
    bytes: &[u8],
    complete: bool,
    expected: &herder::search::messages::ObservationRevision,
) {
    let observed =
        herder::search::observation::transcript_observation_with_truncation(bytes, !complete);
    if observed.recognized {
        observe_messages_at(
            identity,
            policy,
            session,
            &observed.messages,
            complete,
            expected,
        );
    }
}

pub(in super::super) fn native_messages_with_observation(
    mut value: Value,
    accept_envelope: bool,
) -> ReadResult<(Value, Vec<herder::search::observation::ObservedMessage>)> {
    let mut evidence = Value::Null;
    let mut messages = if value.is_array() {
        value
    } else if accept_envelope
        && value["messages"].is_array()
        && value["index_observations"].is_array()
    {
        evidence = value["index_observations"].take();
        value["messages"].take()
    } else {
        return Err("invalid_source_response");
    };
    let rows = messages.as_array_mut().ok_or("invalid_source_response")?;
    if let Some(evidence) = evidence.as_array() {
        for row in &mut *rows {
            let Some(id) = row["id"].as_str().map(str::to_owned) else {
                continue;
            };
            let mut matching = evidence
                .iter()
                .filter(|item| item["id"].as_str() == Some(id.as_str()));
            if let Some(item) = matching.next()
                && matching.next().is_none()
                && item["metadata"].is_object()
            {
                row["_herder_index"] = item["metadata"].clone();
            }
        }
    }
    let observed = herder::search::observation::message_observations(rows);
    let public =
        herder::search::observation::public_page(json!({"messages":messages}))["messages"].take();
    Ok((public, observed))
}

pub(in super::super) fn observe<E>(
    corpus: &Corpus,
    native: &impl Fn(&str, Value) -> Result<Value, E>,
) -> ReadResult<BTreeMap<String, Value>> {
    if corpus.sessions.is_empty() {
        return Ok(BTreeMap::new());
    }
    let response = native("listSessions", json!({"options":{"limit":CORPUS_LIMIT}}))
        .map_err(|_| "source_unavailable")?;
    let rows = response.as_array().ok_or("invalid_source_response")?;
    let mut observed = BTreeMap::new();
    for row in rows {
        let Some(id) = row.get("id").and_then(Value::as_str) else {
            continue;
        };
        if !corpus
            .sessions
            .iter()
            .any(|(_, a)| a.native_session_id == id)
        {
            continue;
        }
        if observed.insert(id.to_owned(), row.clone()).is_some() {
            return Err("ambiguous_native_identity");
        }
    }
    // A provider can bind a draft after registration. Match only already granted addresses.
    for (_, address) in &corpus.sessions {
        let alias = &address.native_session_id;
        if observed.contains_key(alias) { continue; }
        let mut matches = rows.iter().filter(|row| row["meta"]["routeId"] == *alias);
        if let Some(row) = matches.next() && matches.next().is_none() {
            observed.insert(alias.clone(), json!({"id":alias, "title":row["title"], "meta":{"routeId":alias}}));
        }
    }
    Ok(observed)
}

pub(in super::super) fn ingest(
    identity: &ConnectionIdentity,
    policy: &OwnerPolicy,
    instance: &InstanceRef,
    session: &SessionRef,
    raw: &Value,
    expected: Option<&herder::search::messages::ObservationRevision>,
) -> ReadResult<bool> {
    let snapshot = search_snapshot(raw)?;
    let Caller::Principal(principal) = identity.caller() else {
        return Err("unauthorized");
    };
    let grant = policy
        .session_read_grant(&principal.id, instance, session)
        .map_err(|_| "policy_unavailable")?
        .ok_or("unauthorized")?;
    let authority = ScopedAuthority::new(
        policy.db.clone(),
        policy.gate.clone(),
        policy.generation.clone(),
    )
    .map_err(|_| "scope_unavailable")?;
    // Only the authority may open a fenced writer. It owns the pinned gate,
    // revalidates the exact binding and rejects v3; this facade never migrates.
    let expected = expected.ok_or("index_observation_unavailable")?;
    let outcome = authority
        .index_transcript_snapshot_parts_at(
            identity,
            &[grant],
            session,
            instance,
            &snapshot.id,
            &snapshot.content,
            &snapshot.opaque_content,
            snapshot.truncated,
            expected,
        )
        .map_err(|_| "index_write_unavailable")?;
    if outcome == herder::search::index::IndexOutcome::Skipped {
        return Err("normalized_index_preserved");
    }
    Ok(snapshot.truncated)
}
